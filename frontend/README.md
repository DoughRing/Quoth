# Quoth frontend

Plain JavaScript, HTML, and CSS with Vite as the only build tool. No UI framework
is used. From the repository root, run `npm install`, then `npm run dev` for a
browser preview or `npm run build` to produce `frontend/dist`.

The browser preview is honest about being a preview; it does not fake speech
recognition. In Tauri, `src/tauri.js` uses `@tauri-apps/api/core`.

## Rust command contract

The adapter in `src/tauri.js` uses these exact Tauri v2 invokes:

| Command | Payload | Result used by the UI |
| --- | --- | --- |
| `get_settings()` | none | settings object |
| `get_dictation_text()` | none | preserved transcript shown when the panel opens |
| `get_dictation_hotkey_request()` | none | pending native hotkey request ID, if any |
| `save_settings({ settings })` | settings object | ignored |
| `take_hotkeys_request()` | none | pending **Hotkeys…** editor values, if any |
| `save_hotkeys({ settings })` | `{ speak, pause, dictate }` | ignored |
| `set_hotkeys_editing({ editing })` | `{ editing }` | ignored |
| `dictation_start({ model, language, cleanFillers, text })` | top-level fields | optional result |
| `dictation_hotkey_start({ text, request })` | synchronized text and request ID | ignored |
| `dictation_stop()` | none | complete preserved-plus-final transcript or `{ text, message }` |
| `dictation_cancel()` | none | ignored |
| `dictation_clean({ text })` | `{ text }` | optional string or `{ text, message }` |
| `copy_and_close({ text })` | `{ text }` | optional `{ message }`; backend closes the panel |
| `paste_text({ text })` | `{ text }` | optional `{ message }` |

Settings contain `model`, `language`, `cleanFillers`, and `hotkey`. Use Serde
`rename_all = "camelCase"` for the Rust settings type. `dictation_start` receives
the three settings fields plus the current `text`, allowing the backend to preserve
the editable transcript. The frontend replaces the provisional text with the
stop result's complete `text`, so existing text and the final dictation are
preserved without duplication. Clean results also replace the transcript.

The native **Hotkeys…** action emits `hotkeys_requested`; the frontend also
checks `take_hotkeys_request()` during initialization so a newly created webview
cannot miss the event. A dictation hotkey emits `dictation_hotkey_requested`.
The frontend flushes `dictation_set_text` before calling `dictation_hotkey_start`,
while the backend retains a timeout fallback for a webview that never loads.

For a Tauri v2 `tauri.conf.json`, point the build at this directory:

```json
{
  "build": {
    "beforeDevCommand": "npm run dev",
    "devUrl": "http://localhost:1420",
    "beforeBuildCommand": "npm run build",
    "frontendDist": "../frontend/dist"
  }
}
```
