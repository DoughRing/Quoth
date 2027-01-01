//! The menu-bar icon and its menu.

use super::{dialogs, dictation, install, lock, panel, settings, updates, Action, AppState};
use crate::config::{local_tts_installed, Config};
use tauri::image::Image;
use tauri::menu::{
    CheckMenuItem, Menu, MenuBuilder, MenuEvent, MenuItem, MenuItemKind, SubmenuBuilder,
};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Wry};

const TRAY_ID: &str = "quoth-tray";

/// Submenu choices as (menu ID, saved value, label). Keeping them in one place
/// means the items, actions, and checkmarks cannot drift apart.
const STT_MODELS: &[(&str, &str, &str)] = &[
    ("model-parakeet-v3", "parakeet-v3", "Parakeet v3"),
    ("model-parakeet-v2", "parakeet-v2", "Parakeet v2"),
    (
        "model-whisper-large-v3",
        "whisper-large-v3",
        "Whisper large-v3",
    ),
    (
        "model-whisper-large-v3-turbo",
        "whisper-large-v3-turbo",
        "Whisper large-v3 Turbo",
    ),
];
const STT_LANGUAGES: &[(&str, &str, &str)] = &[
    ("language-en", "en", "English"),
    ("language-auto", "auto", "Auto-detect (Whisper)"),
    ("language-fr", "fr", "French"),
    ("language-de", "de", "German"),
    ("language-es", "es", "Spanish"),
    ("language-it", "it", "Italian"),
    ("language-pt", "pt", "Portuguese"),
    ("language-nl", "nl", "Dutch"),
    ("language-ja", "ja", "Japanese"),
    ("language-zh", "zh", "Chinese"),
];
const SPEEDS: &[(&str, f64, &str)] = &[
    ("speed-0.5", 0.5, "0.5×"),
    ("speed-0.75", 0.75, "0.75×"),
    ("speed-0.9", 0.9, "0.9×"),
    ("speed-1", 1.0, "1×"),
    ("speed-1.1", 1.1, "1.1×"),
    ("speed-1.25", 1.25, "1.25×"),
    ("speed-1.5", 1.5, "1.5×"),
    ("speed-2", 2.0, "2×"),
];

/// Whether a check item is on, or `None` if the ID is not a check item.
fn is_checked(config: &Config, id: &str) -> Option<bool> {
    let choice = |choices: &[(&str, &str, &str)], current: &str| {
        let &(_, value, _) = choices.iter().find(|choice| choice.0 == id)?;
        Some(value == current)
    };
    match id {
        "dictation-cleanup" => Some(config.stt_cleanup),
        "dictation-ai-cleanup" => Some(config.stt_ai_cleanup),
        "check-automatically" => Some(updates::automatic_checks_enabled(config)),
        _ => choice(STT_MODELS, &config.stt_model)
            .or_else(|| choice(STT_LANGUAGES, &config.stt_language))
            .or_else(|| {
                // The saved speed went through decimal text, so compare loosely.
                let &(_, speed, _) = SPEEDS.iter().find(|speed| speed.0 == id)?;
                Some((config.local_speed - speed).abs() < 1e-6)
            }),
    }
}

pub(super) fn create(app: &AppHandle<Wry>) -> tauri::Result<()> {
    let menu = build_menu(app)?;
    *lock(&app.state::<AppState>().tray_menu) = Some(menu.clone());
    TrayIconBuilder::with_id(TRAY_ID)
        .icon_templated(waveform_icon())
        .tooltip("Quoth")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(handle_event)
        .build(app)?;
    Ok(())
}

fn build_menu(app: &AppHandle<Wry>) -> tauri::Result<Menu<Wry>> {
    let config = app.state::<AppState>().config();
    let header = |id: &str, label: &str| MenuItem::with_id(app, id, label, false, None::<&str>);
    let check = |id: &str, label: &str| {
        let checked = is_checked(&config, id).unwrap_or(false);
        CheckMenuItem::with_id(app, id, label, true, checked, None::<&str>)
    };
    let choices = |title: &str, choices: &mut dyn Iterator<Item = (&str, &str)>| {
        let mut submenu = SubmenuBuilder::new(app, title);
        for (id, label) in choices {
            submenu = submenu.item(&check(id, label)?);
        }
        submenu.build()
    };

    let mut menu = MenuBuilder::new(app)
        .item(&header("dictation-header", "Dictation")?)
        .text("dictate", "Dictate…")
        .item(&choices(
            "Model",
            &mut STT_MODELS.iter().map(|&(id, _, label)| (id, label)),
        )?)
        .item(&choices(
            "Language",
            &mut STT_LANGUAGES.iter().map(|&(id, _, label)| (id, label)),
        )?)
        .item(&check("dictation-cleanup", "Deterministic Cleanup")?)
        .item(&check("dictation-ai-cleanup", "Dictation AI Cleanup")?)
        .separator()
        .item(&header("tts-header", "Text to Speech")?)
        .text("read-selection", "Read Selection")
        .text("stop-speaking", "Stop Speaking");
    menu = if local_tts_installed() {
        menu.item(&choices(
            "Speech Speed",
            &mut SPEEDS.iter().map(|&(id, _, label)| (id, label)),
        )?)
        .text("voice-mixer", "Voice Mixer…")
        .text("sentence-pause", "Sentence Pause…")
    } else {
        menu.text("install-local-tts", "Install Local TTS…")
    };
    menu.separator()
        .text("hotkeys", "Hotkeys…")
        .separator()
        .text("check-for-updates", "Check for Updates…")
        .item(&check("check-automatically", "Check Automatically")?)
        .separator()
        .text("quit", "Quit")
        .build()
}

/// Menu setters wait for the main thread, which is already busy with the menu
/// event that caused the change, so this runs on a worker. The lock makes each
/// worker read the latest settings before touching the menu.
pub(super) fn update_checks(app: &AppHandle<Wry>) {
    fn update(items: Vec<MenuItemKind<Wry>>, config: &Config) {
        for item in items {
            if let Some(submenu) = item.as_submenu() {
                update(submenu.items().unwrap_or_default(), config);
            } else if let Some(check) = item.as_check_menuitem() {
                if let Some(checked) = is_checked(config, check.id().as_ref()) {
                    let _ = check.set_checked(checked);
                }
            }
        }
    }
    on_worker(app, |app| {
        let state = app.state::<AppState>();
        let menu = lock(&state.tray_menu);
        if let Some(menu) = menu.as_ref() {
            update(menu.items().unwrap_or_default(), &state.config());
        }
    });
}

/// Replace the menu after the set of available items has changed.
pub(super) fn rebuild(app: &AppHandle<Wry>) {
    on_worker(app, |app| {
        let state = app.state::<AppState>();
        // Shared with `update_checks`, so it cannot update a menu that is no
        // longer shown.
        let mut current = lock(&state.tray_menu);
        let replaced = build_menu(app).and_then(|menu| {
            if let Some(tray) = app.tray_by_id(TRAY_ID) {
                tray.set_menu(Some(menu.clone()))?;
            }
            Ok(menu)
        });
        match replaced {
            Ok(menu) => *current = Some(menu),
            Err(error) => eprintln!("quoth: could not rebuild the menu: {error}"),
        }
    });
}

fn on_worker(app: &AppHandle<Wry>, work: impl FnOnce(&AppHandle<Wry>) + Send + 'static) {
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("quoth-menu".into())
        .spawn(move || work(&app));
    if let Err(error) = spawned {
        eprintln!("quoth: could not update the menu: {error}");
    }
}

/// Show a pause symbol in the menu bar while reading is paused.
pub(super) fn set_paused(app: &AppHandle<Wry>, paused: bool) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let icon = if paused {
            pause_icon()
        } else {
            waveform_icon()
        };
        if let Err(error) = tray.set_icon_templated(Some(icon)) {
            eprintln!("quoth: could not update the menu-bar icon: {error}");
        }
    }
}

fn handle_event(app: &AppHandle<Wry>, event: MenuEvent) {
    match event.id().as_ref() {
        "dictate" => {
            if let Err(error) = panel::show(app) {
                dialogs::alert("Quoth couldn’t open the dictation panel", error);
            }
        }
        "read-selection" => app.state::<AppState>().queue(Action::ReadSelection),
        "stop-speaking" => app.state::<AppState>().queue(Action::StopReading),
        "install-local-tts" => install::install_local_tts(app),
        "voice-mixer" => dialogs::alert(
            "Voice Mixer",
            "The Voice Mixer isn’t available in this version yet. Your current voice still \
             works, and you can change it with LOCAL_VOICE in ~/.config/quoth/config.",
        ),
        "sentence-pause" => edit_sentence_pause(app),
        "hotkeys" => settings::open_hotkeys(app),
        "check-for-updates" => updates::check(app, true),
        "check-automatically" => settings::change_or_alert(app, updates::toggle_automatic_checks),
        "dictation-cleanup" => {
            settings::change_or_alert(app, |config| config.stt_cleanup = !config.stt_cleanup);
        }
        "dictation-ai-cleanup" => {
            settings::change_or_alert(app, |config| config.stt_ai_cleanup = !config.stt_ai_cleanup);
        }
        "quit" => {
            dictation::dismiss(app);
            app.exit(0);
        }
        id => choose(app, id),
    }
}

fn choose(app: &AppHandle<Wry>, id: &str) {
    if let Some(&(_, model, _)) = STT_MODELS.iter().find(|choice| choice.0 == id) {
        settings::change_or_alert(app, |config| config.stt_model = model.into());
    } else if let Some(&(_, language, _)) = STT_LANGUAGES.iter().find(|choice| choice.0 == id) {
        settings::change_or_alert(app, |config| config.stt_language = language.into());
    } else if let Some(&(_, speed, _)) = SPEEDS.iter().find(|choice| choice.0 == id) {
        settings::change_or_alert(app, |config| config.local_speed = speed);
    }
}

fn edit_sentence_pause(app: &AppHandle<Wry>) {
    on_worker(app, |app| {
        let current = app.state::<AppState>().config().sentence_pause;
        let answer = dialogs::prompt(
            "Sentence Pause",
            "Pause between sentences, in milliseconds:",
            &current.to_string(),
        );
        let Some(answer) = answer else { return };
        match answer.trim().parse::<i32>() {
            Ok(pause) if pause >= 0 => {
                settings::change_or_alert(app, |config| config.sentence_pause = pause);
            }
            _ => dialogs::alert(
                "Sentence Pause",
                "Enter a whole number of milliseconds, such as 400. Use 0 for no pause.",
            ),
        }
    });
}

const ICON_SIZE: usize = 32;

fn waveform_icon() -> Image<'static> {
    draw_bars(&[(7, 1, 5), (12, 1, 11), (17, 1, 8), (22, 1, 13), (27, 1, 6)])
}

fn pause_icon() -> Image<'static> {
    draw_bars(&[(10, 4, 16), (18, 4, 16)])
}

/// Draw vertically centred bars, each given as (left edge, width, height).
/// macOS recolours template icons, so only their opacity matters.
fn draw_bars(bars: &[(usize, usize, usize)]) -> Image<'static> {
    let mut rgba = vec![0_u8; ICON_SIZE * ICON_SIZE * 4];
    for &(left, width, height) in bars {
        let top = ICON_SIZE / 2 - height / 2;
        for y in top..top + height {
            for x in left..left + width {
                let pixel = (y * ICON_SIZE + x) * 4;
                rgba[pixel..pixel + 4].fill(255);
            }
        }
    }
    Image::new_owned(rgba, ICON_SIZE as u32, ICON_SIZE as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exactly_one_choice_is_checked_in_each_submenu() {
        let mut config = Config::default();
        config.local_speed = 1.25 + f64::EPSILON;
        config.stt_language = "fr".into();
        let checked = |ids: Vec<&'static str>| -> Vec<&'static str> {
            ids.into_iter()
                .filter(|id| is_checked(&config, id) == Some(true))
                .collect()
        };
        assert_eq!(
            checked(SPEEDS.iter().map(|choice| choice.0).collect()),
            ["speed-1.25"]
        );
        assert_eq!(
            checked(STT_MODELS.iter().map(|choice| choice.0).collect()),
            ["model-parakeet-v3"]
        );
        assert_eq!(
            checked(STT_LANGUAGES.iter().map(|choice| choice.0).collect()),
            ["language-fr"]
        );
        assert_eq!(is_checked(&config, "quit"), None);
    }
}
