//! Reading the current selection aloud.

use super::{clipboard, dialogs, lock, settings, tray, AppState};
use crate::config::{helper_path, local_tts_installed};
use crate::preprocess::PreprocessPipeline;
use crate::tts::pipeline::{NativePlayback, SimpleSentenceSplitter, TtsPipeline};
use crate::tts::{CancellationToken, ProviderRegistry, TtsError, TtsRequest, KOKORO_PROVIDER};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Wry};

/// The request being read, if any. Its token carries both Stop and Pause.
#[derive(Default)]
pub(super) struct ReadingState {
    current: Option<CancellationToken>,
    generation: u64,
}

impl ReadingState {
    pub(super) fn is_active(&self) -> bool {
        self.current.is_some()
    }

    /// Replace whatever is being read and return the new request's identity.
    fn begin(&mut self, cancel: CancellationToken) -> u64 {
        self.stop();
        self.current = Some(cancel);
        self.generation
    }

    fn stop(&mut self) {
        if let Some(previous) = self.current.take() {
            previous.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// Clear a request that ended by itself. Returns false if it was already
    /// stopped or replaced, in which case its outcome no longer matters.
    fn finish(&mut self, generation: u64) -> bool {
        let current = self.is_active() && self.generation == generation;
        if current {
            self.current = None;
        }
        current
    }

    /// Pause or resume in place. Resuming must not start a new request: that
    /// would copy the selection again and read it from the beginning.
    fn toggle_pause(&self) -> Option<bool> {
        let current = self.current.as_ref()?;
        let paused = !current.is_paused();
        if paused {
            current.pause();
        } else {
            current.resume();
        }
        Some(paused)
    }
}

pub(super) fn toggle(app: &AppHandle<Wry>) {
    if lock(&app.state::<AppState>().reading).is_active() {
        stop(app);
    } else {
        start(app);
    }
}

pub(super) fn start(app: &AppHandle<Wry>) {
    if let Err(error) = try_start(app) {
        dialogs::alert("Quoth can’t read the selection", error);
    }
}

pub(super) fn stop(app: &AppHandle<Wry>) {
    lock(&app.state::<AppState>().reading).stop();
    tray::set_paused(app, false);
}

pub(super) fn toggle_pause(app: &AppHandle<Wry>) {
    let paused = lock(&app.state::<AppState>().reading).toggle_pause();
    if let Some(paused) = paused {
        tray::set_paused(app, paused);
    }
}

/// Stop reading and give the player a moment to exit and delete its audio.
pub(super) fn shutdown(app: &AppHandle<Wry>) {
    let state = app.state::<AppState>();
    lock(&state.reading).stop();
    let deadline = Instant::now() + Duration::from_secs(1);
    while state.active_readers.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn try_start(app: &AppHandle<Wry>) -> Result<(), String> {
    settings::reload(app);
    let state = app.state::<AppState>();
    let config = state.config();
    let provider = ProviderRegistry::from_config(&config)
        .and_then(|registry| registry.provider_optional(None))
        .map_err(|error| error.to_string())?;
    if provider.name() == KOKORO_PROVIDER && !local_tts_installed() {
        return Err(
            "Local TTS is not installed. Choose Install Local TTS… from the Quoth menu.".into(),
        );
    }
    let Some(text) = clipboard::copy_selection()? else {
        return Ok(());
    };

    let request = TtsRequest::new(
        text,
        config.local_voice,
        config.local_speed,
        config.tts.language,
    );
    // The pipeline owns preprocessing; normalizing the text here as well would
    // run those stages twice.
    let pipeline = TtsPipeline::new(
        PreprocessPipeline::from_environment(),
        Arc::new(SimpleSentenceSplitter),
        provider,
        Arc::new(NativePlayback),
    )
    .with_sentence_pause(Duration::from_millis(config.sentence_pause.max(0) as u64));

    let cancel = CancellationToken::new();
    let generation = lock(&state.reading).begin(cancel.clone());
    tray::set_paused(app, false);
    let app = app.clone();
    // Counted before the worker starts, so Quit cannot miss it.
    let running = ActiveReader::new(&state.active_readers);
    drop(tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let result = if confirm_audible() {
            pipeline.speak(&request, &cancel)
        } else {
            Err(TtsError::Cancelled)
        };
        // Done before anything below needs the main thread, which may be
        // waiting for this in `shutdown`.
        drop(running);
        if lock(&state.reading).finish(generation) {
            tray::set_paused(&app, false);
            match result {
                Ok(()) | Err(TtsError::Cancelled) => {}
                Err(error) => {
                    dialogs::alert("Quoth couldn’t finish reading", error.to_string());
                }
            }
        }
    }));
    Ok(())
}

struct ActiveReader(Arc<AtomicUsize>);

impl ActiveReader {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(count))
    }
}

impl Drop for ActiveReader {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Offer to unmute instead of reading to a silent Mac.
fn confirm_audible() -> bool {
    const UNMUTE: &str = "Unmute & Play";
    let helper = helper_path("quoth-audio");
    let succeeds = |argument: &str| {
        Command::new(&helper)
            .arg(argument)
            .status()
            .is_ok_and(|status| status.success())
    };
    if !succeeds("is-muted") {
        return true;
    }
    if dialogs::ask("Quoth", "Your Mac is muted.", &["Cancel", UNMUTE]).as_deref() != Some(UNMUTE) {
        return false;
    }
    succeeds("unmute");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_and_resume_keep_the_same_request() {
        let mut state = ReadingState::default();
        let cancel = CancellationToken::new();
        let generation = state.begin(cancel.clone());

        assert_eq!(state.toggle_pause(), Some(true));
        assert!(cancel.is_paused());
        assert_eq!(state.toggle_pause(), Some(false));
        assert!(!cancel.is_paused());

        assert!(!cancel.is_cancelled());
        assert!(state.finish(generation));
    }

    #[test]
    fn pause_is_ignored_when_nothing_is_active() {
        assert_eq!(ReadingState::default().toggle_pause(), None);
    }

    #[test]
    fn a_replaced_request_is_cancelled_and_cannot_finish_the_new_one() {
        let mut state = ReadingState::default();
        let first = CancellationToken::new();
        let old = state.begin(first.clone());
        let new = state.begin(CancellationToken::new());
        assert!(first.is_cancelled());
        assert!(!state.finish(old));
        assert!(state.is_active());
        assert!(state.finish(new));
        assert!(!state.is_active());
    }
}
