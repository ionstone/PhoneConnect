//! Plays the macOS incoming-call ringtone while an incoming call is ringing.

use crate::calls::{Call, CallPhase};

/// Returns the call timestamp to ring for, or `None` when idle, not ringing,
/// or already silenced (for example right after Answer or Decline was clicked).
pub fn active_ring_call_id(call: Option<&Call>, silenced_call: Option<u64>) -> Option<u64> {
    let call = call?;
    if call.phase != CallPhase::Ringing || silenced_call == Some(call.started_at_ms) {
        return None;
    }
    Some(call.started_at_ms)
}

#[cfg(target_os = "macos")]
pub use macos::RingtonePlayer;

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
pub struct RingtonePlayer;

#[cfg(not(target_os = "macos"))]
impl RingtonePlayer {
    pub fn new() -> Self {
        Self
    }

    pub fn sync(&mut self, _ring_call_id: Option<u64>, _has_waiting: bool) {}

    pub fn stop(&mut self) {}
}

#[cfg(target_os = "macos")]
mod macos {
    use std::path::Path;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::msg_send;
    use objc2_foundation::NSString;

    const RINGTONE_PATHS: &[&str] = &[
        "/System/Library/PrivateFrameworks/ToneLibrary.framework/Versions/A/Resources/Ringtones/Reflection.m4r",
        "/System/Library/PrivateFrameworks/ToneLibrary.framework/Versions/A/Resources/Ringtones/Opening.m4r",
        "/System/Library/Sounds/Glass.aiff",
    ];
    const FALLBACK_SOUND_NAMES: &[&str] = &["Glass", "Submarine", "Ping"];

    pub struct RingtonePlayer {
        ringing_call_id: Option<u64>,
        active_sound: Option<Retained<AnyObject>>,
        had_waiting: bool,
    }

    impl Default for RingtonePlayer {
        fn default() -> Self {
            Self::new()
        }
    }

    impl RingtonePlayer {
        pub fn new() -> Self {
            Self {
                ringing_call_id: None,
                active_sound: None,
                had_waiting: false,
            }
        }

        pub fn sync(&mut self, ring_call_id: Option<u64>, has_waiting: bool) {
            if ring_call_id != self.ringing_call_id {
                self.stop();
                if let Some(id) = ring_call_id {
                    self.ringing_call_id = Some(id);
                    self.active_sound = start_looping_ringtone();
                }
            }
            if has_waiting && !self.had_waiting && ring_call_id.is_none() {
                play_named_once("Tink");
            }
            self.had_waiting = has_waiting;
        }

        pub fn stop(&mut self) {
            self.ringing_call_id = None;
            if let Some(sound) = self.active_sound.take() {
                // SAFETY: `sound` is a live retained `NSSound *` on the main thread.
                unsafe {
                    let _: Bool = msg_send![&*sound, stop];
                }
            }
        }
    }

    impl Drop for RingtonePlayer {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn start_looping_ringtone() -> Option<Retained<AnyObject>> {
        let sound = load_ringtone_sound()?;
        // SAFETY: `sound` is an owned `NSSound *` initialized from file or copied from system sound.
        unsafe {
            let _: () = msg_send![&*sound, setLoops: Bool::YES];
            let started: Bool = msg_send![&*sound, play];
            if started.as_bool() {
                Some(sound)
            } else {
                log::warn!("logName=ringtonePlayFailed");
                None
            }
        }
    }

    fn load_ringtone_sound() -> Option<Retained<AnyObject>> {
        let sound_cls = AnyClass::get(c"NSSound")?;
        for path in RINGTONE_PATHS {
            if !Path::new(path).exists() {
                continue;
            }
            let path_ns = NSString::from_str(path);
            // SAFETY: Standard AppKit `-[NSSound initWithContentsOfFile:byReference:]`.
            unsafe {
                let alloc: *mut AnyObject = msg_send![sound_cls, alloc];
                let ptr: *mut AnyObject = msg_send![
                    alloc,
                    initWithContentsOfFile: &*path_ns,
                    byReference: Bool::YES
                ];
                if let Some(sound) = Retained::from_raw(ptr) {
                    return Some(sound);
                }
            }
        }
        for name in FALLBACK_SOUND_NAMES {
            let name_ns = NSString::from_str(name);
            // SAFETY: `[NSSound soundNamed:]` returns an autoreleased instance; `copy` creates an isolated one.
            unsafe {
                let ptr: *mut AnyObject = msg_send![sound_cls, soundNamed: &*name_ns];
                if !ptr.is_null() {
                    let copy_ptr: *mut AnyObject = msg_send![ptr, copy];
                    if let Some(sound) = Retained::from_raw(copy_ptr) {
                        return Some(sound);
                    }
                }
            }
        }
        None
    }

    fn play_named_once(name: &str) {
        let Some(sound_cls) = AnyClass::get(c"NSSound") else {
            return;
        };
        let name_ns = NSString::from_str(name);
        // SAFETY: `NSSound +soundNamed:` returns an autoreleased system sound or nil.
        unsafe {
            let sound: *mut AnyObject = msg_send![sound_cls, soundNamed: &*name_ns];
            if !sound.is_null() {
                let _: Bool = msg_send![sound, play];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use hfp::CallDirection;

    use super::*;

    fn sample_call(phase: CallPhase, started_at_ms: u64) -> Call {
        Call::new(CallDirection::Incoming, phase, Some("+15550100".into()), started_at_ms)
    }

    #[test]
    fn rings_only_for_unsilenced_ringing_calls() {
        assert_eq!(active_ring_call_id(None, None), None);
        let dialing = sample_call(CallPhase::Dialing, 100);
        assert_eq!(active_ring_call_id(Some(&dialing), None), None);
        let active = sample_call(CallPhase::Active, 100);
        assert_eq!(active_ring_call_id(Some(&active), None), None);

        let ringing = sample_call(CallPhase::Ringing, 200);
        assert_eq!(active_ring_call_id(Some(&ringing), None), Some(200));
        assert_eq!(active_ring_call_id(Some(&ringing), Some(200)), None);
        assert_eq!(active_ring_call_id(Some(&ringing), Some(150)), Some(200));
    }
}
