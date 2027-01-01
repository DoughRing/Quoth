//! Native playback for one synthesized sentence.
//!
//! The bundled `quoth-audio` helper is preferred because `AVAudioPlayer` can
//! pause and resume without losing its place. `afplay` is the fallback when the
//! helper is missing or fails before any audio is heard.
//!
//! Helper protocol (`play-queue --rust`), one line per message:
//!
//! ```text
//! app    -> <path>\t<epoch>\t0\t0\t<status file>\t0
//! helper -> READY, then the duration in seconds
//! app    -> START (plus PAUSE / RESUME at any time)
//! helper -> PLAYING when audio actually starts, DONE when it has finished
//! ```
//!
//! `DONE` after `PLAYING` is the only definition of success: every sample has
//! been played, so how the helper exits afterwards does not matter. The helper
//! exits when its stdin closes, so it cannot outlive the application.

use super::{CancellationToken, TtsError, TtsResponse};

#[cfg(not(target_os = "macos"))]
pub(crate) fn play(_response: &TtsResponse, _cancel: &CancellationToken) -> Result<(), TtsError> {
    Err(TtsError::Provider(
        "audio playback is only available on macOS".into(),
    ))
}

#[cfg(target_os = "macos")]
pub(crate) use native::play;

#[cfg(target_os = "macos")]
mod native {
    use super::{CancellationToken, TtsError, TtsResponse};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const POLL_INTERVAL: Duration = Duration::from_millis(10);

    pub(crate) fn play(response: &TtsResponse, cancel: &CancellationToken) -> Result<(), TtsError> {
        wait_until_playable(cancel)?;
        let audio = TemporaryAudio::create(response)?;
        if let Some(helper) = queue_helper() {
            match play_with_helper(&helper, &audio.path, cancel) {
                Ok(()) => return Ok(()),
                Err(failure) if failure.audio_started => return Err(failure.error),
                Err(HelperFailure {
                    error: TtsError::Cancelled,
                    ..
                }) => return Err(TtsError::Cancelled),
                Err(failure) => {
                    eprintln!(
                        "quoth: audio helper failed, using afplay: {}",
                        failure.error
                    );
                }
            }
        }
        wait_until_playable(cancel)?;
        play_with_afplay(&audio.path, cancel)
    }

    /// Pause may be pressed while a sentence is still being synthesized. Hold
    /// until Resume so no audio leaks out; Stop interrupts the wait.
    fn wait_until_playable(cancel: &CancellationToken) -> Result<(), TtsError> {
        cancel.wait_while_paused();
        cancel.check()
    }

    /// Audio handed to a player process, removed on every exit path.
    struct TemporaryAudio {
        path: PathBuf,
    }

    impl TemporaryAudio {
        fn create(response: &TtsResponse) -> Result<Self, TtsError> {
            let extension: String = response
                .format
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            let extension = if extension.is_empty() {
                "audio"
            } else {
                &extension
            };
            let audio = Self {
                path: super::super::temporary_audio_path(extension),
            };
            std::fs::write(&audio.path, &response.audio)?;
            Ok(audio)
        }
    }

    impl Drop for TemporaryAudio {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_file(status_path(&self.path));
        }
    }

    fn status_path(audio: &Path) -> PathBuf {
        audio.with_extension("status")
    }

    /// Kills and reaps a player on every exit path, including cancellation.
    struct PlayerProcess(Child);

    impl Drop for PlayerProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn queue_helper() -> Option<PathBuf> {
        let disabled = std::env::var_os("QUOTH_NO_QUEUE_PLAYER").is_some_and(|v| !v.is_empty());
        let helper = crate::config::helper_path("quoth-audio");
        let executable = std::fs::metadata(&helper)
            .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0);
        (!disabled && executable).then_some(helper)
    }

    #[derive(Debug)]
    pub(super) struct HelperFailure {
        pub(super) error: TtsError,
        /// Whether any audio may have been heard. If so, a fallback player
        /// would repeat it.
        pub(super) audio_started: bool,
    }

    /// What the helper has reported so far.
    #[derive(Debug, Default)]
    struct HelperProgress {
        ready: bool,
        started: bool,
        done: bool,
    }

    impl HelperProgress {
        fn record(&mut self, line: &str) {
            match line {
                "READY" => self.ready = true,
                "PLAYING" => self.started = true,
                "DONE" => self.done = true,
                // A helper from an older install ignores `--rust` and begins
                // playing without READY or PLAYING. Its duration line is the
                // only sign of that, so treat it as started: silence after a
                // rare failure is better than reading the sentence twice.
                _ if !self.ready => {
                    self.started |= line.parse::<f64>().is_ok_and(|seconds| seconds > 0.0);
                }
                _ => {}
            }
        }

        fn finished(&self) -> bool {
            self.started && self.done
        }
    }

    pub(super) fn play_with_helper(
        helper: &Path,
        audio: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), HelperFailure> {
        let mut progress = HelperProgress::default();
        let result = run_helper(helper, audio, cancel, &mut progress);
        if cancel.is_cancelled() {
            return Err(HelperFailure {
                error: TtsError::Cancelled,
                audio_started: progress.started,
            });
        }
        if progress.finished() {
            return Ok(());
        }
        let error = result.err().unwrap_or_else(|| {
            TtsError::Provider("quoth-audio stopped before finishing playback".into())
        });
        Err(HelperFailure {
            error,
            audio_started: progress.started,
        })
    }

    /// Drive the helper until it reports `DONE`, exits, or playback is stopped.
    /// `progress` stays accurate on every return path, including errors.
    fn run_helper(
        helper: &Path,
        audio: &Path,
        cancel: &CancellationToken,
        progress: &mut HelperProgress,
    ) -> Result<(), TtsError> {
        let mut child = Command::new(helper)
            .args(["play-queue", "--rust"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let mut player = PlayerProcess(child);
        let (Some(mut stdin), Some(stdout)) = (stdin, stdout) else {
            return Err(TtsError::Provider("quoth-audio has no pipes".into()));
        };
        let (lines, reader) = read_lines(stdout);

        let result = (|| -> Result<(), TtsError> {
            let epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            writeln!(
                stdin,
                "{}\t{epoch:.3}\t0\t0\t{}\t0",
                audio.display(),
                status_path(audio).display()
            )?;

            let mut sent_paused = false;
            let mut sent_start = false;
            loop {
                cancel.check()?;
                while let Ok(line) = lines.try_recv() {
                    progress.record(&line);
                }
                if progress.done {
                    return Ok(());
                }
                // Send the pause state before START: a pause requested during
                // startup then takes effect before even very short audio plays.
                let paused = cancel.is_paused();
                if paused != sent_paused {
                    stdin.write_all(if paused { b"PAUSE\n" } else { b"RESUME\n" })?;
                    sent_paused = paused;
                }
                if progress.ready && !sent_start {
                    stdin.write_all(b"START\n")?;
                    sent_start = true;
                }
                if let Some(status) = player.0.try_wait()? {
                    return Err(TtsError::Provider(format!(
                        "quoth-audio exited with {status} before finishing playback"
                    )));
                }
                thread::sleep(POLL_INTERVAL);
            }
        })();

        // Stop the helper, then collect lines it wrote just before exiting: the
        // final DONE can arrive after the loop has already seen the exit.
        drop(stdin);
        drop(player);
        let _ = reader.join();
        while let Ok(line) = lines.try_recv() {
            progress.record(&line);
        }
        result
    }

    fn read_lines(stdout: std::process::ChildStdout) -> (Receiver<String>, thread::JoinHandle<()>) {
        let (sender, receiver) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line.trim_end().to_owned()).is_err() {
                    break;
                }
            }
        });
        (receiver, reader)
    }

    /// `afplay` has no pause command, so suspend the whole process instead.
    fn play_with_afplay(audio: &Path, cancel: &CancellationToken) -> Result<(), TtsError> {
        let mut player = PlayerProcess(
            Command::new("afplay")
                .arg(audio)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let mut suspended = false;
        loop {
            cancel.check()?;
            if let Some(status) = player.0.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(TtsError::Provider(format!("afplay exited with {status}")))
                };
            }
            let paused = cancel.is_paused();
            if paused != suspended {
                let signal = if paused { libc::SIGSTOP } else { libc::SIGCONT };
                // SAFETY: the child has not been reaped, so its PID is still
                // ours. Failure only means it exited, which try_wait reports.
                unsafe { libc::kill(player.0.id() as i32, signal) };
                suspended = paused;
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::native::{play_with_helper, HelperFailure};
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// A stand-in helper. Each script handles one protocol line in `$line`.
    struct FakeHelper {
        directory: tempfile::TempDir,
    }

    impl FakeHelper {
        fn new(on_line: &str) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let fake = Self { directory };
            std::fs::write(fake.audio(), b"audio").unwrap();
            let script = format!(
                "#!/bin/sh\nlog='{}'\nwhile IFS= read -r line; do\ncase \"$line\" in\n{on_line}\nesac\ndone\n",
                fake.log().display()
            );
            std::fs::write(fake.helper(), script).unwrap();
            std::fs::set_permissions(fake.helper(), PermissionsExt::from_mode(0o755)).unwrap();
            fake
        }

        fn helper(&self) -> PathBuf {
            self.directory.path().join("quoth-audio")
        }

        fn audio(&self) -> PathBuf {
            self.directory.path().join("audio.wav")
        }

        fn log(&self) -> PathBuf {
            self.directory.path().join("events")
        }

        /// Play on another thread so a hang fails the test instead of the run.
        fn play(&self, cancel: &CancellationToken) -> Result<(), HelperFailure> {
            let (sender, receiver) = std::sync::mpsc::channel();
            let (helper, audio, token) = (self.helper(), self.audio(), cancel.clone());
            std::thread::spawn(move || {
                let _ = sender.send(play_with_helper(&helper, &audio, &token));
            });
            let result = receiver.recv_timeout(Duration::from_secs(5));
            if result.is_err() {
                // Lets the playback thread kill its helper before we fail.
                cancel.cancel();
                let _ = receiver.recv_timeout(Duration::from_secs(1));
            }
            result.expect("playback did not finish")
        }
    }

    fn wait_for_line(path: &Path, expected: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if text.lines().any(|line| line == expected) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn helper_receives_pause_before_start_and_then_resume() {
        let fake = FakeHelper::new(
            "START|PAUSE|RESUME) echo \"$line\" >> \"$log\" ;;\n*) printf 'READY\\n1.000\\n' ;;",
        );
        let cancel = CancellationToken::new();
        cancel.pause();
        std::thread::scope(|scope| {
            let playback = scope.spawn(|| fake.play(&cancel));
            assert!(wait_for_line(&fake.log(), "START"));
            cancel.resume();
            assert!(wait_for_line(&fake.log(), "RESUME"));
            cancel.cancel();
            let failure = playback.join().unwrap().unwrap_err();
            assert!(matches!(failure.error, TtsError::Cancelled));
        });
        let events = std::fs::read_to_string(fake.log()).unwrap();
        assert_eq!(events, "PAUSE\nSTART\nRESUME\n");
    }

    #[test]
    fn done_written_just_before_exit_counts_as_finished() {
        let fake = FakeHelper::new(
            "START) printf 'PLAYING\\nDONE\\n'; exit 0 ;;\n*) printf 'READY\\n1.000\\n' ;;",
        );
        assert!(fake.play(&CancellationToken::new()).is_ok());
    }

    #[test]
    fn exit_status_after_done_does_not_matter() {
        // Crashing, or refusing to exit, after the last sample has played must
        // not stop the sentences that follow.
        for after_done in ["kill -KILL $$", "trap '' TERM; while :; do sleep 1; done"] {
            let fake = FakeHelper::new(&format!(
                "START) printf 'PLAYING\\nDONE\\n'; {after_done} ;;\n*) printf 'READY\\n1.000\\n' ;;"
            ));
            let started = Instant::now();
            assert!(fake.play(&CancellationToken::new()).is_ok(), "{after_done}");
            assert!(started.elapsed() < Duration::from_secs(2), "{after_done}");
        }
    }

    #[test]
    fn exit_during_playback_is_an_error_without_a_second_player() {
        let fake = FakeHelper::new(
            "START) printf 'PLAYING\\n'; exit 3 ;;\n*) printf 'READY\\n1.000\\n' ;;",
        );
        let failure = fake.play(&CancellationToken::new()).unwrap_err();
        assert!(failure.audio_started);
    }

    #[test]
    fn failures_before_any_audio_allow_the_fallback() {
        // Exits early, and reports an item it could not open as DONE.
        for on_line in [
            "START) exit 1 ;;\n*) printf 'READY\\n1.000\\n' ;;",
            "START) printf 'DONE\\n' ;;\n*) printf 'READY\\n0.000\\n' ;;",
        ] {
            let fake = FakeHelper::new(on_line);
            let failure = fake.play(&CancellationToken::new()).unwrap_err();
            assert!(!failure.audio_started, "{on_line}");
        }
    }

    #[test]
    fn older_helpers_finish_without_a_second_player() {
        let fake =
            FakeHelper::new("START|PAUSE|RESUME) ;;\n*) printf '1.000\\nDONE\\n'; exit 0 ;;");
        assert!(fake.play(&CancellationToken::new()).is_ok());
    }
}
