import { invoke } from "@tauri-apps/api/core";

// Rust backend contract (Tauri v2 invoke):
// get_settings() -> settings object
// get_dictation_text() -> preserved transcript for a newly opened panel
// get_dictation_hotkey_request() -> pending native hotkey request ID
// save_settings({ settings })
// take_hotkeys_request() -> pending Hotkeys editor values
// save_hotkeys({ settings }) / set_hotkeys_editing({ editing })
// dictation_start({ model, language, cleanFillers, text })
// dictation_hotkey_start({ text, request })
// dictation_stop() -> optional string or { text, message }
// dictation_cancel() -> { text, message, generation }
// dictation_clean({ text }) -> optional string or { text, message }
// dictation_set_text({ text }) -> synchronized editable transcript
// copy_and_close({ text }) -> optional { message }
// paste_text({ text }) -> optional { message }
// dismiss_panel() -> cancels any recording and hides the panel
// resize_panel({ height }) -> fits the native window to its content
// A stop `text` value is the complete preserved-plus-final transcript; a clean
// `text` value is the cleaned transcript. Start receives the current transcript
// so the backend can preserve it across a recording.

export const DEFAULT_SETTINGS = Object.freeze({
  model: "parakeet-v3",
  language: "en",
  cleanFillers: true,
  hotkey: "Option + Shift + '",
});

const tauriWindow = typeof window === "undefined" ? undefined : window;
export const isTauri = Boolean(tauriWindow && "__TAURI_INTERNALS__" in tauriWindow);

function asResult(value) {
  if (typeof value === "string") return { text: value };
  return value && typeof value === "object" ? value : {};
}

function normalizeSettings(value) {
  const wrapped = value && typeof value === "object" && value.settings;
  const source = wrapped && typeof wrapped === "object" ? wrapped : value;
  const settings = source && typeof source === "object" ? source : {};

  return {
    model: typeof settings.model === "string" ? settings.model : DEFAULT_SETTINGS.model,
    language: typeof settings.language === "string" ? settings.language : DEFAULT_SETTINGS.language,
    cleanFillers: typeof settings.cleanFillers === "boolean"
      ? settings.cleanFillers
      : DEFAULT_SETTINGS.cleanFillers,
    hotkey: typeof settings.hotkey === "string"
      ? settings.hotkey
      : DEFAULT_SETTINGS.hotkey,
  };
}

const tauriBackend = {
  async getSettings() {
    return normalizeSettings(await invoke("get_settings"));
  },
  async getDictationText() {
    return await invoke("get_dictation_text");
  },
  async getDictationHotkeyRequest() {
    return await invoke("get_dictation_hotkey_request");
  },
  async startHotkey(text, request) {
    return await invoke("dictation_hotkey_start", { text, request });
  },
  async saveSettings(settings) {
    await invoke("save_settings", { settings });
  },
  async takeHotkeysRequest() {
    return await invoke("take_hotkeys_request");
  },
  async saveHotkeys(hotkeys) {
    await invoke("save_hotkeys", { settings: hotkeys });
  },
  async setHotkeysEditing(editing) {
    await invoke("set_hotkeys_editing", { editing });
  },
  async start(settings, text) {
    return asResult(await invoke("dictation_start", {
      model: settings.model,
      language: settings.language,
      cleanFillers: settings.cleanFillers,
      text,
    }));
  },
  async stop() {
    return asResult(await invoke("dictation_stop"));
  },
  async cancel() {
    return asResult(await invoke("dictation_cancel"));
  },
  async setText(text) {
    await invoke("dictation_set_text", { text });
  },
  async clean(text) {
    return asResult(await invoke("dictation_clean", { text }));
  },
  async copyAndClose(text) {
    return asResult(await invoke("copy_and_close", { text }));
  },
  async paste(text) {
    return asResult(await invoke("paste_text", { text }));
  },
  async dismiss() {
    await invoke("dismiss_panel");
  },
  async resizePanel(height) {
    await invoke("resize_panel", { height });
  },
};

// Keep `npm run dev` useful without a Rust process. This is not a fake STT engine.
let previewSettings = { ...DEFAULT_SETTINGS };
const previewBackend = {
  async getSettings() {
    return { ...previewSettings };
  },
  async getDictationText() {
    return "";
  },
  async getDictationHotkeyRequest() {
    return null;
  },
  async startHotkey() {},
  async saveSettings(settings) {
    previewSettings = { ...settings };
  },
  async takeHotkeysRequest() {
    return null;
  },
  async saveHotkeys(hotkeys) {
    previewSettings = { ...previewSettings, hotkey: hotkeys.dictate };
  },
  async setHotkeysEditing() {},
  async start() {
    return { message: "Preview recording · connect the Rust backend for transcription." };
  },
  async stop() {
    return { message: "Preview stopped · connect the Rust backend for transcription." };
  },
  async cancel() {},
  async setText() {},
  async clean(text) {
    return {
      text: text
        .replace(/\b(?:um|uh|er|ah)\b[,\s]*/gi, "")
        .replace(/\b([\p{L}\p{N}_]+)\s+\1\b/giu, "$1")
        .replace(/\s+([,.!?])/g, "$1")
        .replace(/\s{2,}/g, " ")
        .trim(),
      message: "Cleaned in browser preview.",
    };
  },
  async copyAndClose(text) {
    await writeClipboard(text);
    return { message: "Copied to clipboard in browser preview." };
  },
  async paste(text) {
    await writeClipboard(text);
    return { message: "Transcript copied for paste in browser preview." };
  },
  async dismiss() {},
  async resizePanel() {},
};

async function writeClipboard(text) {
  if (navigator.clipboard) await navigator.clipboard.writeText(text);
}

export const backend = isTauri ? tauriBackend : previewBackend;
