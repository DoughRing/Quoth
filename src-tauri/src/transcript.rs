//! The text in the dictation panel.

/// The user's text plus the words of the recording in progress. Live words are
/// replaced by every update and never change the text before them, so stopping,
/// cancelling, or an error cannot lose anything the user already had.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TranscriptBuffer {
    kept: String,
    live: String,
}

impl TranscriptBuffer {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            kept: text.into(),
            live: String::new(),
        }
    }

    /// Show the words recognised so far: a settled part and a part that may
    /// still change.
    pub fn update_live(&mut self, stable: &str, tentative: &str) {
        self.live = append_dictation(stable.trim(), tentative);
    }

    /// Replace the live words with the final text. Silence adds nothing.
    pub fn finish(&mut self, dictation: &str) {
        self.kept = append_dictation(&self.kept, dictation);
        self.live.clear();
    }

    /// Drop the live words.
    pub fn cancel(&mut self) {
        self.live.clear();
    }

    /// Exactly what the editor shows.
    pub fn text(&self) -> String {
        append_dictation(&self.kept, &self.live)
    }
}

/// Add dictated words after existing text, separated by a space if needed. The
/// existing text is never trimmed or changed.
fn append_dictation(existing: &str, dictation: &str) -> String {
    let dictation = dictation.trim();
    let separator =
        if existing.is_empty() || dictation.is_empty() || existing.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
    format!("{existing}{separator}{dictation}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_is_appended_without_changing_existing_text() {
        for (existing, dictation, expected) in [
            ("Existing text", "New words", "Existing text New words"),
            ("Existing text\n", "New words", "Existing text\nNew words"),
            ("", "  New words.  ", "New words."),
            ("Keep this ", "  ", "Keep this "),
            ("  ", "New", "  New"),
        ] {
            assert_eq!(append_dictation(existing, dictation), expected);
        }
    }

    #[test]
    fn live_words_are_replaced_by_each_update_and_by_the_final_text() {
        let mut buffer = TranscriptBuffer::new("Already edited.");
        buffer.update_live("New", "wor");
        assert_eq!(buffer.text(), "Already edited. New wor");
        buffer.update_live("New ", "world");
        assert_eq!(buffer.text(), "Already edited. New world");
        buffer.update_live("", "New world again");
        assert_eq!(buffer.text(), "Already edited. New world again");
        buffer.finish("New world.");
        assert_eq!(buffer.text(), "Already edited. New world.");
        buffer.finish("And more.");
        assert_eq!(buffer.text(), "Already edited. New world. And more.");
    }

    #[test]
    fn silence_and_cancellation_keep_only_the_existing_text() {
        let mut buffer = TranscriptBuffer::new("Keep me");
        buffer.update_live("um", "");
        buffer.finish(" \n\t");
        assert_eq!(buffer.text(), "Keep me");
        buffer.update_live("discard", "this");
        buffer.cancel();
        assert_eq!(buffer.text(), "Keep me");
    }
}
