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
  settingsCancel: byId("settings-cancel-button"),
  settingsSave: byId("settings-save-button"),
  settingsStatus: byId("settings-status"),
  model: byId("setting-model"),
  language: byId("setting-language"),
  cleanFillers: byId("setting-clean-fillers"),
  hotkey: byId("setting-hotkey"),
  hotkeysDialog: byId("hotkeys-dialog"),
  hotkeysForm: byId("hotkeys-form"),
  hotkeysCancel: byId("hotkeys-cancel-button"),
  hotkeysSave: byId("hotkeys-save-button"),
  hotkeysStatus: byId("hotkeys-status"),
  hotkeySpeak: byId("hotkey-speak"),
  hotkeyPause: byId("hotkey-pause"),
  hotkeyDictate: byId("hotkey-dictate"),
};

const DEFAULT_HOTKEYS = Object.freeze({
  speak: "option+shift+/",
  pause: "option+space",
  dictate: DEFAULT_SETTINGS.hotkey,
});

let settings = { ...DEFAULT_SETTINGS };
let recording = false;
let busy = false;
let activeGeneration = null;
let finishedGeneration = null;
let transcriptSync = Promise.resolve();
let transcriptEditVersion = 0;
let initializationComplete = false;
const pendingHotkeyRequests = [];
let timerId;
let recordingStartedAt = 0;

function errorMessage(error) {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (error && typeof error === "object" && "message" in error) return String(error.message);
  return "Unexpected backend error.";
}

function generationOf(value) {
  return value && typeof value === "object" && Number.isInteger(value.generation)
    ? value.generation
    : null;
}

function isCurrentOrNewerGeneration(generation) {
  return generation !== null && (activeGeneration === null || generation >= activeGeneration);
}

function acceptTerminalGeneration(generation) {
  if (!isCurrentOrNewerGeneration(generation) || generation === finishedGeneration) return false;
  activeGeneration = generation;
  finishedGeneration = generation;
  return true;
}

function setStatus(message, tone = "neutral") {
  ui.status.textContent = message;
  // The strip shows one line; the tooltip has the rest of a long message.
  ui.status.title = message;
  ui.status.dataset.tone = tone;
  ui.statusIndicator.dataset.tone = tone;
  ui.status.setAttribute("aria-live", tone === "error" ? "assertive" : "polite");
}

function setSettingsStatus(message, tone = "neutral") {
  ui.settingsStatus.textContent = message;
  ui.settingsStatus.dataset.tone = tone;
}

// Two lines when empty, growing with the text until it starts to scroll.
function fitTranscript() {
  const chrome = 14;
  const line = 19;
  ui.transcript.style.height = "0";
  const height = Math.min(Math.max(ui.transcript.scrollHeight + 2, 2 * line + chrome), 8 * line + chrome);
  ui.transcript.style.height = `${height}px`;
}

// Keep the native window exactly as tall as what it shows.
function fitWindow() {
  const editor = [ui.settingsForm, ui.hotkeysForm].find((form) => form.offsetHeight > 0);
  void backend.resizePanel((editor || ui.panel).offsetHeight).catch(() => {});
}

function setTranscript(value) {
  ui.transcript.value = value;
  fitTranscript();
  // Follow the words as they arrive.
  ui.transcript.scrollTop = ui.transcript.scrollHeight;
  // Backend initialization and event delivery can populate the editor without
  // a DOM input event.  Refresh the action buttons in that path as well.
  updateControls();
}

// Input events can produce several invokes in quick succession. Keep them in
// order so the Rust buffer always represents the last visible editor value.
function queueTranscriptSync() {
  if (!isTauri) return Promise.resolve();
  const text = ui.transcript.value;
  const operation = transcriptSync.then(() => backend.setText(text));
  transcriptSync = operation.catch(() => {});
  return operation;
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
  ui.cancel.hidden = !recording;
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
    // Flush edits before the hotkey path can read the Rust buffer.
    await transcriptSync;
    const result = await backend.start(settings, ui.transcript.value);
    const generation = generationOf(result);
    if (!isCurrentOrNewerGeneration(generation) && generation !== null) return;

    if (generation !== null) activeGeneration = generation;
    const alreadyFinished = generation !== null && generation === finishedGeneration;
    if (!alreadyFinished) {
      if (!recording) startTimer();
      recording = true;
      if (typeof result.text === "string" && result.text) appendTranscript(result.text);
      setStatus(result.message || "Listening…", "active");
    }
  } catch (error) {
    setStatus(`Could not start recording: ${errorMessage(error)}`, "error");
  } finally {
    busy = false;
    updateControls();
  }
}

async function stopRecording() {
  if (busy || !recording) return;
  const generationAtStart = activeGeneration;
  busy = true;
  stopTimer();
  setStatus("Finishing transcript…", "active");
  updateControls();

  try {
    const result = await backend.stop();
    const generation = generationOf(result);
    const current = generation === null || generationAtStart === null ||
      (generation === generationAtStart && activeGeneration === generationAtStart);
    if (current) {
      if (generation !== null) {
        activeGeneration = generation;
        finishedGeneration = generation;
      }
      // The Rust stop command returns the complete preserved-plus-final
      // transcript, replacing the provisional partial rather than appending it.
      if (typeof result.text === "string") setTranscript(result.text);
      recording = false;
      stopTimer();
      const tone = typeof result.text === "string" && result.text && !/No speech detected/.test(result.message || "") ? "success" : "neutral";
      setStatus(result.message || (tone === "success" ? "Transcript ready." : "Recording stopped."), tone);
    }
  } catch (error) {
    if (generationAtStart === null || activeGeneration === generationAtStart) {
      recording = false;
      stopTimer();
      setStatus(`Could not stop recording: ${errorMessage(error)}`, "error");
    }
  } finally {
    // A newer hotkey generation must not be stopped by an older invoke.
    if (generationAtStart === null || activeGeneration === generationAtStart) {
      recording = false;
      stopTimer();
    }
    busy = false;
    updateControls();
  }
}

async function cancelRecording() {
  if (busy || !recording) return;
  const generationAtStart = activeGeneration;
  busy = true;
  setStatus("Cancelling recording…", "active");
  updateControls();

  try {
    const result = await backend.cancel();
    const generation = generationOf(result);
    const current = generation === null || generationAtStart === null ||
      (generation === generationAtStart && activeGeneration === generationAtStart);
    if (current) {
      if (generation !== null) {
        activeGeneration = generation;
        finishedGeneration = generation;
      }
      if (result && typeof result.text === "string") setTranscript(result.text);
      recording = false;
      stopTimer();
      setStatus(result && result.message ? result.message : "Recording cancelled.");
    }
  } catch (error) {
    if (generationAtStart === null || activeGeneration === generationAtStart) {
      setStatus(`Could not cancel recording: ${errorMessage(error)}`, "error");
    }
  } finally {
    if (generationAtStart === null || activeGeneration === generationAtStart) {
      recording = false;
      stopTimer();
    }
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
    await transcriptSync;
    const result = await backend.clean(ui.transcript.value);
    const generation = generationOf(result);
    // A hotkey can start a newer recording while this invoke is in flight.
    // Never let the older cleanup result replace that recording's transcript.
    if (recording || (generation !== null && activeGeneration !== null && generation !== activeGeneration)) return;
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
    await transcriptSync;
    const result = await backend.copyAndClose(ui.transcript.value);
    // In the app, copy_and_close also hides the panel.
    setStatus(result.message || "Copied to the clipboard.", "success");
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
    await transcriptSync;
    const result = await backend.paste(ui.transcript.value);
    setStatus(result.message || "Pasted into the previous app.", "success");
  } catch (error) {
    setStatus(`Could not paste transcript: ${errorMessage(error)}`, "error");
  } finally {
    busy = false;
    updateControls();
  }
}

async function clearTranscript() {
  if (busy || recording) return;
  busy = true;
  setTranscript("");
  setStatus("Clearing transcript…", "active");
  updateControls();

  try {
    await queueTranscriptSync();
    setStatus("Transcript cleared.");
  } catch (error) {
    setStatus(`Could not clear transcript: ${errorMessage(error)}`, "error");
  } finally {
    busy = false;
    updateControls();
  }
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

// The panel takes the keyboard when it opens, so put the cursor in the text.
function focusTranscript() {
  if (!ui.settingsDialog.open && !ui.hotkeysDialog.open) ui.transcript.focus();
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

function hotkeySymbols(hotkey) {
  const symbols = { control: "⌃", ctrl: "⌃", option: "⌥", alt: "⌥", shift: "⇧", command: "⌘", cmd: "⌘", space: "Space" };
  return hotkey.split("+").map((part) => symbols[part.trim().toLowerCase()] || part.trim().toUpperCase()).join("");
}

function updatePlaceholder() {
  ui.transcript.placeholder = `Hold ${hotkeySymbols(settings.hotkey)} to talk, or press Record`;
}

function openSettings() {
  populateSettings();
  setSettingsStatus("");
  if (!ui.settingsDialog.open) ui.settingsDialog.showModal();
}

function closeSettings() {
  if (ui.settingsDialog.open) ui.settingsDialog.close();
}

function setHotkeysStatus(message, tone = "neutral") {
  ui.hotkeysStatus.textContent = message;
  ui.hotkeysStatus.dataset.tone = tone;
}

function openHotkeysEditor(value) {
  if (ui.hotkeysDialog.open) return;
  const source = value && typeof value === "object" ? value : {};
  ui.hotkeySpeak.value = typeof source.speak === "string" ? source.speak : DEFAULT_HOTKEYS.speak;
  ui.hotkeyPause.value = typeof source.pause === "string" ? source.pause : DEFAULT_HOTKEYS.pause;
  ui.hotkeyDictate.value = typeof source.dictate === "string" ? source.dictate : DEFAULT_HOTKEYS.dictate;
  setHotkeysStatus("");
  if (ui.settingsDialog.open) ui.settingsDialog.close();
  void backend.setHotkeysEditing(true).catch(() => {});
  ui.hotkeysDialog.showModal();
}

function closeHotkeysEditor() {
  if (ui.hotkeysDialog.open) ui.hotkeysDialog.close();
  // Do not replay a cancelled request when this webview is recreated.
  void backend.takeHotkeysRequest().catch(() => {});
  void backend.setHotkeysEditing(false).catch(() => {});
}

function readHotkeys() {
  return {
    speak: ui.hotkeySpeak.value.trim(),
    pause: ui.hotkeyPause.value.trim(),
    dictate: ui.hotkeyDictate.value.trim(),
  };
}

async function saveHotkeys(event) {
  event.preventDefault();
  const nextHotkeys = readHotkeys();
  if (Object.values(nextHotkeys).some((value) => !value)) {
    setHotkeysStatus("Enter all three hotkeys before saving.", "error");
    return;
  }
  ui.hotkeysSave.disabled = true;
  setHotkeysStatus("Saving hotkeys…");
  try {
    await backend.saveHotkeys(nextHotkeys);
    // Keep the dictation settings form in sync when it is opened later.
    settings = { ...settings, hotkey: nextHotkeys.dictate };
    updatePlaceholder();
    closeHotkeysEditor();
    setStatus("Hotkeys saved.", "success");
  } catch (error) {
    setHotkeysStatus(`Could not save hotkeys: ${errorMessage(error)}`, "error");
  } finally {
    ui.hotkeysSave.disabled = false;
  }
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
  ui.clear.addEventListener("click", () => void clearTranscript());
  ui.cancel.addEventListener("click", () => void cancelRecording());
  ui.settings.addEventListener("click", openSettings);
  ui.settingsCancel.addEventListener("click", closeSettings);
  ui.settingsForm.addEventListener("submit", (event) => void saveSettings(event));
  ui.settingsDialog.addEventListener("click", (event) => {
    if (event.target === ui.settingsDialog) closeSettings();
  });
  ui.hotkeysCancel.addEventListener("click", closeHotkeysEditor);
  ui.hotkeysForm.addEventListener("submit", (event) => void saveHotkeys(event));
  ui.hotkeysDialog.addEventListener("click", (event) => {
    if (event.target === ui.hotkeysDialog) closeHotkeysEditor();
  });
  ui.hotkeysDialog.addEventListener("close", () => {
    void backend.setHotkeysEditing(false).catch(() => {});
  });

  ui.transcript.addEventListener("input", () => {
    transcriptEditVersion += 1;
    fitTranscript();
    updateControls();
    void queueTranscriptSync().catch((error) => {
      if (!recording && !busy) {
        setStatus(`Could not synchronize transcript: ${errorMessage(error)}`, "error");
      }
    });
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
    // An open dialog handles Escape itself.
    if (event.key !== "Escape" || busy || ui.settingsDialog.open || ui.hotkeysDialog.open) return;
    event.preventDefault();
    if (recording) void cancelRecording();
    else void backend.dismiss().catch((error) => setStatus(`Could not close the panel: ${errorMessage(error)}`, "error"));
  });
  window.addEventListener("focus", focusTranscript);
}

function startHotkeyFromFrontend(request) {
  if (!Number.isInteger(request)) return;
  if (!initializationComplete) {
    if (!pendingHotkeyRequests.includes(request)) pendingHotkeyRequests.push(request);
    return;
  }
  void (async () => {
    try {
      // The native event tap cannot wait for JavaScript.  This explicit start
      // command provides the missing flush and preserves the latest edit.
      await transcriptSync;
      await backend.startHotkey(ui.transcript.value, request);
    } catch (error) {
      setStatus(`Could not start hotkey dictation: ${errorMessage(error)}`, "error");
    }
  })();
}

async function bindTauriEvents() {
  if (!isTauri) return;
  try {
    await listen("hotkeys_requested", (event) => {
      openHotkeysEditor(event.payload);
      // The event was delivered; remove the initialization fallback copy.
      void backend.takeHotkeysRequest().catch(() => {});
    });
    // Hiding the panel must not leave an editor open behind it: the global
    // hotkeys are live again, and would fire while typing into it.
    await listen("panel_dismissed", () => {
      closeSettings();
      if (ui.hotkeysDialog.open) closeHotkeysEditor();
    });
    await listen("dictation_hotkey_requested", (event) => {
      const request = event.payload && event.payload.request;
      startHotkeyFromFrontend(request);
    });
    await listen("dictation_partial", (event) => {
      const data = event.payload;
      const generation = generationOf(data);
      if (!recording || generation === null || generation !== activeGeneration) return;
      if (typeof data.text !== "string") return;
      setTranscript(data.text);
    });
    await listen("dictation_final", (event) => {
      const data = event.payload;
      const generation = generationOf(data);
      if (!acceptTerminalGeneration(generation)) return;
      if (typeof data.transcript === "string") setTranscript(data.transcript);
      recording = false;
      stopTimer();
      setStatus(data.message || "Transcription complete.", /No speech detected/.test(data.message || "") ? "neutral" : "success");
      updateControls();
    });
    await listen("dictation_status", (event) => {
      const data = event.payload;
      const generation = generationOf(data);
      if (!isCurrentOrNewerGeneration(generation)) return;
      const active = data && data.active === true;
      if (active) {
        // A late active status for an already-finished generation is stale.
        if (generation === finishedGeneration && generation === activeGeneration) return;
        activeGeneration = generation;
      } else if (!acceptTerminalGeneration(generation)) {
        return;
      }

      if (data && typeof data.transcript === "string") setTranscript(data.transcript);
      if (active) {
        if (!recording) startTimer();
        recording = true;
      } else {
        recording = false;
        stopTimer();
      }
      const message = data && typeof data.message === "string" ? data.message : "";
      if (message) setStatus(message, active ? "active" : "neutral");
      updateControls();
    });
    await listen("dictation_error", (event) => {
      const data = event.payload;
      const message = typeof data === "string" ? data : data && data.message ? data.message : "Dictation failed.";
      const generation = generationOf(data);
      // Window and settings errors are not tied to a recording generation.
      // They must not stop a newer recording or erase its provisional text.
      if (generation === null) {
        setStatus(message, "error");
        return;
      }
      if (!acceptTerminalGeneration(generation)) return;
      if (data && typeof data.transcript === "string") setTranscript(data.transcript);
      recording = false;
      stopTimer();
      setStatus(message, "error");
      updateControls();
    });
  } catch (error) {
    setStatus(`Could not listen for dictation events: ${errorMessage(error)}`, "error");
  }
}

async function initialize() {
  bindEvents();
  if (isTauri) await bindTauriEvents();
  if (isTauri) {
    try {
      const pendingHotkeys = await backend.takeHotkeysRequest();
      if (pendingHotkeys) openHotkeysEditor(pendingHotkeys);
    } catch (error) {
      setStatus(`Could not load hotkeys: ${errorMessage(error)}`, "error");
    }
  }
  updatePlaceholder();
  fitTranscript();
  updateControls();
  const observer = new ResizeObserver(fitWindow);
  [ui.panel, ui.settingsForm, ui.hotkeysForm].forEach((element) => observer.observe(element));
  // The first focus event arrives before this page has loaded.
  focusTranscript();
  setStatus(isTauri ? "Ready to dictate." : "Browser preview · connect the Rust backend for dictation.");

  void (async () => {
    const editVersionAtStart = transcriptEditVersion;
    try {
      settings = await backend.getSettings();
      populateSettings();
      updatePlaceholder();
      if (isTauri) {
        const initialText = await backend.getDictationText();
        // Do not overwrite a hotkey recording that arrived while settings were
        // loading; its generation-scoped events own the visible state.
        if (!recording && activeGeneration === null && transcriptEditVersion === editVersionAtStart && typeof initialText === "string") {
          setTranscript(initialText);
        }
        if (!recording) setStatus("Ready to dictate.");
        try {
          const pendingDictationRequest = await backend.getDictationHotkeyRequest();
          // initializationComplete is still false, so this is queued behind
          // the preserved transcript and any edits made during loading.
          startHotkeyFromFrontend(pendingDictationRequest);
        } catch (error) {
          setStatus(`Could not load dictation hotkey: ${errorMessage(error)}`, "error");
        }
      }
    } catch (error) {
      setStatus(`Could not load settings: ${errorMessage(error)}`, "error");
    } finally {
      initializationComplete = true;
      const queuedRequests = pendingHotkeyRequests.splice(0);
      queuedRequests.forEach(startHotkeyFromFrontend);
    }
  })();
}

void initialize();
