//! EarPods, AirPods, and USB/Bluetooth headset button handling on macOS.
//!
//! Uses `MediaPlayer.framework` (`MPRemoteCommandCenter` + `MPNowPlayingInfoCenter`)
//! for EarPods center button, AirPods stem presses, Bluetooth AVRCP headsets, and
//! Mac media keys while a call is ringing or active, plus `IOKit` HID Telephony
//! (`0x0B`) for USB/UC headset Hook Switch, Drop, and Mute buttons.

use crate::calls::CallPhase;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadsetAction {
    /// EarPods center button, AirPods stem press, Play/Pause/Pause, or HID Hook Switch.
    Primary,
    /// Explicit Play / Answer command.
    Answer,
    /// Explicit Stop command, HID Drop, or double-press (Next Track).
    Cut,
    /// HID Telephony Phone Mute button.
    ToggleMute,
    /// System / AirPods input mute state change (`AVAudioApplication`).
    SetMute(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedCommand {
    Answer,
    Decline,
    HangUp,
    ToggleMute,
    SetMute(bool),
}

/// Maps a headset button press to a call action based on the current call phase.
///
/// Single primary presses (`togglePlayPauseCommand` / `pauseCommand`) only answer
/// ringing calls and are ignored once a call is dialing, alerting, or active so
/// a single tap on AirPods never cuts an active call (double-press / `Cut` hangs up).
pub fn resolve_headset_command(action: HeadsetAction, phase: Option<CallPhase>) -> Option<ResolvedCommand> {
    let phase = phase?;
    match (action, phase) {
        (HeadsetAction::Primary | HeadsetAction::Answer, CallPhase::Ringing) => {
            Some(ResolvedCommand::Answer)
        }
        (HeadsetAction::Cut, CallPhase::Ringing) => Some(ResolvedCommand::Decline),
        (
            HeadsetAction::Cut,
            CallPhase::Dialing | CallPhase::Alerting | CallPhase::Active,
        ) => Some(ResolvedCommand::HangUp),
        (
            HeadsetAction::Primary | HeadsetAction::Answer,
            CallPhase::Dialing | CallPhase::Alerting | CallPhase::Active,
        ) => None,
        (HeadsetAction::ToggleMute, _) => Some(ResolvedCommand::ToggleMute),
        (HeadsetAction::SetMute(muted), _) => Some(ResolvedCommand::SetMute(muted)),
    }
}

#[cfg(target_os = "macos")]
pub use macos::HeadsetRemote;

#[cfg(not(target_os = "macos"))]
pub struct HeadsetRemote;

#[cfg(not(target_os = "macos"))]
impl HeadsetRemote {
    pub fn new() -> Self {
        Self
    }

    pub fn sync(&mut self, _call: Option<&Call>) {}

    pub fn sync_input_muted(&self, _muted: bool) {}
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::ptr;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::msg_send;
    use objc2_foundation::{NSDictionary, NSNumber, NSString};

    use super::HeadsetAction;
    use crate::calls::{Call, CallPhase};
    use crate::main_thread;
    use crate::service::caller_label;

    const MP_PLAYBACK_STATE_PLAYING: usize = 1;
    const MP_PLAYBACK_STATE_UNKNOWN: usize = 0;
    const MP_HANDLER_STATUS_SUCCESS: isize = 0;

    const HID_PAGE_TELEPHONY: u32 = 0x0B;
    const HID_USAGE_TFON_HOOK_SWITCH: u32 = 0x20;
    const HID_USAGE_TFON_DROP: u32 = 0x26;
    const HID_USAGE_TFON_PHONE_MUTE: u32 = 0x2F;
    const HID_USAGE_TFON_ANSWER_ON_OR_OFF: u32 = 0x74;
    const K_IO_HID_OPTIONS_NONE: u32 = 0;

    #[link(name = "MediaPlayer", kind = "framework")]
    extern "C" {
        static MPMediaItemPropertyTitle: Option<&'static NSString>;
        static MPMediaItemPropertyArtist: Option<&'static NSString>;
    }

    #[link(name = "AVFAudio", kind = "framework")]
    extern "C" {}

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOHIDManagerCreate(allocator: *const c_void, options: u32) -> *mut c_void;
        fn IOHIDManagerSetDeviceMatching(manager: *mut c_void, matching: *const c_void);
        fn IOHIDManagerRegisterInputValueCallback(
            manager: *mut c_void,
            callback: Option<unsafe extern "C" fn(*mut c_void, i32, *mut c_void, *mut c_void)>,
            context: *mut c_void,
        );
        fn IOHIDManagerScheduleWithRunLoop(
            manager: *mut c_void,
            run_loop: *const c_void,
            run_loop_mode: *const c_void,
        );
        fn IOHIDManagerUnscheduleFromRunLoop(
            manager: *mut c_void,
            run_loop: *const c_void,
            run_loop_mode: *const c_void,
        );
        fn IOHIDManagerOpen(manager: *mut c_void, options: u32) -> i32;
        fn IOHIDManagerClose(manager: *mut c_void, options: u32) -> i32;
        fn IOHIDValueGetElement(value: *mut c_void) -> *mut c_void;
        fn IOHIDValueGetIntegerValue(value: *mut c_void) -> isize;
        fn IOHIDElementGetUsagePage(element: *mut c_void) -> u32;
        fn IOHIDElementGetUsage(element: *mut c_void) -> u32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopGetMain() -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }

    type RemoteCommandBlock = RcBlock<dyn Fn(*mut AnyObject) -> isize>;
    type InputMuteBlock = RcBlock<dyn Fn(Bool) -> Bool>;

    struct CommandBinding {
        command: Retained<AnyObject>,
        target: Retained<AnyObject>,
        _block: RemoteCommandBlock,
        ringing_only: bool,
    }

    pub struct HeadsetRemote {
        bindings: Vec<CommandBinding>,
        hid_manager: *mut c_void,
        mute_block: Option<InputMuteBlock>,
        last_state: Option<(String, CallPhase)>,
    }

    impl HeadsetRemote {
        pub fn new() -> Self {
            let hid_manager = open_telephony_hid();
            let mut remote = Self {
                bindings: Vec::new(),
                hid_manager,
                mute_block: None,
                last_state: None,
            };
            remote.apply_idle_state();
            remote
        }

        pub fn sync(&mut self, call: Option<&Call>) {
            let next_state = call.map(|current| {
                (
                    caller_label(current.name.as_deref(), current.number.as_deref()),
                    current.phase,
                )
            });
            if next_state == self.last_state {
                return;
            }
            self.last_state = next_state.clone();
            match next_state {
                Some((caller, phase)) => {
                    let subtitle = match phase {
                        CallPhase::Ringing => "Incoming Call · PhoneConnect",
                        CallPhase::Dialing | CallPhase::Alerting => "Calling… · PhoneConnect",
                        CallPhase::Active => "Active Call · PhoneConnect",
                    };
                    if self.bindings.is_empty() {
                        self.bindings = register_remote_commands();
                    }
                    set_now_playing(Some((&caller, subtitle)));
                    set_commands_enabled(&self.bindings, true, phase == CallPhase::Ringing);
                    if self.mute_block.is_none() {
                        self.mute_block = register_input_mute_handler();
                    }
                }
                None => self.apply_idle_state(),
            }
        }

        pub fn sync_input_muted(&self, muted: bool) {
            if self.last_state.is_some() {
                set_audio_application_input_muted(muted);
            }
        }

        fn apply_idle_state(&mut self) {
            clear_remote_commands(&mut self.bindings);
            set_now_playing(None);
            if self.mute_block.take().is_some() {
                clear_input_mute_handler();
            }
        }
    }

    impl Drop for HeadsetRemote {
        fn drop(&mut self) {
            self.apply_idle_state();
            // SAFETY: Main-thread cleanup of the HID manager on drop.
            unsafe {
                if !self.hid_manager.is_null() {
                    IOHIDManagerUnscheduleFromRunLoop(
                        self.hid_manager,
                        CFRunLoopGetMain(),
                        kCFRunLoopDefaultMode,
                    );
                    IOHIDManagerClose(self.hid_manager, K_IO_HID_OPTIONS_NONE);
                    CFRelease(self.hid_manager);
                    self.hid_manager = ptr::null_mut();
                }
            }
        }
    }

    fn register_remote_commands() -> Vec<CommandBinding> {
        let Some(center_cls) = AnyClass::get(c"MPRemoteCommandCenter") else {
            log::warn!("logName=mediaPlayerUnavailable");
            return Vec::new();
        };
        // SAFETY: `MPRemoteCommandCenter.sharedCommandCenter` returns a singleton instance on macOS.
        let center: *mut AnyObject = unsafe { msg_send![center_cls, sharedCommandCenter] };
        if center.is_null() {
            return Vec::new();
        }
        let specs: [(*mut AnyObject, HeadsetAction, bool); 5] = unsafe {
            [
                (msg_send![center, togglePlayPauseCommand], HeadsetAction::Primary, false),
                (msg_send![center, playCommand], HeadsetAction::Answer, false),
                (msg_send![center, pauseCommand], HeadsetAction::Primary, false),
                (msg_send![center, stopCommand], HeadsetAction::Cut, false),
                (msg_send![center, nextTrackCommand], HeadsetAction::Cut, false),
            ]
        };
        let mut bindings = Vec::with_capacity(specs.len());
        for (cmd_ptr, action, ringing_only) in specs {
            // SAFETY: Each selector returns an `MPRemoteCommand *` property on `MPRemoteCommandCenter`.
            unsafe {
                let Some(command) = Retained::retain(cmd_ptr) else {
                    continue;
                };
                let block = RcBlock::new(move |_event: *mut AnyObject| -> isize {
                    main_thread::post(move |service| service.on_headset_action(action));
                    MP_HANDLER_STATUS_SUCCESS
                });
                let target_ptr: *mut AnyObject = msg_send![&*command, addTargetWithHandler: &*block];
                if let Some(target) = Retained::retain(target_ptr) {
                    bindings.push(CommandBinding {
                        command,
                        target,
                        _block: block,
                        ringing_only,
                    });
                }
            }
        }
        bindings
    }

    fn clear_remote_commands(bindings: &mut Vec<CommandBinding>) {
        if bindings.is_empty() {
            return;
        }
        set_commands_enabled(bindings, false, false);
        // SAFETY: Main-thread cleanup of targets registered on `MPRemoteCommandCenter`.
        unsafe {
            for binding in bindings.drain(..) {
                let _: () = msg_send![&*binding.command, removeTarget: &*binding.target];
            }
        }
    }

    fn set_commands_enabled(bindings: &[CommandBinding], active: bool, ringing: bool) {
        // SAFETY: Main-thread calls to `MPRemoteCommand.setEnabled:` on retained commands.
        unsafe {
            for binding in bindings {
                let enabled = active && (!binding.ringing_only || ringing);
                let _: () = msg_send![&*binding.command, setEnabled: Bool::new(enabled)];
            }
        }
    }

    fn set_now_playing(info: Option<(&str, &str)>) {
        let Some(center_cls) = AnyClass::get(c"MPNowPlayingInfoCenter") else {
            return;
        };
        // SAFETY: `MPNowPlayingInfoCenter.defaultCenter` returns the shared macOS singleton.
        unsafe {
            let center: *mut AnyObject = msg_send![center_cls, defaultCenter];
            if center.is_null() {
                return;
            }
            match info {
                Some((title, artist)) => {
                    if let (Some(title_key), Some(artist_key)) =
                        (MPMediaItemPropertyTitle, MPMediaItemPropertyArtist)
                    {
                        let title_ns = NSString::from_str(title);
                        let artist_ns = NSString::from_str(artist);
                        let dict = NSDictionary::<NSString, NSString>::from_slices(
                            &[title_key, artist_key],
                            &[&*title_ns, &*artist_ns],
                        );
                        let _: () = msg_send![center, setNowPlayingInfo: &*dict];
                    }
                    let _: () = msg_send![center, setPlaybackState: MP_PLAYBACK_STATE_PLAYING];
                }
                None => {
                    let nil: *const AnyObject = ptr::null();
                    let _: () = msg_send![center, setNowPlayingInfo: nil];
                    let _: () = msg_send![center, setPlaybackState: MP_PLAYBACK_STATE_UNKNOWN];
                }
            }
        }
    }

    fn audio_application_shared() -> Option<*mut AnyObject> {
        let cls = AnyClass::get(c"AVAudioApplication")?;
        // SAFETY: `AVAudioApplication.sharedInstance` is a class singleton available on macOS 14+.
        let app: *mut AnyObject = unsafe { msg_send![cls, sharedInstance] };
        (!app.is_null()).then_some(app)
    }

    fn register_input_mute_handler() -> Option<InputMuteBlock> {
        let app = audio_application_shared()?;
        let block = RcBlock::new(move |muted: Bool| -> Bool {
            let should_mute = muted.as_bool();
            main_thread::post(move |service| {
                service.on_headset_action(HeadsetAction::SetMute(should_mute));
            });
            Bool::YES
        });
        let mut error: *mut AnyObject = ptr::null_mut();
        // SAFETY: Passing a retained `InputMuteBlock` and `NSError **` on macOS 14+.
        let ok: Bool = unsafe {
            msg_send![app, setInputMuteStateChangeHandler: &*block, error: &mut error]
        };
        if !ok.as_bool() {
            log::warn!("logName=inputMuteHandlerFailed");
            return None;
        }
        Some(block)
    }

    fn clear_input_mute_handler() {
        let Some(app) = audio_application_shared() else {
            return;
        };
        let nil: *const AnyObject = ptr::null();
        let mut error: *mut AnyObject = ptr::null_mut();
        // SAFETY: Passing nil clears the handler and resets `inputMuted` to false at call end.
        unsafe {
            let _: Bool = msg_send![app, setInputMuteStateChangeHandler: nil, error: &mut error];
            let _: Bool = msg_send![app, setInputMuted: Bool::NO, error: &mut error];
        }
    }

    fn set_audio_application_input_muted(muted: bool) {
        let Some(app) = audio_application_shared() else {
            return;
        };
        // SAFETY: Query and sync `AVAudioApplication.inputMuted` only when it differs.
        unsafe {
            let current: Bool = msg_send![app, isInputMuted];
            if current.as_bool() != muted {
                let mut error: *mut AnyObject = ptr::null_mut();
                let _: Bool = msg_send![app, setInputMuted: Bool::new(muted), error: &mut error];
            }
        }
    }

    fn open_telephony_hid() -> *mut c_void {
        // SAFETY: Opens `IOHIDManager` scoped strictly to HID Usage Page 0x0B (Telephony).
        unsafe {
            let manager = IOHIDManagerCreate(ptr::null(), K_IO_HID_OPTIONS_NONE);
            if manager.is_null() {
                return ptr::null_mut();
            }
            let key = NSString::from_str("DeviceUsagePage");
            let page = NSNumber::new_u32(HID_PAGE_TELEPHONY);
            let matching = NSDictionary::<NSString, NSNumber>::from_slices(&[&*key], &[&*page]);
            let matching_ptr: *const NSDictionary<NSString, NSNumber> = &*matching;
            IOHIDManagerSetDeviceMatching(manager, matching_ptr.cast());
            IOHIDManagerRegisterInputValueCallback(manager, Some(on_hid_value), ptr::null_mut());
            IOHIDManagerScheduleWithRunLoop(manager, CFRunLoopGetMain(), kCFRunLoopDefaultMode);
            let status = IOHIDManagerOpen(manager, K_IO_HID_OPTIONS_NONE);
            if status != 0 {
                log::debug!("logName=hidTelephonyOpenSkipped, status={status}");
                IOHIDManagerUnscheduleFromRunLoop(manager, CFRunLoopGetMain(), kCFRunLoopDefaultMode);
                CFRelease(manager);
                return ptr::null_mut();
            }
            manager
        }
    }

    unsafe extern "C" fn on_hid_value(
        _context: *mut c_void,
        _result: i32,
        _sender: *mut c_void,
        value: *mut c_void,
    ) {
        if value.is_null() {
            return;
        }
        let element = unsafe { IOHIDValueGetElement(value) };
        if element.is_null() {
            return;
        }
        let page = unsafe { IOHIDElementGetUsagePage(element) };
        if page != HID_PAGE_TELEPHONY {
            return;
        }
        let usage = unsafe { IOHIDElementGetUsage(element) };
        let pressed = unsafe { IOHIDValueGetIntegerValue(value) } != 0;
        if !pressed {
            return;
        }
        let action = match usage {
            HID_USAGE_TFON_HOOK_SWITCH | HID_USAGE_TFON_ANSWER_ON_OR_OFF => HeadsetAction::Primary,
            HID_USAGE_TFON_DROP => HeadsetAction::Cut,
            HID_USAGE_TFON_PHONE_MUTE => HeadsetAction::ToggleMute,
            _ => return,
        };
        main_thread::post(move |service| service.on_headset_action(action));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_earpods_and_headset_buttons_by_call_phase() {
        assert_eq!(
            resolve_headset_command(HeadsetAction::Primary, Some(CallPhase::Ringing)),
            Some(ResolvedCommand::Answer)
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::Answer, Some(CallPhase::Ringing)),
            Some(ResolvedCommand::Answer)
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::Cut, Some(CallPhase::Ringing)),
            Some(ResolvedCommand::Decline)
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::Primary, Some(CallPhase::Dialing)),
            None
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::Primary, Some(CallPhase::Alerting)),
            None
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::Primary, Some(CallPhase::Active)),
            None
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::Answer, Some(CallPhase::Active)),
            None
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::Cut, Some(CallPhase::Dialing)),
            Some(ResolvedCommand::HangUp)
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::Cut, Some(CallPhase::Active)),
            Some(ResolvedCommand::HangUp)
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::ToggleMute, Some(CallPhase::Active)),
            Some(ResolvedCommand::ToggleMute)
        );
        assert_eq!(
            resolve_headset_command(HeadsetAction::SetMute(true), Some(CallPhase::Active)),
            Some(ResolvedCommand::SetMute(true))
        );
        assert_eq!(resolve_headset_command(HeadsetAction::Primary, None), None);
    }
}
