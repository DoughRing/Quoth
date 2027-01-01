//! The floating dictation panel window.
//!
//! The panel must accept typing while the app being dictated into stays in
//! front. AppKit only offers that on `NSPanel`, and Tauri creates an
//! `NSWindow`, so the window is converted to a panel the first time it opens.
//! It is hidden rather than closed, because Tauri would otherwise tear down a
//! converted window, and reopening keeps the transcript in place.
//!
//! It opens as a small strip just above the Dock. The page reports how tall its
//! content is, and the window grows upward to fit.

use super::AppState;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry};

const LABEL: &str = "dictation";
const WIDTH: f64 = 400.0;
/// The height of the empty panel, used until the page reports its own.
const HEIGHT: f64 = 125.0;

/// Show the panel and give it the keyboard, without activating Quoth.
pub(super) fn show(app: &AppHandle<Wry>) -> Result<(), String> {
    let window = match app.get_webview_window(LABEL) {
        Some(window) => window,
        None => WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("index.html".into()))
            .title("Quoth · Dictation")
            .inner_size(WIDTH, HEIGHT)
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
            // The page draws the strip that the title bar would take up.
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            // Buttons work on the first click, without focusing the panel first.
            .accept_first_mouse(true)
            .focused(false)
            .visible(false)
            .always_on_top(true)
            .visible_on_all_workspaces(true)
            .build()
            .map_err(|error| error.to_string())?,
    };
    #[cfg(target_os = "macos")]
    {
        if let Some(pid) = native::frontmost_other_app() {
            app.state::<AppState>()
                .paste_target
                .store(pid, Ordering::Release);
        }
        on_main_thread(&window, native::present_with_keyboard);
        // Typing goes to the web view, not to the window's title bar.
        let _ = window.with_webview(|webview| native::focus_webview(webview.inner()));
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    window.show().map_err(|error| error.to_string())
}

/// Fit the window to its content.
#[tauri::command]
pub(super) fn resize_panel(height: f64, app: AppHandle) {
    #[cfg(target_os = "macos")]
    if let Some(window) = app.get_webview_window(LABEL) {
        on_main_thread(&window, move |window| native::set_height(window, height));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (height, app);
}

pub(super) fn hide(app: &AppHandle<Wry>) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.hide();
    }
}

/// Hide the panel and wait for the target app to have the keyboard again.
pub(super) fn yield_keyboard(app: &AppHandle<Wry>) {
    #[cfg(target_os = "macos")]
    if let Some(window) = app.get_webview_window(LABEL) {
        let target = app.state::<AppState>().paste_target.load(Ordering::Acquire);
        on_main_thread(&window, move |window| native::yield_to(window, target));
        std::thread::sleep(Duration::from_millis(150));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

pub(super) fn show_without_focus(app: &AppHandle<Wry>) {
    #[cfg(target_os = "macos")]
    if let Some(window) = app.get_webview_window(LABEL) {
        on_main_thread(&window, |window| window.orderFrontRegardless());
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

/// Run AppKit work on the main thread and wait for it to finish.
#[cfg(target_os = "macos")]
fn on_main_thread(
    window: &WebviewWindow<Wry>,
    work: impl FnOnce(&objc2_app_kit::NSWindow) + Send + 'static,
) {
    let (done, finished) = std::sync::mpsc::channel();
    let target = window.clone();
    let queued = window.run_on_main_thread(move || {
        if let Ok(pointer) = target.ns_window() {
            // SAFETY: Tauri returns its live NSWindow, retained by `target`, and
            // this closure runs on the main thread.
            if let Some(window) = unsafe { pointer.cast::<objc2_app_kit::NSWindow>().as_ref() } {
                work(window);
            }
        }
        let _ = done.send(());
    });
    if queued.is_ok() {
        let _ = finished.recv_timeout(Duration::from_secs(2));
    }
}

#[cfg(target_os = "macos")]
mod native {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{define_class, msg_send, sel, ClassType, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplicationActivationOptions, NSPanel, NSResponder, NSRunningApplication, NSScreen,
        NSView, NSWindow, NSWindowButton, NSWindowCollectionBehavior, NSWindowStyleMask,
        NSWorkspace,
    };
    use objc2_foundation::NSObjectProtocol;
    use std::cell::Cell;
    use std::ffi::c_void;

    /// Same size as the two flags Tauri's own window class stores, because an
    /// object can only change to a class with an identical memory layout.
    #[derive(Debug)]
    struct WindowFlags {
        _unused: [Cell<bool>; 2],
    }

    define_class!(
        // SAFETY: NSPanel has no subclassing requirements, and this class does
        // not implement Drop.
        #[unsafe(super(NSPanel))]
        #[thread_kind = MainThreadOnly]
        #[name = "QuothDictationPanel"]
        #[ivars = WindowFlags]
        struct DictationPanel;

        impl DictationPanel {
            #[unsafe(method(canBecomeKeyWindow))]
            fn can_become_key_window(&self) -> bool {
                true
            }

            #[unsafe(method(canBecomeMainWindow))]
            fn can_become_main_window(&self) -> bool {
                false
            }
        }
    );

    /// Turn Tauri's window into a panel that can take the keyboard without
    /// activating Quoth. If the layouts ever differ, the window stays a normal
    /// one: typing still works, but clicking it brings Quoth to the front.
    fn become_panel(window: &NSWindow) {
        let class = DictationPanel::class();
        // Not a comparison of classes: AppKit inserts its own subclass when
        // something observes the window.
        if window.isKindOfClass(class) {
            return;
        }
        let object: &AnyObject = window;
        if object.class().instance_size() != class.instance_size() {
            eprintln!("quoth: dictation window cannot become a panel on this version of macOS");
            return;
        }
        // SAFETY: objc2 asks for a subclass of the current class, so that code
        // still holding the old type keeps working. Tauri's class is private, so
        // that is not possible, but what the rule protects still holds:
        // - Both classes are an NSWindow followed by the same two flags. NSPanel
        //   adds no storage, which the size comparison confirms, so Tauri still
        //   finds its flags where it expects them.
        // - Every method Tauri overrides or calls also exists on NSPanel.
        // - The window is never destroyed (see the module comment), so the old
        //   class's clean-up is never skipped.
        unsafe { AnyObject::set_class(object, class) };
        let Some(panel) = window.downcast_ref::<NSPanel>() else {
            return;
        };
        panel.setStyleMask(panel.styleMask() | NSWindowStyleMask::NonactivatingPanel);
        panel.setFloatingPanel(true);
        panel.setBecomesKeyOnlyIfNeeded(false);
        // Quoth is never the active app, so this would hide the panel at once.
        panel.setHidesOnDeactivate(false);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        // Neither applies to a small floating panel.
        for button in [
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ] {
            if let Some(button) = panel.standardWindowButton(button) {
                button.setHidden(true);
            }
        }
        place_above_dock(window);
        // AppKit only tells the window server about the nonactivating style
        // when a panel is created with it, not when it is added later.
        if panel.respondsToSelector(sel!(_setPreventsActivation:)) {
            // SAFETY: the selector exists and takes one BOOL.
            let _: () = unsafe { msg_send![panel, _setPreventsActivation: true] };
        }
    }

    /// Start at the bottom centre of the screen the user is working on. After
    /// that the panel stays wherever it is dragged.
    fn place_above_dock(window: &NSWindow) {
        const MARGIN: f64 = 16.0;
        let screen = MainThreadMarker::new().and_then(NSScreen::mainScreen);
        if let Some(screen) = screen {
            let usable = screen.visibleFrame();
            let mut frame = window.frame();
            frame.origin.x = usable.origin.x + (usable.size.width - frame.size.width) / 2.0;
            frame.origin.y = usable.origin.y + MARGIN;
            window.setFrame_display(frame, true);
        }
    }

    /// Change the height, keeping the bottom edge in place unless the top would
    /// leave the screen.
    pub(super) fn set_height(window: &NSWindow, height: f64) {
        // AppKit measures up from the bottom, so the origin is the bottom edge.
        let mut frame = window.frame();
        frame.size.height = height.clamp(80.0, 600.0);
        if let Some(screen) = window.screen() {
            let usable = screen.visibleFrame();
            let highest = usable.origin.y + usable.size.height - frame.size.height;
            frame.origin.y = frame.origin.y.min(highest);
        }
        window.setFrame_display(frame, true);
    }

    pub(super) fn present_with_keyboard(window: &NSWindow) {
        become_panel(window);
        window.orderFrontRegardless();
        window.makeKeyWindow();
    }

    pub(super) fn focus_webview(webview: *mut c_void) {
        // SAFETY: Tauri passes its live WKWebView on the main thread.
        let Some(view) = (unsafe { webview.cast::<NSView>().as_ref() }) else {
            return;
        };
        if let Some(window) = view.window() {
            let responder: &NSResponder = view;
            window.makeFirstResponder(Some(responder));
        }
    }

    pub(super) fn yield_to(window: &NSWindow, target: i32) {
        window.orderOut(None);
        // Normally the target never stopped being in front. This covers the
        // case where Quoth did come forward, such as after a dialog.
        if frontmost_other_app().is_none() {
            if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(target)
            {
                app.activateWithOptions(NSApplicationActivationOptions::empty());
            }
        }
    }

    pub(super) fn frontmost_other_app() -> Option<i32> {
        let front: Retained<NSRunningApplication> =
            NSWorkspace::sharedWorkspace().frontmostApplication()?;
        let pid = front.processIdentifier();
        (pid > 0 && pid as u32 != std::process::id()).then_some(pid)
    }
}
