//! Selection capture and transcript delivery through the clipboard.

use super::panel;
use crate::config::helper_path;
use std::process::Command;
use std::time::Duration;
use tauri::{AppHandle, Wry};

const KEY_C: u16 = 8;
const KEY_V: u16 = 9;
/// Well beyond the two seconds the paste helper waits for the target app.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Copy the current selection and return it, or `None` if there is no text.
pub(super) fn copy_selection() -> Result<Option<String>, String> {
    press_command_key(KEY_C)?;
    std::thread::sleep(Duration::from_millis(150));
    let text = feed(clipboard_tool("pbpaste"), "")
        .map_err(|error| format!("Could not read the clipboard: {error}"))?;
    let text = text.trim().to_owned();
    Ok((!text.is_empty()).then_some(text))
}

pub(super) fn write(text: &str) -> Result<(), String> {
    feed(clipboard_tool("pbcopy"), text)
        .map(|_| ())
        .map_err(|error| format!("Could not write the clipboard: {error}"))
}

/// Paste the transcript into the app the user was working in, and return a
/// message describing what happened. Blocks until the paste is confirmed.
pub(super) fn paste(app: &AppHandle<Wry>, text: &str) -> Result<String, String> {
    // The panel owns the keyboard while it is open, so a synthesized ⌘V would
    // come straight back to it. Step aside first, then return without focus.
    panel::yield_keyboard(app);
    let result = deliver(text);
    panel::show_without_focus(app);
    result
}

fn deliver(text: &str) -> Result<String, String> {
    // The helper restores the previous clipboard once the target has read the
    // transcript, and leaves the transcript there if nothing reads it.
    let helper = helper_path("quoth-pasteboard");
    if helper.is_file() {
        match feed(Command::new(helper), text) {
            Ok(output) => {
                return Ok(output
                    .lines()
                    .last()
                    .filter(|line| !line.trim().is_empty())
                    .unwrap_or("Transcript pasted.")
                    .to_owned())
            }
            Err(error) => eprintln!("quoth: pasteboard helper failed, using fallback: {error}"),
        }
    }
    write(text)?;
    press_command_key(KEY_V)?;
    Ok("Transcript copied and paste command sent.".into())
}

/// Apps opened from Finder have no locale, and `pbcopy`/`pbpaste` then garble
/// everything outside ASCII: accents, curly quotes, CJK.
fn clipboard_tool(name: &str) -> Command {
    let mut command = Command::new(name);
    command.env_remove("LC_ALL").env("LC_CTYPE", "UTF-8");
    command
}

/// Run a command with `text` on stdin and return its output.
fn feed(mut command: Command, text: &str) -> Result<String, String> {
    let output = crate::process::run(&mut command, text.as_bytes(), TIMEOUT, || false)
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let detail = String::from_utf8_lossy(&output.stderr);
        Err(format!("{} {}", output.status, detail.trim()))
    }
}

#[cfg(target_os = "macos")]
fn press_command_key(key_code: u16) -> Result<(), String> {
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    let event = |key_down| {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState)?;
        let event = CGEvent::new_keyboard_event(source, key_code, key_down)?;
        event.set_flags(CGEventFlags::CGEventFlagCommand);
        Ok(event)
    };
    let (down, up) = event(true)
        .and_then(|down| Ok((down, event(false)?)))
        .map_err(|()| "Could not create a keyboard event.".to_owned())?;
    down.post(CGEventTapLocation::HID);
    std::thread::sleep(Duration::from_millis(3));
    up.post(CGEventTapLocation::HID);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn press_command_key(_key_code: u16) -> Result<(), String> {
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn clipboard_tools_keep_text_outside_ascii() {
        // The "ruler" pasteboard leaves the user's own clipboard alone.
        let text = "Straße, café, “quotes”, 日本";
        let mut copy = clipboard_tool("pbcopy");
        copy.args(["-pboard", "ruler"]).env_remove("LANG");
        feed(copy, text).unwrap();
        let mut paste = clipboard_tool("pbpaste");
        paste.args(["-pboard", "ruler"]).env_remove("LANG");
        assert_eq!(feed(paste, "").unwrap(), text);
    }
}
