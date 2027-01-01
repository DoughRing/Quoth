//! Small native dialogs, shown with `osascript`.
//!
//! Quoth has no main window, so these are the only way to report a problem that
//! happens outside the dictation panel. Text is passed as script arguments and
//! never spliced into the script, so it needs no escaping.

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

const ASK: &str = "on run argv
set theButtons to items 3 thru -1 of argv
activate
return button returned of (display dialog (item 2 of argv) with title (item 1 of argv) buttons theButtons default button (item -1 of argv))
end run";

const PROMPT: &str = "on run argv
activate
return text returned of (display dialog (item 2 of argv) with title (item 1 of argv) default answer (item 3 of argv) buttons {\"Cancel\", \"OK\"} default button \"OK\")
end run";

/// Show a message without blocking the caller. While one is open, further
/// messages are only logged, so a repeating failure cannot bury the screen.
pub(super) fn alert(title: &str, message: impl Into<String>) {
    static SHOWING: AtomicBool = AtomicBool::new(false);
    let (title, message) = (title.to_owned(), message.into());
    eprintln!("quoth: {title}: {message}");
    if SHOWING.swap(true, Ordering::AcqRel) {
        return;
    }
    let shown = std::thread::Builder::new()
        .name("quoth-alert".into())
        .spawn(move || {
            ask(&title, &message, &["OK"]);
            SHOWING.store(false, Ordering::Release);
        });
    if shown.is_err() {
        SHOWING.store(false, Ordering::Release);
    }
}

/// Ask a question and wait for the answer. The last button is the default.
/// Returns `None` if the user chose Cancel or the dialog could not be shown.
pub(super) fn ask(title: &str, message: &str, buttons: &[&str]) -> Option<String> {
    run(ASK, &[&[title, message], buttons].concat())
}

/// Ask for a line of text, or `None` if the user cancelled.
pub(super) fn prompt(title: &str, message: &str, current: &str) -> Option<String> {
    run(PROMPT, &[title, message, current])
}

fn run(script: &str, arguments: &[&str]) -> Option<String> {
    let output = Command::new("/usr/bin/osascript")
        .args(["-e", script])
        .args(arguments)
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let answer = String::from_utf8_lossy(&output.stdout);
            Some(answer.trim_end_matches('\n').to_owned())
        }
        Ok(output) => {
            let error = String::from_utf8_lossy(&output.stderr);
            // -128 is AppleScript's "User canceled".
            if !error.contains("-128") {
                eprintln!("quoth: dialog failed: {}", error.trim());
            }
            None
        }
        Err(error) => {
            eprintln!("quoth: could not open dialog: {error}");
            None
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn script_arguments_survive_quotes_newlines_and_unicode() {
        let text = "You’re \"up\" to date — ünïcode \\n\nline two";
        let echo = "on run argv\nreturn item 1 of argv\nend run";
        assert_eq!(run(echo, &[text]).as_deref(), Some(text));
    }

    #[test]
    fn dialog_scripts_compile() {
        for script in [ASK, PROMPT] {
            let directory = tempfile::tempdir().unwrap();
            let output = Command::new("/usr/bin/osacompile")
                .arg("-o")
                .arg(directory.path().join("dialog.scpt"))
                .args(["-e", script])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
