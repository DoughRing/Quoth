/// Join the stable and tentative portions of a live STT partial without
/// changing either portion's internal wording.
pub fn join_live(stable: &str, tentative: &str) -> String {
    let stable = stable.trim();
    let tentative = tentative.trim();
    match (stable.is_empty(), tentative.is_empty()) {
        (true, true) => String::new(),
        (false, true) => stable.into(),
        (true, false) => tentative.into(),
        (false, false) => {
            let separator = if stable.ends_with(char::is_whitespace) {
                ""
            } else {
                " "
            };
            format!("{stable}{separator}{tentative}")
        }
    }
}

/// Append a completed dictation to text that was already in the editor.
/// Existing text is never trimmed or replaced; only the new utterance is
/// normalized at its edges. A single separating space is added when needed.
pub fn append_dictation(existing: &str, dictation: &str) -> String {
    let dictation = dictation.trim();
    if dictation.is_empty() {
        return existing.into();
    }
    if existing.is_empty() {
        return dictation.into();
    }
    let separator = if existing.ends_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    format!("{existing}{separator}{dictation}")
}

/// The result of finalizing one dictation segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    Committed,
    Empty,
}

pub type FinalizeResult = Finish;

/// Actions available from the dictation panel's return/copy controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelAction {
    CopyAndClose,
    Paste,
    Noop,
}

/// High-level state for the editable dictation panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptStatus {
    Idle,
    Recording,
    Transcribing,
    Ready,
    NoSpeech,
    Cancelled,
    Error(String),
    Copied,
}

/// State for one dictation panel. `preserved` is the editable text captured
/// when recording starts; `appended` is replaced by each live/final STT pass.
///
/// The original buffer methods (`set_partial`, `set_final`, and `text`) remain
/// available for simple clients. `begin`, `finish`, and `cancel` add the panel
/// lifecycle while keeping the preserved text separate from live text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptBuffer {
    pub preserved: String,
    pub appended: String,
    status: TranscriptStatus,
    closed: bool,
    accepting_final: bool,
    last_final_empty: bool,
}

impl Default for TranscriptBuffer {
    fn default() -> Self {
        Self::new("")
    }
}

impl TranscriptBuffer {
    pub fn new(existing: impl Into<String>) -> Self {
        Self {
            preserved: existing.into(),
            appended: String::new(),
            status: TranscriptStatus::Idle,
            closed: false,
            accepting_final: true,
            last_final_empty: false,
        }
    }

    /// Replace only the provisional segment with a live STT partial.
    pub fn set_partial(&mut self, stable: &str, tentative: &str) {
        self.appended = join_live(stable, tentative);
        self.last_final_empty = self.appended.trim().is_empty();
        if !self.closed
            && !matches!(
                self.status,
                TranscriptStatus::Cancelled | TranscriptStatus::Error(_)
            )
        {
            self.status = TranscriptStatus::Recording;
            self.accepting_final = true;
        }
    }

    /// Set the final segment without committing it. This low-level operation
    /// is useful to clients that render the final pass themselves; `finish`
    /// performs the commit and lifecycle transition.
    pub fn set_final(&mut self, dictation: &str) {
        self.appended = dictation.trim().into();
        self.last_final_empty = self.appended.is_empty();
    }

    pub fn clear_appended(&mut self) {
        self.appended.clear();
        self.last_final_empty = true;
    }

    /// Start a new recording segment. If an unfinished live segment exists,
    /// it is preserved before the segment is reset rather than silently lost.
    pub fn begin(&mut self) {
        if self.accepting_final && !self.appended.is_empty() {
            let addition = self.appended.trim().to_string();
            if !addition.is_empty() {
                self.preserved = append_dictation(&self.preserved, &addition);
            }
        }
        self.appended.clear();
        self.status = TranscriptStatus::Recording;
        self.closed = false;
        self.accepting_final = true;
        self.last_final_empty = false;
    }

    /// Convenience form for clients that receive one combined partial string.
    pub fn partial(&mut self, text: &str) {
        self.set_partial(text, "");
    }

    pub fn update_live(&mut self, stable: &str, tentative: &str) {
        self.set_partial(stable, tentative);
    }

    /// Commit a non-empty final transcription to the preserved text. Empty or
    /// whitespace-only finals discard only the provisional segment and report
    /// `NoSpeech`, leaving any existing transcript untouched.
    pub fn finish(&mut self, dictation: &str) -> Finish {
        // A late final event after cancel/error/close must not resurrect text.
        if !self.accepting_final || self.closed {
            return Finish::Empty;
        }
        let addition = dictation.trim();
        self.appended.clear();
        self.accepting_final = false;
        self.last_final_empty = addition.is_empty();
        if addition.is_empty() {
            self.status = TranscriptStatus::NoSpeech;
            return Finish::Empty;
        }
        self.preserved = append_dictation(&self.preserved, addition);
        self.status = TranscriptStatus::Ready;
        Finish::Committed
    }

    pub fn finish_recording(&mut self, dictation: &str) -> Finish {
        self.finish(dictation)
    }

    /// Cancel the current segment without erasing preserved text or edits.
    pub fn cancel(&mut self) {
        self.appended.clear();
        self.accepting_final = false;
        self.last_final_empty = false;
        self.status = TranscriptStatus::Cancelled;
    }

    pub fn cancel_dictation(&mut self) {
        self.cancel();
    }

    /// Error and cancellation have the same text-preservation semantics.
    pub fn error(&mut self, message: impl Into<String>) {
        self.cancel();
        self.status = TranscriptStatus::Error(message.into());
    }

    /// Replace the complete editable transcript, as happens after a user edit.
    pub fn set_text(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.status = if text.trim().is_empty() {
            TranscriptStatus::Idle
        } else {
            TranscriptStatus::Ready
        };
        self.preserved = text;
        self.appended.clear();
        self.closed = false;
        self.accepting_final = false;
        self.last_final_empty = false;
    }

    pub fn clear(&mut self) {
        self.preserved.clear();
        self.appended.clear();
        self.status = TranscriptStatus::Idle;
        self.closed = false;
        self.accepting_final = true;
        self.last_final_empty = false;
    }

    /// The exact text currently visible in the editor.
    pub fn text(&self) -> String {
        append_dictation(&self.preserved, &self.appended)
    }

    pub fn current_text(&self) -> String {
        self.text()
    }

    pub fn preserved(&self) -> &str {
        &self.preserved
    }

    pub fn appended(&self) -> &str {
        &self.appended
    }

    pub fn provisional(&self) -> &str {
        &self.appended
    }

    pub fn status(&self) -> &TranscriptStatus {
        &self.status
    }

    pub fn status_message(&self) -> String {
        match &self.status {
            TranscriptStatus::Idle => String::new(),
            TranscriptStatus::Recording => "Listening…".into(),
            TranscriptStatus::Transcribing => "Transcribing…".into(),
            TranscriptStatus::Ready => "Ready.".into(),
            TranscriptStatus::NoSpeech => "No speech detected".into(),
            TranscriptStatus::Cancelled => "Cancelled.".into(),
            TranscriptStatus::Error(message) => format!("Error: {message}"),
            TranscriptStatus::Copied => "Copied to clipboard.".into(),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Return the action for a return-key/copy-key event. Blank transcripts
    /// are a no-op; Copy & Close remains distinct from Paste.
    pub fn action(&self, copy_only: bool) -> PanelAction {
        return_action(copy_only, &self.text())
    }

    pub fn copy_close_action(&self) -> PanelAction {
        self.action(true)
    }

    pub fn paste_action(&self) -> PanelAction {
        self.action(false)
    }

    /// Copy the exact non-blank transcript and mark the panel closed. The
    /// caller performs the native clipboard write; no paste or pasteboard
    /// restoration is implied by this operation.
    pub fn copy_and_close(&mut self) -> Option<String> {
        let text = self.text();
        if text.trim().is_empty() {
            return None;
        }
        self.closed = true;
        self.status = TranscriptStatus::Copied;
        Some(text)
    }

    /// Return text for a normal Paste action without closing the panel.
    pub fn paste(&self) -> Option<String> {
        let text = self.text();
        (!text.trim().is_empty()).then_some(text)
    }

    /// AI cleanup is skipped for an empty final transcription even when the
    /// preserved transcript contains older text.
    pub fn cleanup_needed(&self, enabled: bool) -> bool {
        enabled && !self.last_final_empty && !self.text().trim().is_empty()
    }
}

/// Descriptive aliases for clients that name the state rather than the buffer.
pub type Transcript = TranscriptBuffer;
pub type TranscriptState = TranscriptBuffer;
pub type DictationTranscript = TranscriptBuffer;
pub type DictationState = TranscriptBuffer;

/// Select the panel action without requiring a native window or pasteboard.
pub fn return_action(copy_only: bool, text: &str) -> PanelAction {
    if text.trim().is_empty() {
        PanelAction::Noop
    } else if copy_only {
        PanelAction::CopyAndClose
    } else {
        PanelAction::Paste
    }
}

/// Whether a cleanup pass should run for the supplied text.
pub fn cleanup_needed(text: &str, enabled: bool) -> bool {
    enabled && !text.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_without_replacing_existing_text() {
        assert_eq!(
            append_dictation("Existing text", "New words"),
            "Existing text New words"
        );
        assert_eq!(
            append_dictation("Existing text\n", "New words"),
            "Existing text\nNew words"
        );
        assert_eq!(append_dictation("", "  New words.  "), "New words.");
        assert_eq!(append_dictation("Keep this", "  "), "Keep this");
        assert_eq!(append_dictation("  ", "New"), "  New");
    }

    #[test]
    fn live_partials_replace_only_the_appended_portion() {
        let mut buffer = TranscriptBuffer::new("Already edited.");
        buffer.set_partial("New", "wor");
        assert_eq!(buffer.text(), "Already edited. New wor");
        buffer.set_partial("New", "world");
        assert_eq!(buffer.text(), "Already edited. New world");
        buffer.set_final("New world.");
        assert_eq!(buffer.text(), "Already edited. New world.");
        assert_eq!(buffer.preserved(), "Already edited.");
    }

    #[test]
    fn live_join_handles_empty_and_whitespace_parts() {
        assert_eq!(join_live("", "tentative"), "tentative");
        assert_eq!(join_live("stable", ""), "stable");
        assert_eq!(join_live("stable ", "tentative"), "stable tentative");
        assert_eq!(join_live(" ", " "), "");
    }

    #[test]
    fn final_commits_only_the_new_segment() {
        let mut transcript = Transcript::new("Existing text");
        transcript.begin();
        transcript.partial("provisional");
        assert_eq!(transcript.finish("New words"), Finish::Committed);
        assert_eq!(transcript.preserved(), "Existing text New words");
        assert_eq!(transcript.provisional(), "");
        assert_eq!(transcript.text(), "Existing text New words");
    }

    #[test]
    fn empty_final_preserves_text_and_skips_cleanup() {
        let mut transcript = Transcript::new("Keep me");
        transcript.begin();
        transcript.partial("silence");
        assert_eq!(transcript.finish(" \n\t"), Finish::Empty);
        assert_eq!(transcript.preserved(), "Keep me");
        assert_eq!(transcript.provisional(), "");
        assert_eq!(transcript.status(), &TranscriptStatus::NoSpeech);
        assert_eq!(transcript.status_message(), "No speech detected");
        assert!(!transcript.cleanup_needed(true));
        assert!(!cleanup_needed(" \n", true));
    }

    #[test]
    fn cancel_and_late_final_preserve_existing_text() {
        let mut transcript = Transcript::new("Existing text");
        transcript.begin();
        transcript.partial("discard this");
        transcript.cancel();
        assert_eq!(transcript.preserved(), "Existing text");
        assert_eq!(transcript.provisional(), "");
        assert_eq!(transcript.finish("late words"), Finish::Empty);
        assert_eq!(transcript.text(), "Existing text");
    }

    #[test]
    fn restart_and_user_edits_are_not_erased() {
        let mut transcript = Transcript::new("Existing text");
        transcript.begin();
        transcript.partial("discard this");
        assert_eq!(transcript.finish("New words"), Finish::Committed);
        transcript.set_text("Existing text New words — edited");
        transcript.begin();
        transcript.partial("next");
        assert_eq!(transcript.finish("next words"), Finish::Committed);
        assert_eq!(
            transcript.text(),
            "Existing text New words — edited next words"
        );
    }

    #[test]
    fn copy_and_close_is_distinct_from_paste_and_preserves_exact_text() {
        assert_eq!(
            return_action(true, " transcript "),
            PanelAction::CopyAndClose
        );
        assert_eq!(return_action(false, "transcript"), PanelAction::Paste);
        assert_eq!(return_action(true, " \n"), PanelAction::Noop);

        let mut transcript = Transcript::new(" transcript ");
        assert_eq!(transcript.copy_close_action(), PanelAction::CopyAndClose);
        assert_eq!(transcript.paste_action(), PanelAction::Paste);
        assert_eq!(transcript.copy_and_close(), Some(" transcript ".into()));
        assert!(transcript.is_closed());
        assert_eq!(transcript.paste(), Some(" transcript ".into()));

        let mut blank = Transcript::default();
        assert_eq!(blank.copy_and_close(), None);
        assert_eq!(blank.copy_close_action(), PanelAction::Noop);
    }
}
