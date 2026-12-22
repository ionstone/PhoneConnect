use std::fmt;
use std::sync::{Once, OnceLock};

use objc2::ffi::{
    class_getInstanceMethod, method_setImplementation, objc_setAssociatedObject,
    OBJC_ASSOCIATION_RETAIN_NONATOMIC,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{sel, AllocAnyThread, MainThreadMarker};
use objc2_foundation::NSString;
use objc2_io_bluetooth::{
    IOBluetoothHandsFreeDevice, IOBluetoothHandsFreeIndicatorBattChg,
    IOBluetoothHandsFreeIndicatorCall, IOBluetoothHandsFreeIndicatorCallHeld,
    IOBluetoothHandsFreeIndicatorCallSetup, IOBluetoothHandsFreeIndicatorRoam,
    IOBluetoothHandsFreeIndicatorService, IOBluetoothHandsFreeIndicatorSignal,
};
use serde::Serialize;

use crate::at::is_valid_at_command;
use crate::delegate::HandsFreeDelegate;
use crate::device::lookup;
use crate::event::{CallSetup, HfpEvent};
use crate::number::{is_dtmf_digit, normalize_dial_string, InvalidNumber};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HfpError {
    InvalidAddress(String),
    PhoneNotPaired(String),
    InitFailed,
    NotConnected,
    InvalidNumber(InvalidNumber),
    InvalidDtmf(char),
    InvalidAtCommand,
    ServiceQueryFailed(i32),
}

impl fmt::Display for HfpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAddress(a) => write!(f, "'{a}' is not a Bluetooth address"),
            Self::PhoneNotPaired(a) => write!(f, "no paired Bluetooth device has address {a}"),
            Self::InitFailed => f.write_str("macOS refused to create the hands-free link"),
            Self::NotConnected => f.write_str("the phone is not connected"),
            Self::InvalidNumber(e) => write!(f, "invalid number: {e}"),
            Self::InvalidDtmf(c) => write!(f, "'{c}' is not a keypad key"),
            Self::InvalidAtCommand => f.write_str("not a single printable AT command"),
            Self::ServiceQueryFailed(s) => {
                write!(f, "service query failed ({})", crate::io_return_hex(*s))
            }
        }
    }
}

impl std::error::Error for HfpError {}

/// The phone's status indicators as last reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Indicators {
    pub service: bool,
    pub call_active: bool,
    pub call_setup: CallSetup,
    pub call_held: i32,
    /// 0–5.
    pub signal: i32,
    pub roaming: bool,
    /// 0–5.
    pub battery: i32,
}

/// A hands-free link to one paired phone, with the Mac as the car kit.
pub struct HandsFree {
    hands_free: Retained<IOBluetoothHandsFreeDevice>,
    // IOBluetooth holds its delegate unretained, so the link owns it.
    _delegate: Retained<HandsFreeDelegate>,
    address: String,
}

impl HandsFree {
    /// Prepares a link to the paired phone at `address`. Events are delivered
    /// to `on_event` on the main thread. Nothing connects until [`Self::connect`].
    pub fn new(
        mtm: MainThreadMarker,
        address: &str,
        on_event: impl Fn(HfpEvent) + 'static,
    ) -> Result<Self, HfpError> {
        install_iobluetooth_workarounds();
        let device = lookup(address)?;
        let delegate = HandsFreeDelegate::new(mtm, Box::new(on_event));
        let delegate_object: &AnyObject = &delegate;
        let hands_free = unsafe {
            IOBluetoothHandsFreeDevice::initWithDevice_delegate(
                IOBluetoothHandsFreeDevice::alloc(),
                Some(&device),
                Some(delegate_object),
            )
        }
        .ok_or(HfpError::InitFailed)?;
        Ok(Self {
            hands_free,
            _delegate: delegate,
            address: address.to_owned(),
        })
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    /// Opens the service level connection; the result arrives as
    /// [`HfpEvent::Connected`].
    pub fn connect(&self) {
        unsafe { self.hands_free.connect() }
    }

    pub fn disconnect(&self) {
        unsafe { self.hands_free.disconnect() }
    }

    pub fn is_connected(&self) -> bool {
        unsafe { self.hands_free.isConnected() }
    }

    /// Asks for the voice (SCO) link; the result arrives as
    /// [`HfpEvent::AudioOpened`].
    pub fn connect_audio(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.connectSCO() };
        Ok(())
    }

    pub fn disconnect_audio(&self) {
        unsafe { self.hands_free.disconnectSCO() }
    }

    pub fn is_audio_connected(&self) -> bool {
        unsafe { self.hands_free.isSCOConnected() }
    }

    /// Dials through the phone and returns the number that was sent.
    pub fn dial(&self, number: &str) -> Result<String, HfpError> {
        self.require_connected()?;
        let number = normalize_dial_string(number).map_err(HfpError::InvalidNumber)?;
        unsafe { self.hands_free.dialNumber(Some(&NSString::from_str(&number))) };
        Ok(number)
    }

    pub fn redial(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.redial() };
        Ok(())
    }

    pub fn answer(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.acceptCall() };
        Ok(())
    }

    /// Answers and keeps the conversation on the phone's own earpiece.
    pub fn answer_on_phone(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.acceptCallOnPhone() };
        Ok(())
    }

    /// Hangs up the current call, or declines a ringing one.
    pub fn end_call(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.endCall() };
        Ok(())
    }

    pub fn send_dtmf(&self, key: char) -> Result<(), HfpError> {
        self.require_connected()?;
        if !is_dtmf_digit(key) {
            return Err(HfpError::InvalidDtmf(key));
        }
        unsafe { self.hands_free.sendDTMF(Some(&NSString::from_str(&key.to_string()))) };
        Ok(())
    }

    /// Puts the active call on hold and picks up the held or waiting one.
    pub fn swap_calls(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.holdCall() };
        Ok(())
    }

    /// Ends the active call and picks up the held or waiting one.
    pub fn end_and_accept_waiting(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.releaseActiveCalls() };
        Ok(())
    }

    /// Declines a waiting call, or ends held calls.
    pub fn decline_waiting(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.releaseHeldCalls() };
        Ok(())
    }

    /// Each call arrives as [`HfpEvent::CurrentCall`].
    pub fn request_call_list(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.currentCallList() };
        Ok(())
    }

    /// The phone's own number, if the SIM stores it, arrives as
    /// [`HfpEvent::SubscriberNumber`].
    pub fn request_subscriber_number(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.subscriberNumber() };
        Ok(())
    }

    /// The carrier name arrives as [`HfpEvent::Operator`].
    pub fn request_operator_name(&self) -> Result<(), HfpError> {
        self.send_at_command("AT+COPS=3,0")?;
        self.send_at_command("AT+COPS?")
    }

    /// Sends a raw AT command; unrecognised replies arrive as
    /// [`HfpEvent::UnhandledResult`].
    pub fn send_at_command(&self, command: &str) -> Result<(), HfpError> {
        self.require_connected()?;
        if !is_valid_at_command(command) {
            return Err(HfpError::InvalidAtCommand);
        }
        unsafe { self.hands_free.sendATCommand(Some(&NSString::from_str(command))) };
        Ok(())
    }

    pub fn transfer_audio_to_mac(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.transferAudioToComputer() };
        Ok(())
    }

    pub fn transfer_audio_to_phone(&self) -> Result<(), HfpError> {
        self.require_connected()?;
        unsafe { self.hands_free.transferAudioToPhone() };
        Ok(())
    }

    pub fn set_microphone_muted(&self, muted: bool) {
        unsafe { self.hands_free.setInputMuted(muted) }
    }

    pub fn indicators(&self) -> Indicators {
        let read = |name: Option<&NSString>| unsafe { self.hands_free.indicator(name) };
        unsafe {
            Indicators {
                service: read(IOBluetoothHandsFreeIndicatorService) != 0,
                call_active: read(IOBluetoothHandsFreeIndicatorCall) != 0,
                call_setup: CallSetup::from_indicator(read(IOBluetoothHandsFreeIndicatorCallSetup)),
                call_held: read(IOBluetoothHandsFreeIndicatorCallHeld),
                signal: read(IOBluetoothHandsFreeIndicatorSignal),
                roaming: read(IOBluetoothHandsFreeIndicatorRoam) != 0,
                battery: read(IOBluetoothHandsFreeIndicatorBattChg),
            }
        }
    }

    /// Features this Mac announces (`IOBluetoothHandsFreeDeviceFeatures` bits).
    pub fn local_features(&self) -> u32 {
        unsafe { self.hands_free.supportedFeatures() }
    }

    /// Features the phone announced (`IOBluetoothHandsFreeAudioGatewayFeatures` bits).
    pub fn gateway_features(&self) -> u32 {
        unsafe { self.hands_free.deviceSupportedFeatures() }
    }

    pub fn gateway_call_hold_modes(&self) -> u32 {
        unsafe { self.hands_free.deviceCallHoldModes() }
    }

    fn require_connected(&self) -> Result<(), HfpError> {
        if self.is_connected() {
            Ok(())
        } else {
            Err(HfpError::NotConnected)
        }
    }
}

impl Drop for HandsFree {
    fn drop(&mut self) {
        unsafe { self.hands_free.setDelegate(None) };
        // Also cancels a connection that is still being set up, which could
        // otherwise complete in the background with nobody listening.
        self.disconnect();
    }
}

type SetTimerImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject);

static WORKAROUNDS_ONCE: Once = Once::new();
static ORIG_SET_OUTSTANDING_TIMER: OnceLock<SetTimerImp> = OnceLock::new();
static OUTSTANDING_TIMER_ASSOC_KEY: u8 = 0;

/// Work around two `IOBluetoothHandsFreeDevice` bugs on macOS:
/// 1. `outstandingCommandTimer` is an unretained (`assign`) property that `timeout:` never clears
///    after an AT command times out, causing `objc_retain` use-after-free crashes later.
/// 2. `+CMTI:`/`+CMT:` SMS notifications queue `AT+CNMA` / `AT+CMGR`, which times out on Android
///    and stalls call AT commands (we read/watch SMS over ADB instead).
fn install_iobluetooth_workarounds() {
    WORKAROUNDS_ONCE.call_once(|| {
        let Some(cls) = AnyClass::get(c"IOBluetoothHandsFreeDevice") else {
            return;
        };
        let cls_ptr: *mut objc2::runtime::AnyClass = std::ptr::from_ref(cls).cast_mut();
        // SAFETY: Swizzling instance methods once before any `IOBluetoothHandsFreeDevice` is initialized.
        unsafe {
            let set_timer_sel = sel!(setOutstandingCommandTimer:);
            let method = class_getInstanceMethod(cls_ptr.cast(), set_timer_sel);
            if !method.is_null() {
                let replacement: Imp = std::mem::transmute::<SetTimerImp, Imp>(
                    retained_set_outstanding_command_timer,
                );
                let prev = method_setImplementation(method, replacement);
                if let Some(prev_imp) = prev {
                    let prev_fn: SetTimerImp = std::mem::transmute::<Imp, SetTimerImp>(prev_imp);
                    let _ = ORIG_SET_OUTSTANDING_TIMER.set(prev_fn);
                }
            }

            let noop_imp: Imp = std::mem::transmute::<SetTimerImp, Imp>(ignore_hfp_sms_notification);
            for sms_sel in [
                sel!(processMessageNotificationCMTI:),
                sel!(processMessageNotificationCMT:),
            ] {
                let sms_method = class_getInstanceMethod(cls_ptr.cast(), sms_sel);
                if !sms_method.is_null() {
                    let _ = method_setImplementation(sms_method, noop_imp);
                }
            }
        }
    });
}

unsafe extern "C" fn retained_set_outstanding_command_timer(
    this: *mut AnyObject,
    cmd: Sel,
    timer: *mut AnyObject,
) {
    // SAFETY: Valid Objective-C `IOBluetoothHandsFreeDevice` receiver and optional `NSTimer` value.
    unsafe {
        objc_setAssociatedObject(
            this.cast(),
            (&raw const OUTSTANDING_TIMER_ASSOC_KEY).cast(),
            timer.cast(),
            OBJC_ASSOCIATION_RETAIN_NONATOMIC,
        );
        if let Some(orig) = ORIG_SET_OUTSTANDING_TIMER.get() {
            orig(this, cmd, timer);
        }
    }
}

unsafe extern "C" fn ignore_hfp_sms_notification(
    _this: *mut AnyObject,
    _cmd: Sel,
    _param: *mut AnyObject,
) {
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::ffi::objc_getAssociatedObject;
    use objc2::runtime::NSObject;
    use objc2::{msg_send, ClassType};

    #[test]
    fn iobluetooth_workarounds_retain_timer_and_ignore_cmti() {
        install_iobluetooth_workarounds();
        let Some(cls) = AnyClass::get(c"IOBluetoothHandsFreeDevice") else {
            return;
        };
        // SAFETY: Alloc/init a bare `IOBluetoothHandsFreeDevice` for runtime method verification.
        unsafe {
            let dev_ptr: *mut AnyObject = msg_send![cls, alloc];
            let dev_ptr: *mut AnyObject = msg_send![dev_ptr, init];
            let Some(dev) = Retained::from_raw(dev_ptr) else {
                return;
            };
            let timer_obj: Retained<NSObject> = msg_send![NSObject::class(), new];
            let raw_timer = Retained::as_ptr(&timer_obj) as *mut AnyObject;
            let _: () = msg_send![&*dev, setOutstandingCommandTimer: raw_timer];
            let assoc = objc_getAssociatedObject(
                Retained::as_ptr(&dev).cast(),
                (&raw const OUTSTANDING_TIMER_ASSOC_KEY).cast(),
            );
            assert_eq!(assoc.cast(), raw_timer);

            let nil_timer: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![&*dev, setOutstandingCommandTimer: nil_timer];
            let assoc_cleared = objc_getAssociatedObject(
                Retained::as_ptr(&dev).cast(),
                (&raw const OUTSTANDING_TIMER_ASSOC_KEY).cast(),
            );
            assert!(assoc_cleared.is_null());

            let cmti = NSString::from_str("+CMTI: \"ME\",1");
            let _: () = msg_send![&*dev, processMessageNotificationCMTI: &*cmti];
            let _: () = msg_send![&*dev, processMessageNotificationCMT: &*cmti];
        }
    }
}
