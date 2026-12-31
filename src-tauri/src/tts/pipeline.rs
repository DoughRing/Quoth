use super::{CancellationToken, TtsError, TtsProvider, TtsRequest, TtsResponse};
use crate::preprocess::PreprocessPipeline;
use std::sync::Arc;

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
pub struct TtsPipeline {
    preprocess: PreprocessPipeline,
    splitter: Arc<dyn SentenceSplitter>,
    provider: Arc<dyn TtsProvider>,
    playback: Arc<dyn AudioPlayback>,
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
        }
    }

    pub fn speak(&self, request: &TtsRequest, cancel: &CancellationToken) -> Result<(), TtsError> {
        cancel.check()?;
        let normalized = self
            .preprocess
            .preprocess(&request.text, &request.language)
            .map_err(|error| TtsError::Provider(error.to_string()))?;
        let sentences = self.splitter.split(&normalized);
        for sentence in sentences {
            cancel.check()?;
            let mut sentence_request = request.clone();
            sentence_request.text = sentence;
            let response = self.provider.synthesize(&sentence_request, cancel)?;
            self.playback.play(&response, cancel)?;
        }
        Ok(())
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
        let Some((next_index, next)) = chars.peek().copied() else {
            let sentence = text[start..].trim();
            if !sentence.is_empty() {
                result.push(sentence.into());
            }
            start = text.len();
            break;
        };
        if !next.is_whitespace() {
            continue;
        }
        let prefix = text[start..=index].trim();
        if is_abbreviation(prefix) {
            continue;
        }
        let sentence = text[start..=index].trim();
        if !sentence.is_empty() {
            result.push(sentence.into());
        }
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
        let sentence = text[start..].trim();
        if !sentence.is_empty() {
            result.push(sentence.into());
        }
    }
    result
}

fn is_abbreviation(prefix: &str) -> bool {
    let last_word = prefix
        .split_whitespace()
        .last()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        last_word.as_str(),
        "mr." | "mrs." | "ms." | "dr." | "prof." | "sr." | "jr." | "st." | "vs." | "etc."
    )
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

    #[test]
    fn sentence_splitter_keeps_common_abbreviations_together() {
        assert_eq!(
            split_sentences("Dr. Smith arrived. He left!"),
            vec!["Dr. Smith arrived.", "He left!"]
        );
    }
}
