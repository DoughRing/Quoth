//! The dictation panel can only use Tauri's own features if a capability file
//! allows it. Without one the panel still opens and its buttons still work, but
//! live text and hotkeys silently stop arriving, so check the shipped files.

use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{get_ipc_response, mock_builder, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::WebviewWindowBuilder;

fn listen_from(label: &str) -> Result<(), serde_json::Value> {
    invoke_from(
        label,
        "plugin:event|listen",
        serde_json::json!({
            "event": "dictation_partial",
            "target": { "kind": "Any" },
            "handler": 0,
        }),
    )
}

fn invoke_from(
    label: &str,
    command: &str,
    arguments: serde_json::Value,
) -> Result<(), serde_json::Value> {
    let app = mock_builder()
        .build(tauri::generate_context!(test = true))
        .expect("app builds from tauri.conf.json");
    let window = WebviewWindowBuilder::new(&app, label, Default::default())
        .build()
        .expect("window builds");
    let request = InvokeRequest {
        cmd: command.into(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: "tauri://localhost".parse().unwrap(),
        body: InvokeBody::Json(arguments),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_string(),
    };
    get_ipc_response(&window, request).map(|_| ())
}

#[test]
fn the_dictation_panel_may_listen_for_backend_events() {
    assert_eq!(listen_from("dictation"), Ok(()));
}

#[test]
fn the_dictation_panel_may_be_dragged() {
    let drag = invoke_from(
        "dictation",
        "plugin:window|start_dragging",
        serde_json::json!({ "label": "dictation" }),
    );
    assert_eq!(drag, Ok(()));
}

#[test]
fn other_windows_get_no_access() {
    assert!(listen_from("something-else").is_err());
}
