//! Running a helper program that must not be able to hang Quoth.

use std::io::{self, ErrorKind, Read, Write};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Run a command with `input` on stdin and collect its output.
///
/// The process is killed and reaped if it outlives `timeout` (`TimedOut`) or
/// `cancelled` becomes true (`Interrupted`). A program that exits without
/// reading all of its input is not an error here; its status tells the story.
pub(crate) fn run(
    command: &mut Command,
    input: &[u8],
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> io::Result<Output> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // One thread per pipe, so a full pipe can never block the other two.
    thread::scope(|scope| {
        scope.spawn(move || {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(input);
            }
        });
        let stdout = scope.spawn(move || read_all(stdout));
        let stderr = scope.spawn(move || read_all(stderr));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if cancelled() => break Err(ErrorKind::Interrupted.into()),
                Ok(None) if Instant::now() >= deadline => break Err(ErrorKind::TimedOut.into()),
                Ok(None) => thread::sleep(Duration::from_millis(5)),
                Err(error) => break Err(error),
            }
        };
        if status.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        Ok(Output {
            status: status?,
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    })
}

fn read_all(pipe: Option<impl Read>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_end(&mut bytes);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn large_input_and_output_do_not_deadlock() {
        let input = vec![b'x'; 2_000_000];
        let output = run(&mut Command::new("cat"), &input, LONG, || false).unwrap();
        assert_eq!(output.stdout, input);
    }

    #[test]
    fn a_program_that_ignores_its_input_still_reports_its_status() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo no >&2; exit 3"]);
        let output = run(&mut command, &vec![b'x'; 2_000_000], LONG, || false).unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stderr, b"no\n");
    }

    #[test]
    fn hung_programs_stop_on_timeout_and_on_cancel() {
        let started = Instant::now();
        let timeout = Duration::from_millis(50);
        let error = run(Command::new("sleep").arg("30"), b"", timeout, || false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        let error = run(Command::new("sleep").arg("30"), b"", LONG, || true).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Interrupted);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
