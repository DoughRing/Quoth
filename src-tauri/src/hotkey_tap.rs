//! macOS global keyboard event tap.
//!
//! The tap runs its own CoreFoundation run loop on a dedicated thread. The
//! callback only decodes the event and asks `app` to schedule work; model
//! loading, clipboard access, and final transcription never block the tap.
//!
//! macOS refuses the tap until the user grants Accessibility access, so the
//! thread asks once and then waits. Hotkeys start working as soon as access is
//! granted, without restarting Quoth.

use crate::hotkeys::Modifiers;
use tauri::{AppHandle, Wry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotkeyEvent {
    pub key_code: u16,
    pub modifiers: Modifiers,
    pub key_down: bool,
    pub autorepeat: bool,
}

pub fn start(app: AppHandle<Wry>) -> Result<(), String> {
    native_start(app)
}

#[cfg(target_os = "macos")]
fn native_start(app: AppHandle<Wry>) -> Result<(), String> {
    std::thread::Builder::new()
        .name("quoth-hotkeys".into())
        .spawn(move || {
            let mut context = TapContext {
                tap: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
                app,
            };
            native::wait_for_accessibility();
            loop {
                match native::run(&mut context) {
                    Ok(()) => break,
                    Err(error) => eprintln!("quoth: {error} Trying again."),
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        })
        .map_err(|error| format!("could not start global hotkeys: {error}"))?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn native_start(_app: AppHandle<Wry>) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "macos")]
mod native {
    use super::{HotkeyEvent, TapContext};
    use crate::hotkeys::Modifiers;
    use core::ffi::c_void;
    use std::sync::atomic::Ordering;

    type EventRef = *mut c_void;
    type TapRef = *mut c_void;
    type RunLoopRef = *mut c_void;
    type RunLoopSourceRef = *mut c_void;
    type EventTapCallback =
        unsafe extern "C" fn(*const c_void, u32, EventRef, *const c_void) -> EventRef;

    const KEY_DOWN: u32 = 10;
    const KEY_UP: u32 = 11;
    const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
    const KEY_CODE_FIELD: u32 = 9;
    const AUTOREPEAT_FIELD: u32 = 8;
    const FLAG_SHIFT: u64 = 0x0002_0000;
    const FLAG_CONTROL: u64 = 0x0004_0000;
    const FLAG_ALTERNATE: u64 = 0x0008_0000;
    const FLAG_COMMAND: u64 = 0x0010_0000;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: Option<EventTapCallback>,
            user_info: *const c_void,
        ) -> TapRef;
        fn CGEventTapEnable(tap: TapRef, enable: bool);
        fn CGEventGetIntegerValueField(event: EventRef, field: u32) -> i64;
        fn CGEventGetFlags(event: EventRef) -> u64;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFMachPortCreateRunLoopSource(
            allocator: *const c_void,
            port: TapRef,
            order: isize,
        ) -> RunLoopSourceRef;
        fn CFRunLoopGetCurrent() -> RunLoopRef;
        fn CFRunLoopAddSource(run_loop: RunLoopRef, source: RunLoopSourceRef, mode: *const c_void);
        fn CFRunLoopRun();
        fn CFMachPortInvalidate(port: TapRef);
        fn CFRelease(object: *const c_void);
        static kCFRunLoopCommonModes: *const c_void;
    }

    /// Ask for Accessibility access if needed, then wait until it is granted.
    pub fn wait_for_accessibility() {
        use objc2_foundation::{NSDictionary, NSNumber, NSString};

        // SAFETY: takes no arguments and has no preconditions.
        if unsafe { AXIsProcessTrusted() } {
            return;
        }
        // The value of kAXTrustedCheckOptionPrompt, which shows macOS's own
        // request with a button that opens the right settings page.
        let prompt = NSString::from_str("AXTrustedCheckOptionPrompt");
        let options = NSDictionary::from_slices(&[&*prompt], &[&*NSNumber::new_bool(true)]);
        let options: *const NSDictionary<NSString, NSNumber> = &*options;
        // SAFETY: NSDictionary is toll-free bridged to CFDictionary, and it
        // outlives the call.
        unsafe { AXIsProcessTrustedWithOptions(options.cast()) };
        // SAFETY: as above.
        while !unsafe { AXIsProcessTrusted() } {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }

    pub fn run(context: &mut TapContext) -> Result<(), String> {
        let context_pointer = context as *mut TapContext as *const c_void;
        let event_mask = (1_u64 << KEY_DOWN) | (1_u64 << KEY_UP);
        // SAFETY: the context outlives the tap and its run loop. The callback
        // is an extern C function with the exact CoreGraphics ABI.
        let tap = unsafe {
            CGEventTapCreate(
                0, // kCGEventTapLocationHID
                0, // kCGEventTapPlacementHeadInsertEventTap
                0, // kCGEventTapOptionDefault
                event_mask,
                Some(event_tap_callback),
                context_pointer,
            )
        };
        if tap.is_null() {
            return Err("Could not install global hotkeys.".into());
        }
        context.tap.store(tap, Ordering::Release);

        // SAFETY: all pointers come from CoreFoundation create/get rules and
        // remain valid until after the run loop and tap are torn down.
        unsafe {
            let source = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
            if source.is_null() {
                CFMachPortInvalidate(tap);
                CFRelease(tap);
                context.tap.store(std::ptr::null_mut(), Ordering::Release);
                return Err("Could not create the global hotkey run-loop source.".into());
            }
            CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);
            CFRunLoopRun();
            context.tap.store(std::ptr::null_mut(), Ordering::Release);
            CFRelease(source);
            CFMachPortInvalidate(tap);
            CFRelease(tap);
        }
        Ok(())
    }

    unsafe extern "C" fn event_tap_callback(
        _proxy: *const c_void,
        event_type: u32,
        event: EventRef,
        user_info: *const c_void,
    ) -> EventRef {
        if user_info.is_null() || event.is_null() {
            return event;
        }
        let context = &*(user_info as *const TapContext);
        if event_type == TAP_DISABLED_BY_TIMEOUT || event_type == TAP_DISABLED_BY_USER_INPUT {
            let tap = context.tap.load(Ordering::Acquire);
            if !tap.is_null() {
                CGEventTapEnable(tap, true);
            }
            return event;
        }
        if event_type != KEY_DOWN && event_type != KEY_UP {
            return event;
        }

        let key_code = CGEventGetIntegerValueField(event, KEY_CODE_FIELD) as u16;
        let flags = CGEventGetFlags(event);
        let mut modifiers = Modifiers::default();
        if flags & FLAG_CONTROL != 0 {
            modifiers.insert(Modifiers::CONTROL);
        }
        if flags & FLAG_ALTERNATE != 0 {
            modifiers.insert(Modifiers::OPTION);
        }
        if flags & FLAG_SHIFT != 0 {
            modifiers.insert(Modifiers::SHIFT);
        }
        if flags & FLAG_COMMAND != 0 {
            modifiers.insert(Modifiers::COMMAND);
        }
        let decoded = HotkeyEvent {
            key_code,
            modifiers,
            key_down: event_type == KEY_DOWN,
            autorepeat: CGEventGetIntegerValueField(event, AUTOREPEAT_FIELD) != 0,
        };
        if crate::app::handle_hotkey_event(&context.app, decoded) {
            std::ptr::null_mut()
        } else {
            event
        }
    }
}

#[cfg(target_os = "macos")]
struct TapContext {
    tap: std::sync::atomic::AtomicPtr<core::ffi::c_void>,
    app: AppHandle<Wry>,
}
