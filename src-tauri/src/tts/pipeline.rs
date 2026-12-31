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
        let mut child = Command::new("afplay")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;

        // afplay has no pause command of its own. Suspending and continuing the
        // same process keeps its audio position and, importantly, does not cause
        // the app to synthesize or play the selection again on Resume.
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
}
