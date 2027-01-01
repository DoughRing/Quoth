use super::{CancellationToken, TtsError, TtsProvider, TtsRequest, TtsResponse};
use crate::preprocess::PreprocessPipeline;
use std::sync::Arc;
use std::time::Duration;

/// Sentence splitting is independent of normalization and synthesis so a
/// better splitter can be substituted without changing providers.
pub trait SentenceSplitter: Send + Sync {
    fn split(&self, text: &str) -> Vec<String>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SimpleSentenceSplitter;

impl SentenceSplitter for SimpleSentenceSplitter {
    fn split(&self, text: &str) -> Vec<String> {
        split_sentences(text)
    }
}

/// Playback is a separate stage; providers only return audio bytes.
pub trait AudioPlayback: Send + Sync {
    fn play(&self, response: &TtsResponse, cancel: &CancellationToken) -> Result<(), TtsError>;
}

/// Native playback uses the deployed AVAudioPlayer helper when available.
/// The legacy name is retained for compatibility with the original backend.
#[derive(Clone, Copy, Debug, Default)]
pub struct AfplayPlayback;

impl AudioPlayback for AfplayPlayback {
    fn play(&self, response: &TtsResponse, cancel: &CancellationToken) -> Result<(), TtsError> {
        play_with_afplay(response, cancel)
    }
}

/// The four stages remain explicit: preprocess -> split -> synthesize -> play.
/// A configurable pause is inserted only between synthesized sentences.
pub struct TtsPipeline {
    preprocess: PreprocessPipeline,
    splitter: Arc<dyn SentenceSplitter>,
    provider: Arc<dyn TtsProvider>,
    playback: Arc<dyn AudioPlayback>,
    sentence_pause: Duration,
}

impl TtsPipeline {
    pub fn new(
        preprocess: PreprocessPipeline,
        splitter: Arc<dyn SentenceSplitter>,
        provider: Arc<dyn TtsProvider>,
        playback: Arc<dyn AudioPlayback>,
    ) -> Self {
        Self {
            preprocess,
            splitter,
            provider,
            playback,
            sentence_pause: Duration::ZERO,
        }
    }

    /// Set the pause at 1× speech speed. The effective pause is divided by
    /// the request's speed so faster speech also has shorter sentence gaps.
    pub fn with_sentence_pause(mut self, sentence_pause: Duration) -> Self {
        self.sentence_pause = sentence_pause;
        self
    }

    pub fn speak(&self, request: &TtsRequest, cancel: &CancellationToken) -> Result<(), TtsError> {
        cancel.check()?;
        let normalized = self
            .preprocess
            .preprocess(&request.text, &request.language)
            .map_err(|error| TtsError::Provider(error.to_string()))?;
        let sentences = self.splitter.split(&normalized);
        let sentence_count = sentences.len();
        for (index, sentence) in sentences.into_iter().enumerate() {
            cancel.check()?;
            // A pause requested while the previous sentence was being
            // synthesized or during its inter-sentence pause must hold the
            // next stage without changing the request or its generation.
            cancel.wait_while_paused();
            cancel.check()?;
            let mut sentence_request = request.clone();
            sentence_request.text = sentence;
            let response = self.provider.synthesize(&sentence_request, cancel)?;
            self.playback.play(&response, cancel)?;
            if index + 1 < sentence_count {
                let pause = scaled_sentence_pause(self.sentence_pause, request.speed);
                wait_for_sentence_pause(cancel, pause)?;
            }
        }
        Ok(())
    }
}

/// Scale the configured pause inversely with speech speed. Invalid speeds are
/// left to the provider's request validation, but using the unscaled pause here
/// keeps this stage from panicking or producing a non-finite duration.
fn scaled_sentence_pause(base: Duration, speed: f64) -> Duration {
    if !speed.is_finite() || speed <= 0.0 {
        return base;
    }
    let seconds = base.as_secs_f64() / speed;
    if !seconds.is_finite() || seconds <= 0.0 {
        Duration::ZERO
    } else if seconds >= Duration::MAX.as_secs_f64() {
        Duration::MAX
    } else {
        Duration::from_secs_f64(seconds)
    }
}

/// Sleep in short slices so Stop remains responsive during a sentence pause.
/// Paused time does not start the next sentence; cancellation interrupts both
/// the sleep and the paused wait.
fn wait_for_sentence_pause(cancel: &CancellationToken, duration: Duration) -> Result<(), TtsError> {
    let mut remaining = duration;
    loop {
        cancel.check()?;
        cancel.wait_while_paused();
        cancel.check()?;
        if remaining.is_zero() {
            return Ok(());
        }
        let slice = remaining.min(Duration::from_millis(10));
        std::thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
}

pub fn split_sentences(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        if !matches!(character, '.' | '!' | '?') {
            continue;
        }

        // Keep punctuation runs (for example, "..." or "?!") and closing
        // quotes/brackets with the sentence they terminate.
        let mut punctuation_end = index + character.len_utf8();
        while let Some((next_index, next)) = chars.peek().copied() {
            if !matches!(next, '.' | '!' | '?') {
                break;
            }
            chars.next();
            punctuation_end = next_index + next.len_utf8();
        }
        let mut end = punctuation_end;
        let mut has_closing = false;
        while let Some((next_index, next)) = chars.peek().copied() {
            if !is_sentence_closer(next) {
                break;
            }
            chars.next();
            end = next_index + next.len_utf8();
            has_closing = true;
        }

        let Some((next_index, next)) = chars.peek().copied() else {
            push_sentence(&mut result, &text[start..end]);
            start = text.len();
            break;
        };
        if !next.is_whitespace() {
            continue;
        }

        // A period in an initial or abbreviation is not a boundary. A closing
        // quote is different: "Dr." can be the end of a quoted sentence.
        if character == '.'
            && !has_closing
            && is_abbreviation(&text[start..punctuation_end])
            && abbreviation_continues(&text[start..punctuation_end], &text[next_index..])
        {
            continue;
        }
        push_sentence(&mut result, &text[start..end]);
        start = next_index;
        while let Some((next_index, next)) = chars.peek().copied() {
            if !next.is_whitespace() {
                break;
            }
            chars.next();
            start = next_index + next.len_utf8();
        }
    }
    if start < text.len() {
        push_sentence(&mut result, &text[start..]);
    }
    result
}

fn push_sentence(result: &mut Vec<String>, sentence: &str) {
    let sentence = sentence.trim();
    if !sentence.is_empty() {
        result.push(sentence.into());
    }
}

fn is_sentence_closer(character: char) -> bool {
    matches!(character, '"' | '\'' | '”' | '’' | ')' | ']' | '}' | '»')
}

fn abbreviation_word(prefix: &str) -> String {
    prefix
        .split_whitespace()
        .last()
        .unwrap_or_default()
        .trim_start_matches(|character| {
            matches!(character, '"' | '“' | '‘' | '\'' | '(' | '[' | '{' | '«')
        })
        .to_ascii_lowercase()
}

fn is_abbreviation(prefix: &str) -> bool {
    let last_word = abbreviation_word(prefix);
    if is_initial_sequence(&last_word) {
        return true;
    }
    matches!(
        last_word.as_str(),
        "mr."
            | "mrs."
            | "ms."
            | "dr."
            | "prof."
            | "sr."
            | "jr."
            | "st."
            | "vs."
            | "etc."
            | "e.g."
            | "i.e."
            | "a.m."
            | "p.m."
            | "u.s."
            | "u.k."
            | "u.n."
            | "fig."
            | "no."
            | "approx."
    )
}

fn abbreviation_continues(prefix: &str, following: &str) -> bool {
    let last_word = abbreviation_word(prefix);
    let next_is_continuation = following
        .trim_start()
        .chars()
        .find(|character| character.is_alphanumeric())
        .is_some_and(|character| character.is_lowercase() || character.is_numeric());
    if matches!(
        last_word.as_str(),
        "vs." | "etc." | "e.g." | "i.e." | "a.m." | "p.m." | "fig." | "no." | "approx."
    ) {
        return next_is_continuation;
    }
    // Titles and initials are followed by a name, even when that name starts
    // with a capital letter.
    true
}

fn is_initial_sequence(word: &str) -> bool {
    if !word.ends_with('.') {
        return false;
    }
    let mut count = 0;
    let mut parts = word.split('.').peekable();
    while let Some(part) = parts.next() {
        if part.is_empty() {
            // Only the final empty segment is allowed: J. and J.R. are
            // initials, while J... and e.g.... are sentence-ending ellipses.
            if parts.peek().is_some() {
                return false;
            }
            continue;
        }
        let mut characters = part.chars();
        let Some(character) = characters.next() else {
            continue;
        };
        if characters.next().is_some() || !character.is_alphabetic() {
            return false;
        }
        count += 1;
    }
    count > 0
}

#[cfg(target_os = "macos")]
pub(crate) fn play_with_afplay(
    response: &TtsResponse,
    cancel: &CancellationToken,
) -> Result<(), TtsError> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    cancel.check()?;
    // If Pause was pressed while the provider was synthesizing, do not start
    // the audio process until Resume. Stop still interrupts this wait.
    cancel.wait_while_paused();
    cancel.check()?;

    let extension = response
        .format
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric())
        .collect::<String>();
    let extension = if extension.is_empty() {
        "audio"
    } else {
        &extension
    };
    let path = std::env::temp_dir().join(format!(
        "quoth-tts-{}-{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        extension
    ));
    let result = (|| -> Result<(), TtsError> {
        std::fs::write(&path, &response.audio)?;
        let helper = crate::config::helper_path("quoth-audio");
        let queue_player_disabled = std::env::var("QUOTH_NO_QUEUE_PLAYER")
            .map(|value| !value.is_empty())
            .unwrap_or(false);
        let helper_is_executable = std::fs::metadata(&helper)
            .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if helper_is_executable && !queue_player_disabled {
            let playback_started = std::sync::atomic::AtomicBool::new(false);
            if let Ok(child) = spawn_quoth_audio(&helper) {
                match play_with_quoth_audio_child(child, &path, cancel, &playback_started) {
                    Ok(()) => return Ok(()),
                    Err(TtsError::Cancelled) => return Err(TtsError::Cancelled),
                    Err(_) if !playback_started.load(std::sync::atomic::Ordering::Acquire) => {
                        // The helper could not start or exited before producing
                        // output. Try afplay without duplicating any audio.
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if cancel.is_cancelled() {
            return Err(TtsError::Cancelled);
        }
        cancel.wait_while_paused();
        cancel.check()?;
        let afplay = Command::new("afplay")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if cancel.is_cancelled() {
            return Err(TtsError::Cancelled);
        }
        let mut child = afplay?;

        // afplay is only the fallback when the native helper is unavailable.
        // The deployed quoth-audio helper uses AVAudioPlayer.pause()/play() so
        // pause does not depend on process suspension or buffered audio.
        fn signal_child(child: &Child, signal: i32) -> Result<(), TtsError> {
            let result = unsafe { libc::kill(child.id() as i32, signal) };
            if result == 0 {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            // The child may have exited between try_wait and the signal.
            if error.raw_os_error() == Some(libc::ESRCH) {
                Ok(())
            } else {
                Err(TtsError::Io(error))
            }
        }

        let mut stopped = false;
        let result = loop {
            if cancel.is_cancelled() {
                break Err(TtsError::Cancelled);
            }

            if cancel.is_paused() {
                if !stopped {
                    if let Err(error) = signal_child(&child, libc::SIGSTOP) {
                        break Err(error);
                    }
                    stopped = true;
                }
            } else if stopped {
                if let Err(error) = signal_child(&child, libc::SIGCONT) {
                    break Err(error);
                }
                stopped = false;
            }

            match child.try_wait() {
                Ok(Some(status)) => {
                    break if status.success() {
                        Ok(())
                    } else {
                        Err(TtsError::Provider(format!("afplay exited with {status}")))
                    };
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(error) => break Err(TtsError::Io(error)),
            }
        };

        // Reap the child on every exit path, including cancellation while stopped.
        let _ = child.kill();
        let _ = child.wait();
        result
    })();
    // This also runs when writing or spawning afplay fails, before the child
    // cleanup above has a chance to run.
    let _ = std::fs::remove_file(path);
    result
}

#[cfg(target_os = "macos")]
fn spawn_quoth_audio(helper: &std::path::Path) -> std::io::Result<std::process::Child> {
    std::process::Command::new(helper)
        .arg("play-queue")
        .arg("--rust")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
}

#[cfg(target_os = "macos")]
fn record_quoth_audio_output(
    line: &str,
    helper_ready: &mut bool,
    playback_started: &std::sync::atomic::AtomicBool,
    done: &mut bool,
) {
    if line.is_empty() {
        return;
    }
    if line == "READY" {
        *helper_ready = true;
    } else if line == "DONE" {
        *done = true;
    } else {
        playback_started.store(true, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(all(test, target_os = "macos"))]
fn play_with_quoth_audio(
    helper: &std::path::Path,
    audio_path: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<(), TtsError> {
    let child = spawn_quoth_audio(helper)?;
    let playback_started = std::sync::atomic::AtomicBool::new(false);
    play_with_quoth_audio_child(child, audio_path, cancel, &playback_started)
}

#[cfg(target_os = "macos")]
fn play_with_quoth_audio_child(
    mut child: std::process::Child,
    audio_path: &std::path::Path,
    cancel: &CancellationToken,
    playback_started: &std::sync::atomic::AtomicBool,
) -> Result<(), TtsError> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let status_path = audio_path.with_extension("status");
    let (sender, receiver) = mpsc::channel();
    let mut reader = None;
    let mut helper_ready = false;
    let mut start_sent = false;
    let mut done = false;
    let mut exit_status = None;
    let mut playback_result: Result<(), TtsError> = Ok(());
    let setup_result = (|| -> Result<(), TtsError> {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| TtsError::Provider("quoth-audio did not provide stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| TtsError::Provider("quoth-audio did not provide stdout".into()))?;
        let reader_sender = sender.clone();
        reader = Some(thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if reader_sender.send(line.trim_end().to_owned()).is_err() {
                            break;
                        }
                    }
                }
            }
        }));

        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let request = format!(
            "{}\t{:.3}\t0\t0\t{}\t0\n",
            audio_path.display(),
            epoch,
            status_path.display()
        );
        // The helper holds the first item until START. An initial PAUSE is
        // therefore ordered before playback even for very short audio.
        let initially_paused = cancel.is_paused();
        let commands = if initially_paused { "PAUSE\n" } else { "" };
        stdin.write_all(format!("{request}{commands}").as_bytes())?;
        let mut signalled_paused = initially_paused;
        playback_result = loop {
            if cancel.is_cancelled() {
                break Err(TtsError::Cancelled);
            }

            while let Ok(line) = receiver.try_recv() {
                record_quoth_audio_output(&line, &mut helper_ready, playback_started, &mut done);
            }

            if done && !start_sent {
                break Err(TtsError::Provider(
                    "quoth-audio completed before START".into(),
                ));
            }
            if done && start_sent {
                break Ok(());
            }

            let paused = cancel.is_paused();
            if paused != signalled_paused {
                let command = if paused { "PAUSE\n" } else { "RESUME\n" };
                stdin.write_all(command.as_bytes())?;
                signalled_paused = paused;
            }

            if helper_ready && !start_sent {
                if cancel.is_cancelled() {
                    break Err(TtsError::Cancelled);
                }
                // Recheck immediately before START so a pause arriving during
                // helper preparation is ordered before playback begins.
                let paused = cancel.is_paused();
                if paused != signalled_paused {
                    let command = if paused { "PAUSE\n" } else { "RESUME\n" };
                    stdin.write_all(command.as_bytes())?;
                    signalled_paused = paused;
                }
                stdin.write_all(b"START\n")?;
                start_sent = true;
                continue;
            }

            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    break Ok(());
                }
                Ok(None) => {
                    if done {
                        break Ok(());
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => break Err(TtsError::Io(error)),
            }
        };
        Ok(())
    })();

    let final_status = exit_status.or_else(|| child.try_wait().ok().flatten());
    let _ = child.kill();
    let _ = child.wait();
    if let Some(handle) = reader.take() {
        let _ = handle.join();
    }
    // The child can exit before the reader thread forwards its final DONE.
    // Join and drain once more before deciding whether playback completed.
    while let Ok(line) = receiver.try_recv() {
        record_quoth_audio_output(&line, &mut helper_ready, playback_started, &mut done);
    }
    let mut error_output = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut error_output);
    }
    let result = match setup_result {
        Err(error) => Err(error),
        Ok(()) => {
            if let Some(status) = final_status {
                if status.success() && done && start_sent {
                    Ok(())
                } else if status.success() {
                    Err(TtsError::Provider(
                        "quoth-audio exited before completing playback".into(),
                    ))
                } else {
                    Err(TtsError::Provider(format!(
                        "quoth-audio exited with {status}"
                    )))
                }
            } else {
                playback_result
            }
        }
    };
    let result = if result.is_ok() && error_output.lines().any(|line| line.starts_with("ERROR:")) {
        Err(TtsError::Provider(error_output.trim().to_owned()))
    } else {
        result
    };
    let _ = std::fs::remove_file(&status_path);
    result
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn play_with_afplay(
    _response: &TtsResponse,
    _cancel: &CancellationToken,
) -> Result<(), TtsError> {
    Err(TtsError::Provider(
        "afplay playback is only available on macOS".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preprocess::{PreprocessError, PreprocessOutput, PreprocessStage};
    use std::sync::Mutex;
    use std::time::Instant;

    #[cfg(target_os = "macos")]
    fn run_playback_with_timeout(
        helper: &std::path::Path,
        audio: &std::path::Path,
        cancel: CancellationToken,
    ) -> Result<(), TtsError> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let helper = helper.to_path_buf();
        let audio = audio.to_path_buf();
        std::thread::spawn(move || {
            let result = play_with_quoth_audio(&helper, &audio, &cancel);
            let _ = sender.send(result);
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("quoth-audio playback did not exit")
    }

    #[derive(Default)]
    struct EventLog {
        events: Mutex<Vec<String>>,
    }

    impl EventLog {
        fn push(&self, event: impl Into<String>) {
            self.events.lock().unwrap().push(event.into());
        }

        fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }
    }

    struct RecordingStage {
        events: Arc<EventLog>,
    }

    impl PreprocessStage for RecordingStage {
        fn preprocess(
            &self,
            text: &str,
            _language: &str,
        ) -> Result<PreprocessOutput, PreprocessError> {
            self.events.push("preprocess");
            Ok(PreprocessOutput::fully_normalized(text.to_owned()))
        }

        fn name(&self) -> &'static str {
            "recording"
        }
    }

    struct RecordingProvider {
        events: Arc<EventLog>,
    }

    impl TtsProvider for RecordingProvider {
        fn name(&self) -> &str {
            "recording"
        }

        fn synthesize(
            &self,
            request: &TtsRequest,
            _cancel: &CancellationToken,
        ) -> Result<TtsResponse, TtsError> {
            self.events.push(format!("synthesize:{}", request.text));
            Ok(TtsResponse::wav(request.text.as_bytes().to_vec()))
        }
    }

    struct RecordingPlayback {
        events: Arc<EventLog>,
        cancel_on_play: bool,
    }

    impl AudioPlayback for RecordingPlayback {
        fn play(&self, response: &TtsResponse, cancel: &CancellationToken) -> Result<(), TtsError> {
            self.events
                .push(format!("play:{}", String::from_utf8_lossy(&response.audio)));
            if self.cancel_on_play {
                cancel.cancel();
            }
            Ok(())
        }
    }

    fn recording_pipeline(events: Arc<EventLog>) -> TtsPipeline {
        recording_pipeline_with_cancel(events, false)
    }

    fn recording_pipeline_with_cancel(events: Arc<EventLog>, cancel_on_play: bool) -> TtsPipeline {
        TtsPipeline::new(
            PreprocessPipeline::new(
                None,
                Arc::new(RecordingStage {
                    events: events.clone(),
                }),
            ),
            Arc::new(SimpleSentenceSplitter),
            Arc::new(RecordingProvider {
                events: events.clone(),
            }),
            Arc::new(RecordingPlayback {
                events,
                cancel_on_play,
            }),
        )
    }

    #[test]
    fn pipeline_orders_preprocessing_synthesis_and_playback_by_sentence() {
        let events = Arc::new(EventLog::default());
        let pipeline = recording_pipeline(events.clone());
        pipeline
            .speak(
                &TtsRequest::from_text("First sentence. Second sentence!"),
                &CancellationToken::new(),
            )
            .unwrap();

        assert_eq!(
            events.events(),
            vec![
                "preprocess",
                "synthesize:First sentence.",
                "play:First sentence.",
                "synthesize:Second sentence!",
                "play:Second sentence!",
            ]
        );
    }

    #[test]
    fn sentence_pause_scales_inversely_with_speech_speed() {
        let base = Duration::from_millis(400);
        assert_eq!(scaled_sentence_pause(base, 2.0), Duration::from_millis(200));
        assert_eq!(scaled_sentence_pause(base, 0.5), Duration::from_millis(800));
        assert_eq!(scaled_sentence_pause(base, 0.0), base);
    }

    #[test]
    fn pipeline_applies_sentence_pause_between_sentences() {
        let events = Arc::new(EventLog::default());
        let pipeline =
            recording_pipeline(events.clone()).with_sentence_pause(Duration::from_millis(40));
        let started = Instant::now();
        pipeline
            .speak(
                &TtsRequest::from_text("First sentence. Second sentence!").with_speed(2.0),
                &CancellationToken::new(),
            )
            .unwrap();

        // At 2× speed the configured 40 ms pause becomes 20 ms. Allow a
        // generous lower bound while still proving that the pipeline waits.
        assert!(
            started.elapsed() >= Duration::from_millis(15),
            "sentence pause was not applied"
        );
        assert_eq!(
            events.events(),
            vec![
                "preprocess",
                "synthesize:First sentence.",
                "play:First sentence.",
                "synthesize:Second sentence!",
                "play:Second sentence!",
            ]
        );
    }

    #[test]
    fn cancellation_stops_the_pipeline_before_the_next_sentence() {
        let events = Arc::new(EventLog::default());
        let pipeline = recording_pipeline_with_cancel(events.clone(), true)
            .with_sentence_pause(Duration::from_secs(30));
        let error = pipeline
            .speak(
                &TtsRequest::from_text("First sentence. Second sentence!"),
                &CancellationToken::new(),
            )
            .unwrap_err();

        assert!(matches!(error, TtsError::Cancelled));
        assert_eq!(
            events.events(),
            vec![
                "preprocess",
                "synthesize:First sentence.",
                "play:First sentence."
            ]
        );
    }

    #[test]
    fn sentence_splitter_keeps_common_abbreviations_together() {
        assert_eq!(
            split_sentences("Dr. Smith arrived. He left!"),
            vec!["Dr. Smith arrived.", "He left!"]
        );
    }

    #[test]
    fn sentence_splitter_keeps_initials_and_internal_abbreviations_together() {
        assert_eq!(
            split_sentences("J. K. Rowling wrote this. She left."),
            vec!["J. K. Rowling wrote this.", "She left."]
        );
        assert_eq!(
            split_sentences("Use e.g. this example. Then stop."),
            vec!["Use e.g. this example.", "Then stop."]
        );
        assert_eq!(
            split_sentences("He packed apples, etc. Then he left."),
            vec!["He packed apples, etc.", "Then he left."]
        );
        assert_eq!(
            split_sentences("Wait... Next sentence."),
            vec!["Wait...", "Next sentence."]
        );
    }

    #[test]
    fn sentence_splitter_keeps_closing_quotes_with_sentences() {
        assert_eq!(
            split_sentences("He said \"Hello.\" Next sentence."),
            vec!["He said \"Hello.\"", "Next sentence."]
        );
        assert_eq!(
            split_sentences("She asked “Really?” Then left."),
            vec!["She asked “Really?”", "Then left."]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quoth_audio_playback_toggles_pause_and_resume() {
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;
        use std::thread;
        use std::time::{Duration, Instant};

        fn wait_for_event(path: &Path, event: &str) -> bool {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if std::fs::read_to_string(path)
                    .map(|contents| contents.lines().any(|line| line == event))
                    .unwrap_or(false)
                {
                    return true;
                }
                thread::sleep(Duration::from_millis(10));
            }
            false
        }

        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("quoth-audio");
        let log = directory.path().join("events");
        let finish = directory.path().join("finish");
        let audio = directory.path().join("audio.wav");
        std::fs::write(&audio, b"audio").unwrap();
        let script = r#"#!/usr/bin/env python3
import os, queue, sys, threading
log = LOG_PATH
finish = FINISH_PATH
paused = False
commands = queue.Queue()
def record(event):
    with open(log, "a") as stream:
        stream.write(event + "\n")
def set_paused(value):
    global paused
    if paused == value:
        return
    paused = value
    record("pause" if paused else "resume")
def read_commands():
    for line in sys.stdin:
        commands.put(line.strip())
    commands.put("EOF")
threading.Thread(target=read_commands, daemon=True).start()
while True:
    if os.path.exists(finish):
        print("DONE", flush=True)
        break
    try:
        command = commands.get(timeout=0.05)
    except queue.Empty:
        continue
    if command == "EOF":
        print("DONE", flush=True)
        break
    if command == "PAUSE":
        set_paused(True)
    elif command == "RESUME":
        set_paused(False)
    elif command == "START":
        record("ready")
        print("1.000", flush=True)
    else:
        print("READY", flush=True)
"#
        .replace("LOG_PATH", &format!("{:?}", log.to_string_lossy()))
        .replace("FINISH_PATH", &format!("{:?}", finish.to_string_lossy()));
        std::fs::write(&helper, script).unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let cancel = CancellationToken::new();
        // Pause before startup so the initial command stream is PAUSE, START.
        cancel.pause();
        let playback_cancel = cancel.clone();
        let playback_helper = helper.clone();
        let playback_audio = audio.clone();
        let playback = thread::spawn(move || {
            play_with_quoth_audio(&playback_helper, &playback_audio, &playback_cancel)
        });

        let paused = wait_for_event(&log, "pause");
        let ready = wait_for_event(&log, "ready");
        if paused {
            cancel.resume();
        }
        let resumed = paused && wait_for_event(&log, "resume");
        cancel.cancel();
        // If cleanup regresses, this lets the fake helper exit instead of
        // leaving the test hung until its join timeout.
        std::fs::write(&finish, b"").unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let result = playback.join().unwrap();
            let _ = sender.send(result);
        });
        let result = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("quoth-audio playback did not exit");

        assert!(ready, "fake quoth-audio did not start");
        assert!(paused, "pause was not signalled to quoth-audio");
        assert!(resumed, "resume was not signalled to quoth-audio");
        assert!(matches!(result, Err(TtsError::Cancelled)));
        let events = std::fs::read_to_string(log).unwrap();
        assert!(events.find("pause").unwrap() < events.find("resume").unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quoth_audio_playback_accepts_done_after_child_exit() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("quoth-audio");
        let audio = directory.path().join("audio.wav");
        std::fs::write(&audio, b"audio").unwrap();
        std::fs::write(
            &helper,
            "#!/bin/sh\nwhile IFS= read -r line; do\n    if [ \"$line\" = \"START\" ]; then\n        sleep 0.1\n        printf '1.000\\nDONE\\n'\n        exit 0\n    else\n        printf 'READY\\n'\n    fi\ndone\n",
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let result = run_playback_with_timeout(&helper, &audio, CancellationToken::new());
        assert!(
            result.is_ok(),
            "completed playback was reported as an early exit: {result:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quoth_audio_playback_rejects_exit_without_done() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("quoth-audio");
        let audio = directory.path().join("audio.wav");
        std::fs::write(&audio, b"audio").unwrap();
        std::fs::write(
            &helper,
            "#!/bin/sh\nwhile IFS= read -r line; do\n    if [ \"$line\" = \"START\" ]; then\n        sleep 0.1\n        exit 0\n    else\n        printf 'READY\\n'\n    fi\ndone\n",
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let result = run_playback_with_timeout(&helper, &audio, CancellationToken::new());
        assert!(matches!(result, Err(TtsError::Provider(_))));
    }
}
