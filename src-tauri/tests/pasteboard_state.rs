//! Backend-independent pasteboard restoration contract scaffold.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteDecision {
    Ignore,
    RestoreSnapshot,
    KeepTranscript,
    KeepExternal,
}

fn decide(
    generation: u64,
    callback_generation: u64,
    change_count: u64,
    promised_change: u64,
    read_receipt: bool,
) -> PasteDecision {
    if generation != callback_generation {
        PasteDecision::Ignore
    } else if change_count != promised_change {
        PasteDecision::KeepExternal
    } else if read_receipt {
        PasteDecision::RestoreSnapshot
    } else {
        PasteDecision::KeepTranscript
    }
}

#[test]
fn read_receipt_restores_the_snapshot() {
    assert_eq!(decide(7, 7, 20, 20, true), PasteDecision::RestoreSnapshot);
}

#[test]
fn unread_timeout_leaves_the_transcript_on_the_pasteboard() {
    assert_eq!(decide(7, 7, 20, 20, false), PasteDecision::KeepTranscript);
}

#[test]
fn external_clipboard_change_is_not_overwritten() {
    assert_eq!(decide(7, 7, 21, 20, true), PasteDecision::KeepExternal);
}

#[test]
fn stale_callback_cannot_restore_an_old_generation() {
    assert_eq!(decide(8, 7, 20, 20, true), PasteDecision::Ignore);
}
