import { listen } from "@tauri-apps/api/event";
import { backend, DEFAULT_SETTINGS, isTauri } from "./tauri.js";
import "./styles.css";

function byId(id) {
  const element = document.getElementById(id);
  if (!element) throw new Error(`Missing frontend element: #${id}`);
  return element;
}

const ui = {
  panel: byId("dictation-panel"),
  transcript: byId("transcript"),
  status: byId("status"),
  statusIndicator: byId("status-indicator"),
  timer: byId("recording-timer"),
  characterCount: byId("character-count"),
  record: byId("record-button"),
  recordLabel: byId("record-label"),
  clean: byId("clean-button"),
  paste: byId("paste-button"),
  copy: byId("copy-button"),
  clear: byId("clear-button"),
  cancel: byId("cancel-button"),
  settings: byId("settings-button"),
  settingsDialog: byId("settings-dialog"),
  settingsForm: byId("settings-form"),
  settingsClose: byId("settings-close-button"),
  settingsCancel: byId("settings-cancel-button"),
  settingsSave: byId("settings-save-button"),
  settingsStatus: byId("settings-status"),
  model: byId("setting-model"),
  language: byId("setting-language"),
  cleanFillers: byId("setting-clean-fillers"),
  hotkey: byId("setting-hotkey"),
};

let settings = { ...DEFAULT_SETTINGS };
let recording = false;
let busy = false;
let timerId;
let recordingStartedAt = 0;

function errorMessage(error) {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (error && typeof error === "object" && "message" in error) return String(error.message);
  return "Unexpected backend error.";
}

function setStatus(message, tone = "neutral") {
  ui.status.textContent = message;
  ui.status.dataset.tone = tone;
  ui.statusIndicator.dataset.tone = tone;
  ui.status.setAttribute("aria-live", tone === "error" ? "assertive" : "polite");
}

function setSettingsStatus(message, tone = "neutral") {
  ui.settingsStatus.textContent = message;
  ui.settingsStatus.dataset.tone = tone;
}

function updateTranscriptMeta() {
  const length = ui.transcript.value.length;
  ui.characterCount.textContent = `${length} character${length === 1 ? "" : "s"}`;
}

function setTranscript(value) {
  ui.transcript.value = value;
  updateTranscriptMeta();
}

function appendTranscript(addition) {
  if (!addition) return;
  const current = ui.transcript.value;
  const separator = current && !/\s$/.test(current) ? " " : "";
  setTranscript(`${current}${separator}${addition}`);
}

function updateControls() {
  const hasText = ui.transcript.value.trim().length > 0;
  ui.record.disabled = busy;
  ui.record.setAttribute("aria-pressed", String(recording));
  ui.record.classList.toggle("is-recording", recording);
  ui.recordLabel.textContent = recording ? "Stop" : "Record";
  ui.clean.disabled = busy || recording || !hasText;
  ui.paste.disabled = busy || recording || !hasText;
  ui.copy.disabled = busy || recording || !hasText;
  ui.clear.disabled = busy || recording || ui.transcript.value.length === 0;
  ui.cancel.disabled = busy || !recording;
  ui.settings.disabled = busy || recording;
  // Live STT events replace the provisional segment; keep the preserved text
  // stable while a recording is active. The panel becomes editable on stop.
  ui.transcript.readOnly = busy || recording;
  ui.panel.setAttribute("aria-busy", String(busy));
}

function updateTimer() {
  const elapsed = Math.max(0, Math.floor((Date.now() - recordingStartedAt) / 1000));
  const minutes = String(Math.floor(elapsed / 60)).padStart(2, "0");
  const seconds = String(elapsed % 60).padStart(2, "0");
  ui.timer.textContent = `${minutes}:${seconds}`;
}

function startTimer() {
  stopTimer();
  recordingStartedAt = Date.now();
  ui.timer.hidden = false;
  updateTimer();
  timerId = window.setInterval(updateTimer, 1000);
}

function stopTimer() {
  if (timerId !== undefined) window.clearInterval(timerId);
  timerId = undefined;
  ui.timer.hidden = true;
  ui.timer.textContent = "00:00";
}

async function startRecording() {
  if (busy || recording) return;
  busy = true;
  setStatus("Starting recording…", "active");
  updateControls();

  try {
    const result = await backend.start(settings, ui.transcript.value);
    recording = true;
    startTimer();
    if (typeof result.text === "string" && result.text) appendTranscript(result.text);
    setStatus(result.message || "Listening…", "active");
  } catch (error) {
    setStatus(`Could not start recording: ${errorMessage(error)}`, "error");
  } finally {
    busy = false;
    updateControls();
  }
}

async function stopRecording() {
  if (busy || !recording) return;
  busy = true;
  stopTimer();
  setStatus("Finishing transcript…", "active");
  updateControls();

  try {
    const result = await backend.stop();
    // The Rust stop command returns the complete preserved-plus-final
    // transcript, replacing the provisional partial rather than appending it.
    if (typeof result.text === "string" && result.text) setTranscript(result.text);
    const tone = typeof result.text === "string" && result.text && !/No speech detected/.test(result.message || "") ? "success" : "neutral";
    setStatus(result.message || (tone === "success" ? "Transcript ready." : "Recording stopped."), tone);
  } catch (error) {
    setStatus(`Could not stop recording: ${errorMessage(error)}`, "error");
  } finally {
    recording = false;
    busy = false;
    stopTimer();
    updateControls();
  }
}

async function cancelRecording() {
  if (busy || !recording) return;
  busy = true;
  setStatus("Cancelling recording…", "active");
  updateControls();

  try {
    await backend.cancel();
    recording = false;
    stopTimer();
    setStatus("Recording cancelled.");
  } catch (error) {
    setStatus(`Could not cancel recording: ${errorMessage(error)}`, "error");
  } finally {
    busy = false;
    updateControls();
  }
}

async function cleanUp() {
  if (busy || recording || !ui.transcript.value.trim()) return;
  busy = true;
  setStatus("Cleaning up transcript…", "active");
  updateControls();

  try {
    const result = await backend.clean(ui.transcript.value);
    if (typeof result.text === "string") setTranscript(result.text);
    setStatus(result.message || "Transcript cleaned.", "success");
  } catch (error) {
    setStatus(`Could not clean transcript: ${errorMessage(error)}`, "error");
  } finally {
    busy = false;
    updateControls();
  }
}

async function copyAndClose() {
  if (busy || recording || !ui.transcript.value.trim()) return;
  busy = true;
  setStatus("Copying transcript…", "active");
  updateControls();

  try {
    const result = await backend.copyAndClose(ui.transcript.value);
    setStatus(result.message || "Copied and closed.", "success");
    // The Rust copy_and_close command owns closing the Tauri panel.
    if (!isTauri) window.close();
  } catch (error) {
    setStatus(`Could not copy transcript: ${errorMessage(error)}`, "error");
  } finally {
    busy = false;
    updateControls();
  }
}

async function pasteText() {
  if (busy || recording || !ui.transcript.value.trim()) return;
  busy = true;
  setStatus("Pasting transcript…", "active");
  updateControls();

  try {
    const result = await backend.paste(ui.transcript.value);
    setStatus(result.message || "Pasted into the previous app.", "success");
  } catch (error) {
    setStatus(`Could not paste transcript: ${errorMessage(error)}`, "error");
  } finally {
    busy = false;
    updateControls();
  }
}

function clearTranscript() {
  if (busy || recording) return;
  setTranscript("");
  setStatus("Transcript cleared.");
  updateControls();
}

function setSelectValue(select, value) {
  if (![...select.options].some((option) => option.value === value)) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = value;
    select.append(option);
  }
  select.value = value;
}

function populateSettings() {
  setSelectValue(ui.model, settings.model);
  setSelectValue(ui.language, settings.language);
  ui.cleanFillers.checked = settings.cleanFillers;
  ui.hotkey.value = settings.hotkey;
}

function readSettings() {
  return {
    model: ui.model.value,
    language: ui.language.value,
    cleanFillers: ui.cleanFillers.checked,
    hotkey: ui.hotkey.value.trim(),
  };
}

function updatePlaceholder() {
  ui.transcript.placeholder = `Hold ${settings.hotkey} or select Record to begin…`;
}

function openSettings() {
  populateSettings();
  setSettingsStatus("");
  if (!ui.settingsDialog.open) ui.settingsDialog.showModal();
}

function closeSettings() {
  if (ui.settingsDialog.open) ui.settingsDialog.close();
}

async function saveSettings(event) {
  event.preventDefault();
  const nextSettings = readSettings();
  if (!nextSettings.hotkey) {
    setSettingsStatus("Enter a hotkey before saving.", "error");
    ui.hotkey.focus();
    return;
  }

  ui.settingsSave.disabled = true;
  setSettingsStatus("Saving settings…");
  try {
    await backend.saveSettings(nextSettings);
    settings = nextSettings;
    updatePlaceholder();
    closeSettings();
    setStatus("Settings saved.", "success");
  } catch (error) {
    setSettingsStatus(`Could not save settings: ${errorMessage(error)}`, "error");
  } finally {
    ui.settingsSave.disabled = false;
  }
}

function bindEvents() {
  ui.record.addEventListener("click", () => {
    if (recording) void stopRecording();
    else void startRecording();
  });
  ui.clean.addEventListener("click", () => void cleanUp());
  ui.paste.addEventListener("click", () => void pasteText());
  ui.copy.addEventListener("click", () => void copyAndClose());
  ui.clear.addEventListener("click", clearTranscript);
  ui.cancel.addEventListener("click", () => void cancelRecording());
  ui.settings.addEventListener("click", openSettings);
  ui.settingsClose.addEventListener("click", closeSettings);
  ui.settingsCancel.addEventListener("click", closeSettings);
  ui.settingsForm.addEventListener("submit", (event) => void saveSettings(event));
  ui.settingsDialog.addEventListener("click", (event) => {
    if (event.target === ui.settingsDialog) closeSettings();
  });

  ui.transcript.addEventListener("input", () => {
    updateTranscriptMeta();
    updateControls();
  });
  ui.transcript.addEventListener("keydown", (event) => {
    if (event.key !== "Enter") return;
    if (event.altKey) {
      event.preventDefault();
      if (!ui.copy.disabled) void copyAndClose();
      return;
    }
    if (!event.shiftKey && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      if (!ui.paste.disabled) void pasteText();
    }
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && recording && !busy && !ui.settingsDialog.open) {
      event.preventDefault();
      void cancelRecording();
    }
  });
}

async function bindTauriEvents() {
  if (!isTauri) return;
  try {
    await listen("dictation_partial", (event) => {
      const data = event.payload;
      if (!recording || !data || typeof data.text !== "string") return;
      setTranscript(data.text);
    });
    await listen("dictation_final", (event) => {
      const data = event.payload;
      const transcript = data && typeof data.transcript === "string"
        ? data.transcript
        : data && typeof data.text === "string" ? data.text : null;
      if (transcript === null) return;
      setTranscript(transcript);
      recording = false;
      stopTimer();
      setStatus(data.message || "Transcription complete.", /No speech detected/.test(data.message || "") ? "neutral" : "success");
      updateControls();
    });
    await listen("dictation_status", (event) => {
      const data = event.payload;
      const message = data && typeof data.message === "string" ? data.message : "";
      if (message) setStatus(message, data && data.active === false ? "neutral" : "active");
    });
    await listen("dictation_error", (event) => {
      const data = event.payload;
      const message = typeof data === "string" ? data : data && data.message ? data.message : "Dictation failed.";
      recording = false;
      stopTimer();
      setStatus(message, "error");
      updateControls();
    });
  } catch (error) {
    setStatus(`Could not listen for dictation events: ${errorMessage(error)}`, "error");
  }
}

function initialize() {
  bindEvents();
  if (isTauri) void bindTauriEvents();
  updatePlaceholder();
  updateTranscriptMeta();
  updateControls();
  setStatus(isTauri ? "Ready to dictate." : "Browser preview · connect the Rust backend for dictation.");

  void (async () => {
    try {
      settings = await backend.getSettings();
      populateSettings();
      updatePlaceholder();
      if (isTauri) {
        const initialText = await backend.getDictationText();
        if (typeof initialText === "string") setTranscript(initialText);
        setStatus("Ready to dictate.");
      }
    } catch (error) {
      setStatus(`Could not load settings: ${errorMessage(error)}`, "error");
    }
  })();
}

initialize();
