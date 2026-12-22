#[cfg(target_os = "macos")]
use std::sync::OnceLock;

use tauri::{AppHandle, LogicalSize, Manager, WebviewWindow, Window};
#[cfg(not(target_os = "macos"))]
use tauri::PhysicalPosition;

pub const MAIN_WINDOW: &str = "main";
pub const CALL_HUD_WINDOW: &str = "call-hud";
pub const MESSAGE_HUD_WINDOW: &str = "message-hud";

const HUD_WIDTH: f64 = 432.0;
const HUD_HEIGHT_COMPACT: f64 = 112.0;
const HUD_HEIGHT_WAITING: f64 = 166.0;
const MSG_HUD_WIDTH: f64 = 376.0;
const MSG_HUD_HEIGHT_COMPACT: f64 = 104.0;
const MSG_HUD_HEIGHT_OTP: f64 = 148.0;
const HUD_STACK_GAP: f64 = 8.0;
const HUD_MARGIN: f64 = 12.0;

pub const MAIN_DEFAULT_WIDTH: u32 = 760;
pub const MAIN_DEFAULT_HEIGHT: u32 = 540;
const MAIN_MIN_WIDTH: f64 = 660.0;
const MAIN_MIN_HEIGHT: f64 = 500.0;
const MAIN_MAX_WIDTH: f64 = 920.0;
const MAIN_MAX_HEIGHT: f64 = 680.0;

pub fn clamp_main_size(width: u32, height: u32) -> (u32, u32) {
    let w = (f64::from(width)).clamp(MAIN_MIN_WIDTH, MAIN_MAX_WIDTH).round() as u32;
    let h = (f64::from(height)).clamp(MAIN_MIN_HEIGHT, MAIN_MAX_HEIGHT).round() as u32;
    (w, h)
}

/// Converts a physical `WindowEvent::Resized` size to clamped logical dimensions,
/// ignoring minimized or zero-sized transient events.
pub fn logical_main_size(window: &Window, physical_width: u32, physical_height: u32) -> Option<(u32, u32)> {
    if physical_width == 0 || physical_height == 0 || window.is_minimized().unwrap_or(false) {
        return None;
    }
    let scale = window.scale_factor().ok().filter(|s| *s > 0.0).unwrap_or(1.0);
    let logical_w = (f64::from(physical_width) / scale).round();
    let logical_h = (f64::from(physical_height) / scale).round();
    if logical_w < MAIN_MIN_WIDTH * 0.5 || logical_h < MAIN_MIN_HEIGHT * 0.5 {
        return None;
    }
    Some(clamp_main_size(logical_w as u32, logical_h as u32))
}

/// Enforces the compact resize range on `main`, restores its saved size, and prevents macOS Full Screen.
pub fn configure_main_window(app: &AppHandle, saved_size: Option<(u32, u32)>) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let _ = window.set_maximizable(false);
    let _ = window.set_min_size(Some(LogicalSize::new(MAIN_MIN_WIDTH, MAIN_MIN_HEIGHT)));
    let _ = window.set_max_size(Some(LogicalSize::new(MAIN_MAX_WIDTH, MAIN_MAX_HEIGHT)));
    if let Some((width, height)) = saved_size {
        let (width, height) = clamp_main_size(width, height);
        let _ = window.set_size(LogicalSize::new(f64::from(width), f64::from(height)));
    }
    disable_main_fullscreen(&window);
}

/// Creates the floating call and message HUD windows with background WebKit
/// throttling disabled so they stay responsive even after hours idle.
pub fn configure_hud_windows(app: &AppHandle) {
    let configs = app.config().app.windows.clone();
    for label in [CALL_HUD_WINDOW, MESSAGE_HUD_WINDOW] {
        let Some(config) = configs.iter().find(|w| w.label == label) else {
            continue;
        };
        let built = match tauri::WebviewWindowBuilder::from_config(app, config) {
            Ok(builder) => builder
                .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
                .visible_on_all_workspaces(true)
                .build(),
            Err(error) => {
                log::warn!("logName=hudBuilderFailed, label={label}, error={error}");
                continue;
            }
        };
        match built {
            Ok(hud) => configure_hud_panel(&hud),
            Err(error) => log::warn!("logName=hudCreateFailed, label={label}, error={error}"),
        }
    }
    install_space_change_observer();
}

#[cfg(target_os = "macos")]
fn disable_main_fullscreen(window: &WebviewWindow) {
    let Ok(ptr) = window.ns_window() else {
        return;
    };
    let ns_window = ptr as *mut objc2::runtime::AnyObject;
    const FULLSCREEN_PRIMARY: usize = 1 << 7;
    const FULLSCREEN_AUXILIARY: usize = 1 << 8;
    const FULLSCREEN_NONE: usize = 1 << 9;
    const NS_WINDOW_ZOOM_BUTTON: usize = 2;
    // SAFETY: Main-thread AppKit calls on the live `main` NSWindow to disable Full Screen and Zoom.
    unsafe {
        let current: usize = objc2::msg_send![ns_window, collectionBehavior];
        let next = (current & !(FULLSCREEN_PRIMARY | FULLSCREEN_AUXILIARY)) | FULLSCREEN_NONE;
        let _: () = objc2::msg_send![ns_window, setCollectionBehavior: next];
        let zoom_button: *mut objc2::runtime::AnyObject =
            objc2::msg_send![ns_window, standardWindowButton: NS_WINDOW_ZOOM_BUTTON];
        if !zoom_button.is_null() {
            let _: () = objc2::msg_send![zoom_button, setEnabled: objc2::runtime::Bool::NO];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn disable_main_fullscreen(_window: &WebviewWindow) {}

pub fn show_main_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        log::error!("logName=mainWindowMissing");
        return;
    };
    disable_main_fullscreen(&window);
    let steps = [
        ("show", window.show()),
        ("unminimize", window.unminimize()),
        ("focus", window.set_focus()),
    ];
    for (step, result) in steps {
        if let Err(error) = result {
            log::warn!("logName=windowStepFailed, step={step}, error={error}");
        }
    }
}

/// Shows, sizes, and positions the top-right floating call banner across all Spaces,
/// including over macOS Full-Screen app Spaces.
pub fn sync_call_hud(app: &AppHandle, has_call: bool, ringing: bool, has_waiting: bool) {
    let Some(hud) = app.get_webview_window(CALL_HUD_WINDOW) else {
        return;
    };
    if !has_call {
        if hud.is_visible().unwrap_or(false) {
            log::info!("logName=hudHide, reason=noCall");
            hide_call_hud_and_restack(app, &hud);
        }
        return;
    }

    let main_focused = app
        .get_webview_window(MAIN_WINDOW)
        .map(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
        .unwrap_or(false);

    // Always float on incoming ring; during active calls float whenever the main window isn't frontmost.
    if !ringing && main_focused {
        if hud.is_visible().unwrap_or(false) {
            log::info!("logName=hudHide, reason=mainFocused");
            hide_call_hud_and_restack(app, &hud);
        }
        return;
    }

    let was_visible = hud.is_visible().unwrap_or(false);
    let height = if has_waiting { HUD_HEIGHT_WAITING } else { HUD_HEIGHT_COMPACT };
    let on_active_space = show_hud_overlay(&hud, HUD_WIDTH, height, 0.0);
    reposition_visible_message_hud(app, height + HUD_STACK_GAP);
    if !was_visible {
        log::info!(
            "logName=hudShow, ringing={ringing}, waiting={has_waiting}, onActiveSpace={on_active_space}"
        );
    }
}

fn hide_call_hud_and_restack(app: &AppHandle, hud: &WebviewWindow) {
    let _ = hud.hide();
    reposition_visible_message_hud(app, 0.0);
}

fn visible_message_hud_height(msg_hud: &WebviewWindow) -> f64 {
    let scale = msg_hud.scale_factor().unwrap_or(1.0).max(1.0);
    msg_hud
        .outer_size()
        .ok()
        .map(|size| f64::from(size.height) / scale)
        .unwrap_or(MSG_HUD_HEIGHT_COMPACT)
}

fn reposition_visible_message_hud(app: &AppHandle, top_offset: f64) {
    if let Some(msg_hud) = app.get_webview_window(MESSAGE_HUD_WINDOW) {
        if msg_hud.is_visible().unwrap_or(false) {
            let height = visible_message_hud_height(&msg_hud);
            position_hud_frame(&msg_hud, MSG_HUD_WIDTH, height, top_offset);
        }
    }
}

/// Re-orders any currently visible message banner onto the active Space (stacked
/// beneath `call-hud` if visible) after a macOS Space or Full-Screen transition.
pub fn sync_visible_message_hud(app: &AppHandle) {
    let Some(msg_hud) = app.get_webview_window(MESSAGE_HUD_WINDOW) else {
        return;
    };
    if !msg_hud.is_visible().unwrap_or(false) {
        return;
    }
    let height = visible_message_hud_height(&msg_hud);
    let top_offset = call_hud_stack_offset(app);
    let on_active_space = show_hud_overlay(&msg_hud, MSG_HUD_WIDTH, height, top_offset);
    log::info!("logName=messageHudSpaceSync, onActiveSpace={on_active_space}");
}

/// Shows the floating Liquid-Glass message banner at the top-right corner,
/// stacked neatly underneath `call-hud` if a call banner is currently visible.
pub fn show_message_hud(app: &AppHandle, has_otp: bool) {
    let Some(hud) = app.get_webview_window(MESSAGE_HUD_WINDOW) else {
        return;
    };
    let height = if has_otp {
        MSG_HUD_HEIGHT_OTP
    } else {
        MSG_HUD_HEIGHT_COMPACT
    };
    let top_offset = call_hud_stack_offset(app);
    let on_active_space = show_hud_overlay(&hud, MSG_HUD_WIDTH, height, top_offset);
    log::info!(
        "logName=messageHudShow, hasOtp={has_otp}, onActiveSpace={on_active_space}"
    );
}

pub fn hide_message_hud(app: &AppHandle) {
    let Some(hud) = app.get_webview_window(MESSAGE_HUD_WINDOW) else {
        return;
    };
    if hud.is_visible().unwrap_or(false) {
        let _ = hud.hide();
    }
}

fn call_hud_stack_offset(app: &AppHandle) -> f64 {
    let Some(call_hud) = app.get_webview_window(CALL_HUD_WINDOW) else {
        return 0.0;
    };
    if !call_hud.is_visible().unwrap_or(false) {
        return 0.0;
    }
    let scale = call_hud.scale_factor().unwrap_or(1.0).max(1.0);
    call_hud
        .outer_size()
        .ok()
        .map(|size| (f64::from(size.height) / scale) + HUD_STACK_GAP)
        .unwrap_or(HUD_HEIGHT_COMPACT + HUD_STACK_GAP)
}

#[cfg(target_os = "macos")]
fn hud_panel_class() -> Option<&'static objc2::runtime::AnyClass> {
    use objc2::runtime::{AnyClass, Bool, ClassBuilder, Sel};

    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let Some(superclass) = AnyClass::get(c"NSPanel") else {
            return 0;
        };
        if let Some(existing) = AnyClass::get(c"PhoneConnectCallHudPanel") {
            return (existing as *const AnyClass) as usize;
        }
        let Some(mut builder) = ClassBuilder::new(c"PhoneConnectCallHudPanel", superclass) else {
            return 0;
        };
        // Preserve TaoWindow's ivar layout so existing Tao checks never access an unaligned slot.
        builder.add_ivar::<Bool>(c"focusable");

        extern "C" fn can_become_key(_this: &objc2::runtime::AnyObject, _sel: Sel) -> Bool {
            Bool::YES
        }
        extern "C" fn can_become_main(_this: &objc2::runtime::AnyObject, _sel: Sel) -> Bool {
            Bool::NO
        }

        // SAFETY: Method signatures match AppKit's `-(BOOL)canBecomeKeyWindow` and `canBecomeMainWindow`.
        unsafe {
            builder.add_method(
                objc2::sel!(canBecomeKeyWindow),
                can_become_key as extern "C" fn(_, _) -> Bool,
            );
            builder.add_method(
                objc2::sel!(canBecomeMainWindow),
                can_become_main as extern "C" fn(_, _) -> Bool,
            );
        }
        let registered: &AnyClass = builder.register();
        (registered as *const AnyClass) as usize
    });
    if ptr == 0 {
        None
    } else {
        // SAFETY: Returned pointer was registered via `ClassBuilder::register()` with `'static` lifetime.
        Some(unsafe { &*(ptr as *const objc2::runtime::AnyClass) })
    }
}

#[cfg(target_os = "macos")]
// NSWindowCollectionBehavior:
//   MoveToActiveSpace (1 << 1) | IgnoresCycle (1 << 6)
//   | FullScreenAuxiliary (1 << 8) | FullScreenDisallowsTiling (1 << 12)
// Using MoveToActiveSpace + NSWorkspaceActiveSpaceDidChangeNotification avoids the macOS
// quirk where CanJoinAllSpaces panels stay pinned off Full-Screen Spaces after hide/re-show.
const HUD_MOVE_BEHAVIOR: usize = (1 << 1) | (1 << 6) | (1 << 8) | (1 << 12);

#[cfg(target_os = "macos")]
// Above macOS screen-saver, pop-up menu, and full-screen video overlay layers (kCGAssistiveTechHighWindowLevel).
const HUD_WINDOW_LEVEL: isize = 1500;

#[cfg(target_os = "macos")]
fn install_space_change_observer() {
    use objc2::runtime::{AnyClass, AnyObject};

    static OBSERVER: OnceLock<usize> = OnceLock::new();
    OBSERVER.get_or_init(|| {
        let Some(ws_cls) = AnyClass::get(c"NSWorkspace") else {
            return 0;
        };
        let Some(queue_cls) = AnyClass::get(c"NSOperationQueue") else {
            return 0;
        };
        // SAFETY: AppKit `NSWorkspace.sharedWorkspace.notificationCenter` registration on the main thread.
        unsafe {
            let workspace: *mut AnyObject = objc2::msg_send![ws_cls, sharedWorkspace];
            if workspace.is_null() {
                return 0;
            }
            let center: *mut AnyObject = objc2::msg_send![workspace, notificationCenter];
            if center.is_null() {
                return 0;
            }
            let main_queue: *mut AnyObject = objc2::msg_send![queue_cls, mainQueue];
            let name = objc2_foundation::NSString::from_str("NSWorkspaceActiveSpaceDidChangeNotification");
            let block = block2::RcBlock::new(|_notif: std::ptr::NonNull<AnyObject>| {
                crate::main_thread::post(|service| service.sync_huds_on_space_change());
            });
            let nil_obj: *const AnyObject = std::ptr::null();
            let observer: *mut AnyObject = objc2::msg_send![
                center,
                addObserverForName: &*name,
                object: nil_obj,
                queue: main_queue,
                usingBlock: &*block
            ];
            observer as usize
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn install_space_change_observer() {}

#[cfg(target_os = "macos")]
fn configure_hud_panel(hud: &WebviewWindow) {
    let Ok(ptr) = hud.ns_window() else {
        return;
    };
    let ns_window = ptr as *mut objc2::runtime::AnyObject;
    // NSWindowStyleMask: Borderless (0) | NonactivatingPanel (1 << 7)
    let style_mask: usize = 1 << 7;
    // SAFETY: Main-thread AppKit calls on a live borderless Tauri NSWindow; `PhoneConnectCallHudPanel`
    // subclasses NSPanel (same NSWindow base + `focusable` ivar as TaoWindow).
    unsafe {
        if let Some(panel_class) = hud_panel_class() {
            let is_panel: objc2::runtime::Bool =
                objc2::msg_send![ns_window, isKindOfClass: panel_class];
            if !is_panel.as_bool() {
                objc2::ffi::object_setClass(ns_window, panel_class);
                let _: () = objc2::msg_send![ns_window, setStyleMask: style_mask];
                let _: () = objc2::msg_send![ns_window, setOpaque: objc2::runtime::Bool::NO];
                let _: () = objc2::msg_send![ns_window, setHasShadow: objc2::runtime::Bool::NO];
                let _: () =
                    objc2::msg_send![ns_window, setFloatingPanel: objc2::runtime::Bool::YES];
                let _: () =
                    objc2::msg_send![ns_window, setWorksWhenModal: objc2::runtime::Bool::YES];
                let _: () = objc2::msg_send![
                    ns_window,
                    setBecomesKeyOnlyIfNeeded: objc2::runtime::Bool::YES
                ];
            }
        }
        let _: () = objc2::msg_send![ns_window, setHidesOnDeactivate: objc2::runtime::Bool::NO];
        let _: () = objc2::msg_send![ns_window, setCanHide: objc2::runtime::Bool::NO];
        let _: () = objc2::msg_send![ns_window, setCollectionBehavior: HUD_MOVE_BEHAVIOR];
        let _: () = objc2::msg_send![ns_window, setLevel: HUD_WINDOW_LEVEL];
    }
}

#[cfg(not(target_os = "macos"))]
fn configure_hud_panel(_hud: &WebviewWindow) {}

#[cfg(target_os = "macos")]
fn active_screen_visible_frame() -> Option<objc2_foundation::NSRect> {
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSPoint, NSRect};

    let screen_cls = AnyClass::get(c"NSScreen")?;
    // SAFETY: Main-thread AppKit calls to `NSEvent.mouseLocation` and `NSScreen`.
    unsafe {
        let screens: *mut AnyObject = objc2::msg_send![screen_cls, screens];
        let count: usize = if screens.is_null() {
            0
        } else {
            objc2::msg_send![screens, count]
        };

        let mut chosen: *mut AnyObject = std::ptr::null_mut();
        if count > 0 {
            if let Some(event_cls) = AnyClass::get(c"NSEvent") {
                let mouse: NSPoint = objc2::msg_send![event_cls, mouseLocation];
                for i in 0..count {
                    let screen: *mut AnyObject = objc2::msg_send![screens, objectAtIndex: i];
                    if screen.is_null() {
                        continue;
                    }
                    let frame: NSRect = objc2::msg_send![screen, frame];
                    let in_x = mouse.x >= frame.origin.x && mouse.x < frame.origin.x + frame.size.width;
                    let in_y = mouse.y >= frame.origin.y && mouse.y < frame.origin.y + frame.size.height;
                    if in_x && in_y {
                        chosen = screen;
                        break;
                    }
                }
            }
        }
        if chosen.is_null() {
            chosen = objc2::msg_send![screen_cls, mainScreen];
        }
        if chosen.is_null() && count > 0 {
            chosen = objc2::msg_send![screens, objectAtIndex: 0usize];
        }
        if chosen.is_null() {
            return None;
        }
        let visible: NSRect = objc2::msg_send![chosen, visibleFrame];
        Some(visible)
    }
}

#[cfg(target_os = "macos")]
fn position_hud_frame(hud: &WebviewWindow, width: f64, height: f64, top_offset: f64) {
    let Ok(ptr) = hud.ns_window() else {
        return;
    };
    let Some(visible) = active_screen_visible_frame() else {
        return;
    };
    let frame = objc2_foundation::NSRect::new(
        objc2_foundation::NSPoint::new(
            visible.origin.x + visible.size.width - width - HUD_MARGIN,
            visible.origin.y + visible.size.height - HUD_MARGIN - top_offset - height,
        ),
        objc2_foundation::NSSize::new(width, height),
    );
    let ns_window = ptr as *mut objc2::runtime::AnyObject;
    // SAFETY: Main-thread synchronous AppKit `setFrame:display:` on a live `NSWindow`.
    unsafe {
        let _: () = objc2::msg_send![ns_window, setFrame: frame, display: objc2::runtime::Bool::YES];
    }
}

#[cfg(target_os = "macos")]
fn unhide_content_views(ns_window: *mut objc2::runtime::AnyObject) {
    // SAFETY: Main-thread AppKit view hierarchy traversal on `NSWindow.contentView`.
    unsafe {
        let content: *mut objc2::runtime::AnyObject = objc2::msg_send![ns_window, contentView];
        if content.is_null() {
            return;
        }
        let _: () = objc2::msg_send![content, setHidden: objc2::runtime::Bool::NO];
        let subviews: *mut objc2::runtime::AnyObject = objc2::msg_send![content, subviews];
        if !subviews.is_null() {
            let count: usize = objc2::msg_send![subviews, count];
            for i in 0..count {
                let subview: *mut objc2::runtime::AnyObject =
                    objc2::msg_send![subviews, objectAtIndex: i];
                if !subview.is_null() {
                    let _: () = objc2::msg_send![subview, setHidden: objc2::runtime::Bool::NO];
                    let _: () = objc2::msg_send![subview, setNeedsDisplay: objc2::runtime::Bool::YES];
                }
            }
        }
        let _: () = objc2::msg_send![content, setNeedsDisplay: objc2::runtime::Bool::YES];
    }
}

#[cfg(target_os = "macos")]
fn move_hud_to_active_space(ns_window: *mut objc2::runtime::AnyObject, order_out_first: bool) -> bool {
    let nil_sender: *const objc2::runtime::AnyObject = std::ptr::null();
    // SAFETY: Main-thread AppKit ordering calls on a live `PhoneConnectCallHudPanel`.
    unsafe {
        if order_out_first {
            let _: () = objc2::msg_send![ns_window, orderOut: nil_sender];
        }
        let _: () = objc2::msg_send![ns_window, setCollectionBehavior: HUD_MOVE_BEHAVIOR];
        let _: () = objc2::msg_send![ns_window, orderFrontRegardless];
        let _: () = objc2::msg_send![ns_window, displayIfNeeded];
        let active: objc2::runtime::Bool = objc2::msg_send![ns_window, isOnActiveSpace];
        active.as_bool()
    }
}

#[cfg(target_os = "macos")]
fn verify_hud_on_active_space(app: &AppHandle, label: &str) {
    let Some(hud) = app.get_webview_window(label) else {
        return;
    };
    if !hud.is_visible().unwrap_or(false) {
        return;
    }
    let Ok(ptr) = hud.ns_window() else {
        return;
    };
    let ns_window = ptr as *mut objc2::runtime::AnyObject;
    // SAFETY: Main-thread AppKit check on live HUD panel.
    let on_active: bool = unsafe {
        let active: objc2::runtime::Bool = objc2::msg_send![ns_window, isOnActiveSpace];
        active.as_bool()
    };
    if !on_active {
        let retried = move_hud_to_active_space(ns_window, true);
        log::info!("logName=hudSpaceRetry, label={label}, onActiveSpace={retried}");
    }
}

#[cfg(target_os = "macos")]
fn show_hud_overlay(hud: &WebviewWindow, width: f64, height: f64, top_offset: f64) -> bool {
    configure_hud_panel(hud);
    if let Ok(ptr) = hud.ns_window() {
        let ns_window = ptr as *mut objc2::runtime::AnyObject;
        // SAFETY: Main-thread AppKit visibility/Space inspection before positioning.
        let (was_visible, was_active) = unsafe {
            let vis: objc2::runtime::Bool = objc2::msg_send![ns_window, isVisible];
            let act: objc2::runtime::Bool = objc2::msg_send![ns_window, isOnActiveSpace];
            (vis.as_bool(), act.as_bool())
        };
        position_hud_frame(hud, width, height, top_offset);
        unhide_content_views(ns_window);

        let mut final_active = move_hud_to_active_space(ns_window, was_visible && !was_active);
        if !final_active {
            final_active = move_hud_to_active_space(ns_window, true);
        }
        if !final_active {
            let app_handle = hud.app_handle().clone();
            let label = hud.label().to_owned();
            if let Ok(when) = dispatch2::DispatchTime::try_from(std::time::Duration::from_millis(180)) {
                let _ = dispatch2::DispatchQueue::main().after(when, move || {
                    verify_hud_on_active_space(&app_handle, &label);
                });
            }
        }
        return final_active;
    }
    let _ = hud.set_visible_on_all_workspaces(true);
    let _ = hud.set_always_on_top(true);
    if !hud.is_visible().unwrap_or(false) {
        let _ = hud.show();
    }
    true
}

#[cfg(not(target_os = "macos"))]
fn position_hud_frame(hud: &WebviewWindow, width: f64, height: f64, top_offset: f64) {
    let _ = hud.set_size(LogicalSize::new(width, height));
    position_hud_top_right(hud, width, top_offset);
}

#[cfg(not(target_os = "macos"))]
fn show_hud_overlay(hud: &WebviewWindow, width: f64, height: f64, top_offset: f64) -> bool {
    position_hud_frame(hud, width, height, top_offset);
    let _ = hud.set_visible_on_all_workspaces(true);
    let _ = hud.set_always_on_top(true);
    if !hud.is_visible().unwrap_or(false) {
        let _ = hud.show();
    }
    true
}

#[cfg(not(target_os = "macos"))]
fn position_hud_top_right(hud: &WebviewWindow, width: f64, top_offset: f64) {
    let monitor = hud
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| hud.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return;
    };
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    let phys_w = (width * scale).round() as i32;
    let margin = (HUD_MARGIN * scale).round() as i32;
    let offset = (top_offset * scale).round() as i32;
    let x = area.position.x + area.size.width as i32 - phys_w - margin;
    let y = area.position.y + margin + offset;
    let _ = hud.set_position(PhysicalPosition::new(x, y));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_main_window_size_within_bounds() {
        assert_eq!(clamp_main_size(400, 300), (660, 500));
        assert_eq!(clamp_main_size(1400, 900), (920, 680));
        assert_eq!(clamp_main_size(800, 580), (800, 580));
    }
}
