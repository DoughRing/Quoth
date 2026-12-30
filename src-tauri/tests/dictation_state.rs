//! Backend-independent hotkey and dictation state contract scaffold.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    StartDictation,
    StopDictation,
    ToggleSpeech,
    TogglePause,
    Consume,
    PassThrough,
}

#[derive(Clone, Copy)]
struct KeyEvent {
    down: bool,
    keycode: u16,
    modifiers: u8,
    autorepeat: bool,
}

const OPTION: u8 = 0b0001;
const OPTION_SHIFT: u8 = 0b0011;

#[derive(Default)]
struct Hotkeys {
    dictate_held: bool,
    pause_armed: bool,
}

impl Hotkeys {
    fn handle(&mut self, event: KeyEvent) -> Action {
        if event.keycode == 39 {
            if event.down && event.modifiers == OPTION_SHIFT {
                if !event.autorepeat && !self.dictate_held {
                    self.dictate_held = true;
                    return Action::StartDictation;
                }
                return Action::Consume;
            }
            if !event.down && self.dictate_held {
                self.dictate_held = false;
                return Action::StopDictation;
            }
        }
        if event.down && event.keycode == 44 && event.modifiers == OPTION_SHIFT && !event.autorepeat
        {
            return Action::ToggleSpeech;
        }
        if event.down && event.keycode == 49 && event.modifiers == OPTION && self.pause_armed {
            return if event.autorepeat {
                Action::Consume
            } else {
                Action::TogglePause
            };
        }
        Action::PassThrough
    }
}

fn key(down: bool, keycode: u16, modifiers: u8, autorepeat: bool) -> KeyEvent {
    KeyEvent {
        down,
        keycode,
        modifiers,
        autorepeat,
    }
}

#[test]
fn dictation_key_up_stops_after_modifiers_are_released() {
    let mut hotkeys = Hotkeys::default();
    assert_eq!(
        hotkeys.handle(key(true, 39, OPTION_SHIFT, false)),
        Action::StartDictation
    );
    assert_eq!(
        hotkeys.handle(key(false, 39, 0, false)),
        Action::StopDictation
    );
}

#[test]
fn autorepeat_does_not_restart_dictation() {
    let mut hotkeys = Hotkeys::default();
    assert_eq!(
        hotkeys.handle(key(true, 39, OPTION_SHIFT, false)),
        Action::StartDictation
    );
    assert_eq!(
        hotkeys.handle(key(true, 39, OPTION_SHIFT, true)),
        Action::Consume
    );
    assert_eq!(
        hotkeys.handle(key(false, 39, OPTION_SHIFT, false)),
        Action::StopDictation
    );
}

#[test]
fn pause_is_only_consumed_while_playback_is_active() {
    let mut hotkeys = Hotkeys::default();
    assert_eq!(
        hotkeys.handle(key(true, 49, OPTION, false)),
        Action::PassThrough
    );
    hotkeys.pause_armed = true;
    assert_eq!(
        hotkeys.handle(key(true, 49, OPTION, false)),
        Action::TogglePause
    );
}

#[derive(Debug, PartialEq, Eq)]
enum Finish {
    Committed,
    Empty,
}

#[derive(Default)]
struct Transcript {
    preserved: String,
    provisional: String,
}

impl Transcript {
    fn new(preserved: &str) -> Self {
        Self {
            preserved: preserved.into(),
            provisional: String::new(),
        }
    }

    fn begin(&mut self) {
        self.provisional.clear();
    }

    fn partial(&mut self, text: &str) {
        self.provisional = text.into();
    }

    fn finish(&mut self, final_text: &str) -> Finish {
        let addition = final_text.trim();
        if addition.is_empty() {
            self.provisional.clear();
            return Finish::Empty;
        }
        if !self.preserved.is_empty()
            && !self.preserved.ends_with(' ')
            && !self.preserved.ends_with('\n')
            && !self.preserved.ends_with('\t')
        {
            self.preserved.push(' ');
        }
        self.preserved.push_str(addition);
        self.provisional.clear();
        Finish::Committed
    }

    fn cancel(&mut self) {
        self.provisional.clear();
    }
}

fn cleanup_needed(text: &str, enabled: bool) -> bool {
    enabled && !text.trim().is_empty()
}

#[test]
fn restart_and_cancel_preserve_existing_text() {
    let mut transcript = Transcript::new("Existing text");
    transcript.begin();
    transcript.partial("provisional");
    assert_eq!(transcript.finish("New words"), Finish::Committed);
    assert_eq!(transcript.preserved, "Existing text New words");

    transcript.begin();
    transcript.partial("discard this");
    transcript.cancel();
    assert_eq!(transcript.preserved, "Existing text New words");
    assert!(transcript.provisional.is_empty());
}

#[test]
fn empty_final_transcription_preserves_text_and_skips_cleanup() {
    let mut transcript = Transcript::new("Keep me");
    transcript.begin();
    transcript.partial("silence");
    assert_eq!(transcript.finish(" \n\t"), Finish::Empty);
    assert_eq!(transcript.preserved, "Keep me");
    assert!(transcript.provisional.is_empty());
    assert!(!cleanup_needed(" \n", true));
}

#[derive(Debug, PartialEq, Eq)]
enum PanelAction {
    CopyAndClose,
    Paste,
    Noop,
}

fn return_action(copy_only: bool, text: &str) -> PanelAction {
    if text.trim().is_empty() {
        PanelAction::Noop
    } else if copy_only {
        PanelAction::CopyAndClose
    } else {
        PanelAction::Paste
    }
}

#[test]
fn copy_and_close_is_distinct_from_paste() {
    assert_eq!(
        return_action(true, " transcript "),
        PanelAction::CopyAndClose
    );
    assert_eq!(return_action(false, "transcript"), PanelAction::Paste);
    assert_eq!(return_action(true, " \n"), PanelAction::Noop);
}
