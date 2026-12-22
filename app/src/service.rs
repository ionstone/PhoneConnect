//! Owns the hands-free link to the phone: connects and reconnects, turns
//! Bluetooth events into call state, and carries out the window's commands.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hfp::{io_return_hex, CallDirection, CallSetup, HandsFree, HfpError, HfpEvent, PhoneInfo, IO_RETURN_UNSUPPORTED};
use objc2::MainThreadMarker;
use tauri::{AppHandle, Emitter};

use crate::audio::{self, AudioSettings, CallAudio};
use crate::calls::{Call, CallOutcome, CallPhase, CallRecord, CallTracker};
use crate::contacts::ContactNames;
use crate::main_thread;
use crate::media_remote::{resolve_headset_command, HeadsetAction, HeadsetRemote, ResolvedCommand};
use crate::message_filter::is_important_message;
use crate::notifications::Notifications;
use crate::otp::extract_otp;
use crate::ringtone::{active_ring_call_id, RingtonePlayer};
use crate::state::{LinkStatus, LogLevel, LogLine, Snapshot};
use crate::store::{Settings, Store, MAX_HISTORY};
use crate::window::sync_call_hud;

/// bluetoothd accepts connections only once its "powered on" state has
/// reached this process, which takes a moment after the first IOBluetooth call.
const STARTUP_DELAY: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const FIRST_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(60);
const MAC_DIAL_GRACE_MS: u64 = 10_000;
const CALL_SETUP_ANSWER_GRACE: Duration = Duration::from_millis(1500);
const CALL_SETUP_CLCC_POLL_DELAY: Duration = Duration::from_millis(200);
const CALL_SETUP_CLCC_POLL_SECOND: Duration = Duration::from_millis(750);
const WATCHER_RETRY_DELAY: Duration = Duration::from_secs(10);
const WATCHER_RING_CLCC_DELAY: Duration = Duration::from_millis(350);
const WATCHER_OFFHOOK_CONFIRM_DELAY: Duration = Duration::from_millis(500);
const WATCHER_IDLE_CLEAR_DELAY: Duration = Duration::from_millis(650);
const STALE_CLCC_SUPPRESS_WINDOW: Duration = Duration::from_secs(3);
const HFP_VOIP_CONFIRM_DELAY: Duration = Duration::from_millis(450);
const ANSWER_CALL_VERIFY_DELAY: Duration = Duration::from_millis(250);
const END_CALL_VERIFY_DELAY: Duration = Duration::from_millis(450);
const STALE_CALL_CLEAR_DELAY: Duration = Duration::from_millis(1200);
const MAX_LOG_LINES: usize = 400;

pub const STATE_EVENT: &str = "phone-state";
pub const LOG_EVENT: &str = "phone-log";
pub const HISTORY_EVENT: &str = "history-changed";
pub const CONTACTS_EVENT: &str = "contacts-changed";
pub const MESSAGES_EVENT: &str = "messages-changed";
pub const MESSAGE_BANNER_EVENT: &str = "message-banner";
pub const OPEN_MESSAGE_EVENT: &str = "open-message";
pub const OTP_COPIED_EVENT: &str = "otp-copied";
const MAX_SEEN_MESSAGES: usize = 256;

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageBanner {
    pub id: String,
    pub sender: String,
    pub body: String,
    pub thread: i64,
    pub otp: Option<String>,
    pub photo: Option<String>,
}

const NO_PHONE_MESSAGE: &str =
    "No paired phone. Pair your phone with this Mac in System Settings > Bluetooth.";

struct PendingUnanswered {
    call: Call,
    record: CallRecord,
    mac_audio_requested: bool,
    call_audio_for: Option<u64>,
    token: u64,
    polls: u8,
}

pub struct PhoneService {
    app: AppHandle,
    mtm: MainThreadMarker,
    store: Store,
    settings: Settings,
    history: Vec<CallRecord>,
    contact_names: ContactNames,
    phones: Vec<PhoneInfo>,
    link: Option<HandsFree>,
    status: LinkStatus,
    /// Bumped for every connection attempt, so timers and callbacks that
    /// belong to an older link are ignored.
    attempt: u64,
    wants_link: bool,
    retry_delay: Duration,
    retry_at_ms: Option<u64>,
    operator: Option<String>,
    own_number: Option<String>,
    tracker: CallTracker,
    audio_on_mac: bool,
    audio_supported: Option<bool>,
    log: VecDeque<LogLine>,
    started: bool,
    call_audio: CallAudio,
    /// The call (by start time) call audio was last started for, so a call
    /// whose audio failed to start isn't retried on every Bluetooth update.
    call_audio_for: Option<u64>,
    /// True only when the current call was placed or answered from this Mac.
    mac_audio_requested: bool,
    /// Deadline until which a Mac dial/redial claims the next outgoing call.
    pending_mac_dial_until_ms: Option<u64>,
    /// Tracks `(started_at_ms, is_active)` so non-Mac calls keep audio on phone.
    phone_route_key: Option<(u64, bool)>,
    local_bt_address: Option<String>,
    /// Holds a `CallSetup::None` unanswered finish briefly in case `+CIEV: call=1` arrives right after.
    pending_unanswered: Option<PendingUnanswered>,
    pending_unanswered_token: u64,
    user_ended_call: bool,
    call_watcher: Option<callaudio::PhoneCallWatcher>,
    call_watcher_generation: u64,
    last_watched_state: callaudio::PhoneCallState,
    awaiting_voip_check: bool,
    voip_check_token: u64,
    voip_hfp_active: bool,
    hfp_call_active: bool,
    message_watcher: Option<callaudio::PhoneMessageWatcher>,
    message_watcher_generation: u64,
    seen_message_ids: VecDeque<String>,
    contacts_synced_this_link: bool,
    last_message_banner: Option<MessageBanner>,
    notifications: Notifications,
    window_resize_token: u64,
    window_size_dirty: bool,
    headset_remote: RefCell<HeadsetRemote>,
    last_headset_action_at: Option<Instant>,
    ringtone: RefCell<RingtonePlayer>,
    ring_silenced_for: Option<u64>,
    last_call_ended_at: Option<Instant>,
}

impl PhoneService {
    pub fn new(app: AppHandle, mtm: MainThreadMarker, store: Store) -> Self {
        let local_bt_address = hfp::local_bluetooth_address(mtm);
        let notifications = Notifications::new(app.clone());
        let mut service = Self {
            app,
            mtm,
            store,
            settings: Settings::default(),
            history: Vec::new(),
            contact_names: ContactNames::default(),
            phones: Vec::new(),
            link: None,
            status: LinkStatus::Disconnected,
            attempt: 0,
            wants_link: false,
            retry_delay: FIRST_RETRY,
            retry_at_ms: None,
            operator: None,
            own_number: None,
            tracker: CallTracker::default(),
            audio_on_mac: false,
            audio_supported: None,
            log: VecDeque::new(),
            started: false,
            call_audio: CallAudio::default(),
            call_audio_for: None,
            mac_audio_requested: false,
            pending_mac_dial_until_ms: None,
            phone_route_key: None,
            local_bt_address,
            pending_unanswered: None,
            pending_unanswered_token: 0,
            user_ended_call: false,
            call_watcher: None,
            call_watcher_generation: 0,
            last_watched_state: callaudio::PhoneCallState::Idle,
            awaiting_voip_check: false,
            voip_check_token: 0,
            voip_hfp_active: false,
            hfp_call_active: false,
            message_watcher: None,
            message_watcher_generation: 0,
            seen_message_ids: VecDeque::new(),
            contacts_synced_this_link: false,
            last_message_banner: None,
            notifications,
            window_resize_token: 0,
            window_size_dirty: false,
            headset_remote: RefCell::new(HeadsetRemote::new()),
            last_headset_action_at: None,
            ringtone: RefCell::new(RingtonePlayer::new()),
            ring_silenced_for: None,
            last_call_ended_at: None,
        };
        match service.store.load_settings() {
            Ok(settings) => service.settings = settings,
            Err(error) => service.report(
                LogLevel::Error,
                "settingsLoadFailed",
                format!("Couldn't read settings, using defaults: {error}"),
            ),
        }
        match service.store.load_history() {
            Ok(history) => service.history = history,
            Err(error) => service.report(
                LogLevel::Error,
                "historyLoadFailed",
                format!("Couldn't read the call history: {error}"),
            ),
        }
        match service.store.load_contacts() {
            Ok(contacts) => service.contact_names = ContactNames::new(&contacts),
            Err(_) => service.report(
                LogLevel::Error,
                "contactsLoadFailed",
                "Couldn't read saved contacts. Sync contacts again.".to_owned(),
            ),
        }
        service
    }

    /// Connects to the phone if the user wants that. Called once the window
    /// is up, because the first IOBluetooth call waits for the user to answer
    /// macOS's Bluetooth permission prompt; later calls do nothing.
    pub fn start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.report(
            LogLevel::Info,
            "appStarted",
            format!("PhoneConnect {} started", env!("CARGO_PKG_VERSION")),
        );
        self.phones = hfp::paired_phones(self.mtm);
        if self.selected_phone().is_none() {
            self.status = LinkStatus::NoPhone;
            self.report(LogLevel::Warn, "noPairedPhone", NO_PHONE_MESSAGE.to_owned());
        } else if self.settings.auto_connect {
            self.wants_link = true;
            let attempt = self.attempt;
            main_thread::after(STARTUP_DELAY, move |service| {
                if service.attempt == attempt && service.wants_link {
                    service.begin_attempt();
                }
            });
        }
        self.emit_state();
    }

    pub fn snapshot(&self) -> Snapshot {
        let phone = self.selected_phone();
        Snapshot {
            phones: self.phones.clone(),
            phone_address: phone.map(|p| p.address.clone()),
            phone_name: phone.map(|p| p.name.clone()),
            link: self.status,
            retry_at_ms: self.retry_at_ms,
            indicators: self.connected_link().ok().map(|link| link.indicators()),
            operator: self.operator.clone(),
            own_number: self.own_number.clone(),
            call: self.effective_call().cloned().map(|mut call| {
                (call.name, call.photo) = self
                    .contact_names
                    .display_identity(call.number.as_deref(), call.name.as_deref());
                call
            }),
            waiting: self.tracker.waiting().cloned().map(|mut waiting| {
                (waiting.name, _) = self
                    .contact_names
                    .display_identity(waiting.number.as_deref(), waiting.name.as_deref());
                waiting
            }),
            audio_on_mac: self.audio_on_mac,
            audio_supported: self.audio_supported,
            auto_connect: self.settings.auto_connect,
            important_message_notifications: self.settings.important_message_notifications,
            call_audio: self.call_audio.view(self.settings.call_audio),
        }
    }

    pub fn audio_settings(&self) -> AudioSettings {
        AudioSettings::from_settings(&self.settings)
    }

    pub fn connection_prefs(&self) -> callaudio::ConnectionPrefs {
        audio::connection_prefs(&self.settings)
    }

    pub fn save_audio_settings(&mut self, chosen: AudioSettings) -> Result<(), String> {
        let chosen = chosen.validated()?;
        let target_changed = chosen.differs_for_session(&self.settings);
        let reconnect = self.call_audio.is_running() && target_changed;
        chosen.apply_to(&mut self.settings);
        self.save_settings()?;
        if !self.settings.call_audio {
            self.call_audio.stop();
        } else if reconnect {
            self.call_audio.stop();
            if self.tracker.call().is_some() && self.mac_audio_requested {
                self.start_call_audio_session(true)?;
            }
        }
        if self.status == LinkStatus::Connected && target_changed {
            self.start_call_watcher();
        }
        self.emit_state();
        Ok(())
    }

    /// Remembers the address `set_up_wireless` found, for the Wi-Fi connection.
    pub fn remember_wifi_address(&mut self, address: Option<String>) -> Result<(), String> {
        self.settings.wifi_address = address;
        self.save_settings()
    }

    pub fn saved_window_size(&self) -> Option<(u32, u32)> {
        self.settings.window_size.map(|size| (size.width, size.height))
    }

    pub fn on_main_window_resized(&mut self, width: u32, height: u32) {
        let (width, height) = crate::window::clamp_main_size(width, height);
        if self.settings.window_size.is_none()
            && (width, height) == (crate::window::MAIN_DEFAULT_WIDTH, crate::window::MAIN_DEFAULT_HEIGHT)
        {
            return;
        }
        let next = Some(crate::store::WindowSize { width, height });
        if self.settings.window_size == next {
            return;
        }
        self.settings.window_size = next;
        self.window_size_dirty = true;
        self.window_resize_token += 1;
        let token = self.window_resize_token;
        main_thread::after(Duration::from_millis(400), move |service| {
            if service.window_resize_token == token && service.window_size_dirty {
                service.window_size_dirty = false;
                let _ = service.save_settings();
            }
        });
    }

    pub fn flush_window_size(&mut self) {
        if self.window_size_dirty {
            self.window_size_dirty = false;
            let _ = self.save_settings();
        }
    }

    /// From the window during an active call: switches call audio onto this Mac.
    pub fn start_call_audio(&mut self) -> Result<(), String> {
        let Some(started_at_ms) = self.tracker.call().map(|call| call.started_at_ms) else {
            return Err("Dial or answer a call from this Mac to use Mac call audio.".to_owned());
        };
        self.mac_audio_requested = true;
        self.call_audio_for = Some(started_at_ms);
        self.start_call_audio_session(true)
    }

    pub fn stop_call_audio(&mut self) {
        self.mac_audio_requested = false;
        self.call_audio.stop();
        if self.audio_on_mac {
            let _ = self.with_link(HandsFree::transfer_audio_to_phone);
        }
        if let Some(call) = self.tracker.call() {
            self.phone_route_key = Some((call.started_at_ms, call.phase == CallPhase::Active));
            self.route_to_phone_in_background();
        }
        self.emit_state();
    }

    pub fn set_mac_mic_muted(&mut self, muted: bool) -> Result<(), String> {
        if !self.settings.call_audio {
            return Err("Mac call audio is turned off.".to_owned());
        }
        self.call_audio.set_mac_mic_muted(muted);
        self.headset_remote.borrow().sync_input_muted(muted);
        self.ui_log(
            LogLevel::Info,
            if muted {
                "Mac microphone muted".to_owned()
            } else {
                "Mac microphone unmuted".to_owned()
            },
        );
        self.emit_state();
        Ok(())
    }

    pub fn on_audio_event(&mut self, generation: u64, event: callaudio::SessionEvent) {
        let call_over =
            matches!(event, callaudio::SessionEvent::Ready { .. }) && self.effective_call().is_none();
        if let Some(note) = self.call_audio.apply(generation, event) {
            let level = if note.problem { LogLevel::Warn } else { LogLevel::Info };
            self.report_about_phone(level, "callAudioEvent", note.message);
        }
        if call_over && self.call_audio.follows_call() {
            log::info!("logName=followCallAudioStop, reason=audioReadyNoCall");
            self.call_audio.stop();
        }
        self.emit_state();
    }

    fn start_call_audio_session(&mut self, follows_call: bool) -> Result<(), String> {
        let started = self.call_audio.start(&self.settings, follows_call, |generation, event| {
            main_thread::post(move |service| service.on_audio_event(generation, event));
        });
        self.emit_state();
        started
    }

    /// Starts call audio when a call was placed or answered from this Mac,
    /// and stops it when the call is over. Calls placed or answered on the phone
    /// stay on the phone unless the user clicks Mac Audio manually.
    fn follow_call_for_audio(&mut self) {
        if self.awaiting_voip_check {
            return;
        }
        if self.tracker.call().is_none() && self.pending_unanswered.is_some() {
            return;
        }
        let call_info = self.tracker.call().map(|call| {
            (
                call.started_at_ms,
                call.direction == CallDirection::Outgoing,
                call.phase == CallPhase::Active,
            )
        });
        let current = call_info.map(|(started_at_ms, _, _)| started_at_ms);
        let claimed_by_mac_dial = call_info.is_some_and(|(_, is_outgoing, _)| {
            is_outgoing
                && self
                    .pending_mac_dial_until_ms
                    .take()
                    .is_some_and(|deadline| now_ms() <= deadline)
        });
        if claimed_by_mac_dial {
            self.mac_audio_requested = true;
        }
        match should_auto_start_call_audio(
            current,
            self.settings.call_audio,
            self.mac_audio_requested,
            self.call_audio_for,
        ) {
            Some(call) => {
                self.call_audio_for = Some(call);
                if !self.call_audio.is_running() {
                    log::info!("logName=followCallAudioStart, call={call}");
                    if let Err(message) = self.start_call_audio_session(true) {
                        self.ui_log(LogLevel::Warn, message);
                    }
                }
            }
            None if current.is_none() => {
                let was_mac_call = self.mac_audio_requested || self.call_audio_for.is_some();
                if self.call_audio.is_running() || was_mac_call {
                    log::info!("logName=followCallAudioStop, reason=noCall, wasMacCall={was_mac_call}");
                }
                self.call_audio_for = None;
                self.mac_audio_requested = false;
                self.phone_route_key = None;
                self.call_audio.stop();
                self.call_audio.set_mac_mic_muted(false);
                if was_mac_call {
                    self.route_to_phone_in_background();
                }
            }
            None => {}
        }

        if let Some((started_at_ms, _, is_active)) = call_info {
            if !self.mac_audio_requested {
                if self.call_audio.is_running() {
                    log::info!("logName=followCallAudioStop, reason=phoneCallNotMac");
                    self.call_audio.stop();
                }
                if self.audio_on_mac && is_active {
                    let _ = self.with_link(HandsFree::transfer_audio_to_phone);
                }
                let route_key = (started_at_ms, is_active);
                if self.phone_route_key != Some(route_key) {
                    self.phone_route_key = Some(route_key);
                    log::info!(
                        "logName=routePhoneCallToEarpiece, call={started_at_ms}, active={is_active}"
                    );
                    self.route_to_phone_in_background();
                }
            }
        }
    }

    pub fn history(&self) -> Vec<CallRecord> {
        self.history
            .iter()
            .cloned()
            .map(|mut record| {
                (record.name, record.photo) = self
                    .contact_names
                    .display_identity(record.number.as_deref(), record.name.as_deref());
                record
            })
            .collect()
    }

    pub fn replace_contact_names(&mut self, names: ContactNames) {
        self.contact_names = names;
        self.emit_state();
        self.emit(HISTORY_EVENT, ());
    }

    pub fn on_contacts_synced(&mut self, names: ContactNames, count: usize) {
        self.contacts_synced_this_link = true;
        log::info!("logName=contactsAutoSynced, count={count}");
        self.replace_contact_names(names);
        self.emit(CONTACTS_EVENT, ());
    }

    pub fn clear_history(&mut self) -> Result<(), String> {
        self.history.clear();
        self.store
            .save_history(&self.history)
            .map_err(|error| format!("Couldn't clear the call history: {error}"))?;
        self.emit(HISTORY_EVENT, ());
        Ok(())
    }

    pub fn log_lines(&self) -> Vec<LogLine> {
        self.log.iter().cloned().collect()
    }

    pub fn refresh_phones(&mut self) -> Vec<PhoneInfo> {
        self.phones = hfp::paired_phones(self.mtm);
        if self.status == LinkStatus::NoPhone && self.selected_phone().is_some() {
            self.status = LinkStatus::Disconnected;
        }
        self.emit_state();
        self.phones.clone()
    }

    pub fn select_phone(&mut self, address: &str) -> Result<(), String> {
        self.phones = hfp::paired_phones(self.mtm);
        let phone = self
            .phones
            .iter()
            .find(|p| p.address.eq_ignore_ascii_case(address))
            .ok_or("That phone isn't paired with this Mac.")?;
        self.settings.phone_address = Some(phone.address.clone());
        self.save_settings()?;
        self.drop_link();
        self.operator = None;
        self.own_number = None;
        self.connect()
    }

    pub fn set_auto_connect(&mut self, enabled: bool) -> Result<(), String> {
        self.settings.auto_connect = enabled;
        self.save_settings()?;
        self.emit_state();
        Ok(())
    }

    pub fn set_important_message_notifications(&mut self, enabled: bool) -> Result<(), String> {
        self.settings.important_message_notifications = enabled;
        self.save_settings()?;
        log::info!("logName=importantMessageNotifications, enabled={enabled}");
        self.emit_state();
        Ok(())
    }

    pub fn connect(&mut self) -> Result<(), String> {
        if self.selected_phone().is_none() {
            return Err(NO_PHONE_MESSAGE.to_owned());
        }
        self.wants_link = true;
        self.retry_delay = FIRST_RETRY;
        self.begin_attempt();
        Ok(())
    }

    pub fn disconnect(&mut self) {
        self.wants_link = false;
        self.drop_link();
        self.report(LogLevel::Info, "userDisconnected", "Disconnected from the phone".to_owned());
        self.emit_state();
    }

    pub fn dial(&mut self, number: &str) -> Result<String, String> {
        let dialled = self.connected_link()?.dial(number).map_err(|e| e.to_string())?;
        self.user_ended_call = false;
        self.tracker.dialled(&dialled);
        self.pending_mac_dial_until_ms = Some(now_ms() + MAC_DIAL_GRACE_MS);
        log::info!("logName=dialStarted");
        self.ui_log(LogLevel::Info, format!("Dialling {dialled}"));
        Ok(dialled)
    }

    pub fn redial(&mut self) -> Result<(), String> {
        self.with_link(HandsFree::redial)?;
        self.user_ended_call = false;
        self.awaiting_voip_check = false;
        self.pending_mac_dial_until_ms = Some(now_ms() + MAC_DIAL_GRACE_MS);
        log::info!("logName=redialStarted");
        Ok(())
    }

    /// While macOS refuses call audio, answering keeps the audio on the phone
    /// instead of letting the phone try (and fail) to send it to the Mac.
    /// Falls back to Android TelecomManager over ADB when HFP doesn't pick up.
    pub fn answer(&mut self) -> Result<(), String> {
        let call_started_at = self.tracker.call().map(|call| call.started_at_ms);
        let call_ringing = self
            .tracker
            .call()
            .is_some_and(|call| call.phase == CallPhase::Ringing);
        log::info!(
            "logName=answerRequested, callRinging={call_ringing}, audioSupported={:?}, callAudio={}",
            self.audio_supported,
            self.settings.call_audio,
        );
        self.user_ended_call = false;
        self.awaiting_voip_check = false;
        self.ring_silenced_for = call_started_at;
        self.ringtone.borrow_mut().stop();
        self.mac_audio_requested = true;
        self.follow_call_for_audio();
        self.emit_state();

        let hfp_result = if self.audio_supported == Some(true) && !self.settings.call_audio {
            self.with_link(HandsFree::answer)
        } else {
            self.with_link(HandsFree::answer_on_phone)
        };
        if let Err(ref error) = hfp_result {
            log::warn!("logName=hfpAnswerFailed, error={error}");
        }
        if call_ringing {
            if hfp_result.is_err() {
                self.answer_call_via_adb(call_started_at);
                return Ok(());
            }
            main_thread::after(ANSWER_CALL_VERIFY_DELAY, move |service| {
                if service.tracker.call().is_some_and(|call| {
                    Some(call.started_at_ms) == call_started_at && call.phase == CallPhase::Ringing
                }) {
                    service.answer_call_via_adb(call_started_at);
                }
            });
        } else if hfp_result.is_err() {
            self.answer_call_via_adb(None);
            return Ok(());
        }
        hfp_result
    }

    pub fn decline(&mut self) -> Result<(), String> {
        self.ring_silenced_for = self.tracker.call().map(|c| c.started_at_ms);
        self.ringtone.borrow_mut().stop();
        self.tracker.declined_by_user();
        self.end_current_call()
    }

    pub fn hang_up(&mut self) -> Result<(), String> {
        self.end_current_call()
    }

    pub fn on_headset_action(&mut self, action: HeadsetAction) {
        let phase = self.effective_call().map(|call| call.phase);
        let Some(command) = resolve_headset_command(action, phase) else {
            return;
        };
        if !matches!(command, ResolvedCommand::ToggleMute | ResolvedCommand::SetMute(_)) {
            let now = Instant::now();
            if self
                .last_headset_action_at
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(400))
            {
                return;
            }
            self.last_headset_action_at = Some(now);
        }
        log::info!("logName=headsetAction, action={action:?}, command={command:?}");
        let result = match command {
            ResolvedCommand::Answer => self.answer(),
            ResolvedCommand::Decline => self.decline(),
            ResolvedCommand::HangUp => self.hang_up(),
            ResolvedCommand::ToggleMute => {
                let muted = self.call_audio.view(self.settings.call_audio).mac_mic_muted;
                self.set_mac_mic_muted(!muted)
            }
            ResolvedCommand::SetMute(muted) => {
                let current_muted = self.call_audio.view(self.settings.call_audio).mac_mic_muted;
                if current_muted == muted {
                    Ok(())
                } else {
                    self.set_mac_mic_muted(muted)
                }
            }
        };
        if let Err(error) = result {
            log::warn!("logName=headsetActionFailed, command={command:?}, error={error}");
        }
    }

    fn end_current_call(&mut self) -> Result<(), String> {
        let was_user_ended = self.user_ended_call;
        let had_tracker_call = self.tracker.call().is_some();
        let call_started_at = self.effective_call().map(|call| call.started_at_ms);
        self.pending_mac_dial_until_ms = None;
        self.ring_silenced_for = None;
        self.ringtone.borrow_mut().stop();
        self.user_ended_call = true;
        if let Some(pending) = self.pending_unanswered.take() {
            self.record_call(pending.record);
        }
        let hfp_result = self.with_link(HandsFree::end_call);
        if should_close_ui_immediately_on_end(
            had_tracker_call,
            was_user_ended,
            self.call_watcher.is_some(),
            self.last_watched_state,
        ) {
            if call_started_at.is_some() {
                log::info!(
                    "logName=cutClosedStaleCall, wasUserEnded={was_user_ended}, hadTrackerCall={had_tracker_call}, watched={:?}",
                    self.last_watched_state
                );
            }
            if !was_user_ended
                && self.last_watched_state != callaudio::PhoneCallState::Idle
                && hfp_result.is_err()
            {
                self.end_call_via_adb(None);
            }
            self.finish_stale_call();
            return Ok(());
        }
        if let Some(started_at) = call_started_at {
            if hfp_result.is_err() {
                self.end_call_via_adb(Some(started_at));
                return Ok(());
            }
            main_thread::after(END_CALL_VERIFY_DELAY, move |service| {
                if service.tracker.call().map(|c| c.started_at_ms) == Some(started_at) {
                    service.end_call_via_adb(Some(started_at));
                }
            });
        } else if hfp_result.is_err() {
            self.end_call_via_adb(None);
        }
        hfp_result
    }

    pub fn send_dtmf(&mut self, key: char) -> Result<(), String> {
        self.connected_link()?.send_dtmf(key).map_err(|e| e.to_string())
    }

    pub fn swap_calls(&mut self) -> Result<(), String> {
        let has_waiting = self.tracker.waiting().is_some();
        self.with_link(HandsFree::swap_calls)?;
        if has_waiting {
            self.mac_audio_requested = true;
            self.follow_call_for_audio();
            self.emit_state();
        }
        Ok(())
    }

    pub fn end_and_accept_waiting(&mut self) -> Result<(), String> {
        self.with_link(HandsFree::end_and_accept_waiting)?;
        self.mac_audio_requested = true;
        self.follow_call_for_audio();
        self.emit_state();
        Ok(())
    }

    pub fn decline_waiting(&mut self) -> Result<(), String> {
        self.with_link(HandsFree::decline_waiting)
    }

    /// Asks for the call-audio link; the result shows up in the log.
    pub fn test_mac_audio(&mut self) -> Result<(), String> {
        self.with_link(HandsFree::connect_audio)?;
        self.ui_log(
            LogLevel::Info,
            "Asking for the call-audio link to the Mac…".to_owned(),
        );
        Ok(())
    }

    fn begin_attempt(&mut self) {
        self.attempt += 1;
        self.retry_at_ms = None;
        self.link = None;
        let attempt = self.attempt;
        let Some(address) = self.selected_phone().map(|p| p.address.clone()) else {
            self.status = LinkStatus::NoPhone;
            self.report(LogLevel::Warn, "noPairedPhone", NO_PHONE_MESSAGE.to_owned());
            self.emit_state();
            return;
        };
        let on_event = move |event: HfpEvent| {
            main_thread::post(move |service| service.on_event(attempt, event));
        };
        match HandsFree::new(self.mtm, &address, on_event) {
            Ok(link) => {
                link.connect();
                self.link = Some(link);
                self.status = LinkStatus::Connecting;
                self.report_about_phone(
                    LogLevel::Info,
                    "connectStarted",
                    format!("Connecting to {}…", self.phone_label()),
                );
                main_thread::after(CONNECT_TIMEOUT, move |service| {
                    service.connect_timed_out(attempt);
                });
            }
            Err(error) => {
                self.status = LinkStatus::Disconnected;
                self.report_about_phone(
                    LogLevel::Error,
                    "linkSetupFailed",
                    format!("Couldn't set up the Bluetooth link: {error}"),
                );
                self.schedule_retry();
            }
        }
        self.emit_state();
    }

    fn connect_timed_out(&mut self, attempt: u64) {
        if attempt != self.attempt || self.status != LinkStatus::Connecting {
            return;
        }
        let reason = "The phone didn't answer. Check that Bluetooth is on and the phone is nearby.";
        self.on_link_lost("connectTimedOut", reason.to_owned());
        self.emit_state();
    }

    fn on_event(&mut self, attempt: u64, event: HfpEvent) {
        if attempt != self.attempt {
            log::debug!("logName=staleHfpEvent");
            return;
        }
        match &event {
            HfpEvent::CallActive { active } => {
                self.hfp_call_active = *active;
                if !*active {
                    self.voip_hfp_active = false;
                }
            }
            HfpEvent::CallSetup {
                setup: CallSetup::None,
            } => {
                if !self.hfp_call_active {
                    self.voip_hfp_active = false;
                }
            }
            HfpEvent::CallSetup {
                setup: CallSetup::Incoming | CallSetup::Outgoing,
            } => {
                if !self.hfp_call_active {
                    self.voip_hfp_active = false;
                }
            }
            HfpEvent::Disconnected { .. } => {
                self.hfp_call_active = false;
                self.voip_hfp_active = false;
            }
            _ => {}
        }
        if self.last_watched_state == callaudio::PhoneCallState::Voip || self.voip_hfp_active {
            if is_call_hfp_event(&event) {
                log::debug!("logName=ignoredVoipHfpEvent, kind={}", event_kind(&event));
                return;
            }
            if matches!(event, HfpEvent::AudioOpened { status: 0 }) {
                self.audio_on_mac = false;
                if let Ok(link) = self.connected_link() {
                    link.disconnect_audio();
                }
                self.route_to_phone_in_background();
                return;
            }
        }
        if self.pending_mac_dial_until_ms.is_none() && !self.mac_audio_requested {
            let voip_identity = match &event {
                HfpEvent::CurrentCall { call } => is_voip_hfp_identity(
                    self.own_number.as_deref(),
                    call.number.as_deref(),
                    call.name.as_deref(),
                ),
                HfpEvent::IncomingCall { number } | HfpEvent::CallWaiting { number } => {
                    is_voip_hfp_identity(self.own_number.as_deref(), Some(number.as_str()), None)
                }
                _ => false,
            };
            if voip_identity {
                log::info!("logName=ignoredVoipByHfpIdentity, kind={}", event_kind(&event));
                if matches!(event, HfpEvent::CallWaiting { .. }) && self.tracker.call().is_some() {
                    return;
                }
                let active_belongs_to_other = self
                    .tracker
                    .call()
                    .and_then(|c| c.number.as_deref())
                    .is_some_and(|num| !is_voip_hfp_identity(self.own_number.as_deref(), Some(num), None));
                if !active_belongs_to_other {
                    self.voip_hfp_active = true;
                    self.discard_voip_call();
                }
                return;
            }
        }
        match &event {
            HfpEvent::Signal { .. } | HfpEvent::Battery { .. } | HfpEvent::Roaming { .. } | HfpEvent::Service { .. } => {
                log::debug!("logName=hfpEvent, kind={}", event_kind(&event));
            }
            HfpEvent::UnhandledResult { code } => {
                let tag: String = code
                    .chars()
                    .map(|c| if c.is_ascii_digit() { '#' } else { c })
                    .collect();
                log::info!("logName=hfpEvent, kind=unhandledResult, shape={tag:?}");
            }
            HfpEvent::CallSetup { setup } => {
                log::info!("logName=hfpEvent, kind=callSetup, setup={setup:?}");
            }
            HfpEvent::CallActive { active } => {
                log::info!("logName=hfpEvent, kind=callActive, active={active}");
            }
            HfpEvent::CurrentCall { call } => {
                log::info!(
                    "logName=hfpEvent, kind=currentCall, direction={:?}, status={:?}",
                    call.direction,
                    call.status
                );
            }
            _ => {
                log::info!("logName=hfpEvent, kind={}", event_kind(&event));
            }
        }
        self.ui_log(event_level(&event), describe(&event));
        match &event {
            HfpEvent::Connected { status: 0 } => self.on_connected(),
            HfpEvent::Connected { status } => self.on_link_lost(
                "connectRefused",
                format!(
                    "The phone refused the hands-free connection ({})",
                    io_return_hex(*status)
                ),
            ),
            HfpEvent::Disconnected { .. } => {
                self.on_link_lost("linkLost", "The phone disconnected".to_owned());
            }
            HfpEvent::AudioOpened { status: 0 } => {
                self.audio_on_mac = true;
                self.audio_supported = Some(true);
            }
            HfpEvent::AudioOpened { status } => {
                self.audio_on_mac = false;
                if *status == IO_RETURN_UNSUPPORTED {
                    self.audio_supported = Some(false);
                }
            }
            HfpEvent::AudioClosed { .. } => self.audio_on_mac = false,
            HfpEvent::Operator { name } => self.operator = Some(name.clone()),
            HfpEvent::SubscriberNumber { number } if !number.is_empty() => {
                self.own_number = Some(number.clone());
            }
            HfpEvent::CallSetup { .. } | HfpEvent::CallActive { .. } | HfpEvent::CallHeld { .. } => {
                self.refresh_call_list();
            }
            _ => {}
        }
        if matches!(
            event,
            HfpEvent::CallSetup {
                setup: CallSetup::Incoming | CallSetup::Outgoing | CallSetup::Alerting
            } | HfpEvent::Disconnected { .. }
        ) {
            if let Some(pending) = self.pending_unanswered.take() {
                self.record_call(pending.record);
            }
            if matches!(
                event,
                HfpEvent::CallSetup {
                    setup: CallSetup::Incoming | CallSetup::Outgoing
                }
            ) && self.tracker.call().is_none()
            {
                self.user_ended_call = false;
            }
        }
        self.apply_call_event(&event);
    }

    fn apply_call_event(&mut self, event: &HfpEvent) {
        if matches!(event, HfpEvent::CurrentCall { .. })
            && should_ignore_stale_clcc(
                self.tracker.call().is_none(),
                self.call_watcher.is_some(),
                self.last_watched_state,
                self.last_call_ended_at,
                Instant::now(),
            )
        {
            log::info!("logName=ignoredStaleClcc");
            return;
        }
        if matches!(
            event,
            HfpEvent::CallSetup {
                setup: CallSetup::Incoming | CallSetup::Outgoing | CallSetup::Alerting
            } | HfpEvent::CallActive { active: true }
        ) {
            self.last_call_ended_at = None;
        }
        let had_call = self.tracker.call().is_some() || self.pending_unanswered.is_some();
        let previous_call = self.tracker.call().cloned();
        let update = self.tracker.apply(event, now_ms());
        let mut finished = update.finished;

        let resumed_from_pending = if self.tracker.call().is_some() {
            self.pending_unanswered.take()
        } else {
            None
        };
        if let Some(pending) = resumed_from_pending {
            self.tracker.restore_answered(&pending.record);
            self.mac_audio_requested = pending.mac_audio_requested;
            self.call_audio_for = pending.call_audio_for;
            log::info!("logName=restoredCallAfterSetupNone");
        }

        if let Some(record) = finished.take() {
            let hold_for_answer = matches!(
                event,
                HfpEvent::CallSetup {
                    setup: CallSetup::None
                }
            ) && !self.user_ended_call
                && matches!(record.outcome, CallOutcome::Unanswered | CallOutcome::Missed);
            if hold_for_answer {
                if let Some(call) = previous_call {
                    self.pending_unanswered_token += 1;
                    let token = self.pending_unanswered_token;
                    log::info!(
                        "logName=pendingUnansweredSet, token={token}, macAudio={}, watched={:?}",
                        self.mac_audio_requested,
                        self.last_watched_state
                    );
                    self.pending_unanswered = Some(PendingUnanswered {
                        call,
                        record,
                        mac_audio_requested: self.mac_audio_requested,
                        call_audio_for: self.call_audio_for,
                        token,
                        polls: 0,
                    });
                    main_thread::after(CALL_SETUP_CLCC_POLL_DELAY, move |service| {
                        if service.pending_unanswered.as_ref().is_some_and(|p| p.token == token) {
                            service.refresh_call_list();
                        }
                    });
                    main_thread::after(CALL_SETUP_CLCC_POLL_SECOND, move |service| {
                        if service.pending_unanswered.as_ref().is_some_and(|p| p.token == token) {
                            service.refresh_call_list();
                        }
                    });
                    main_thread::after(CALL_SETUP_ANSWER_GRACE, move |service| {
                        service.commit_pending_unanswered(token);
                    });
                } else {
                    self.record_call(record);
                }
            } else {
                log::info!(
                    "logName=callFinishedImmediately, kind={}, outcome={:?}, userEnded={}",
                    event_kind(event),
                    record.outcome,
                    self.user_ended_call
                );
                self.user_ended_call = false;
                self.last_call_ended_at = Some(Instant::now());
                self.record_call(record);
            }
        }
        if !self.tracker.call().is_some_and(|c| c.phase == CallPhase::Ringing) {
            self.ring_silenced_for = None;
        }
        if self.tracker.call().is_none() && self.pending_unanswered.is_none() {
            self.user_ended_call = false;
            self.awaiting_voip_check = false;
        } else if !had_call
            && self.call_watcher.is_some()
            && self.last_watched_state == callaudio::PhoneCallState::Idle
            && !self.mac_audio_requested
            && self.pending_mac_dial_until_ms.is_none()
        {
            self.awaiting_voip_check = true;
            self.voip_check_token += 1;
            let token = self.voip_check_token;
            main_thread::after(HFP_VOIP_CONFIRM_DELAY, move |service| {
                service.confirm_hfp_call(token);
            });
        }

        self.follow_call_for_audio();
        if update.ringing && !self.awaiting_voip_check {
            self.sync_hud();
        }
        self.emit_state();
    }

    fn confirm_hfp_call(&mut self, token: u64) {
        if !self.awaiting_voip_check || self.voip_check_token != token {
            return;
        }
        self.awaiting_voip_check = false;
        if self.last_watched_state == callaudio::PhoneCallState::Voip {
            self.discard_voip_call();
            return;
        }
        self.follow_call_for_audio();
        self.emit_state();
    }

    fn discard_voip_call(&mut self) {
        self.awaiting_voip_check = false;
        self.voip_check_token += 1;
        self.voip_hfp_active = false;
        self.hfp_call_active = false;
        let had_any = self.tracker.call().is_some()
            || self.tracker.waiting().is_some()
            || self.pending_unanswered.is_some();
        self.pending_unanswered = None;
        self.user_ended_call = false;
        self.ring_silenced_for = None;
        let _ = self.tracker.reset(now_ms());
        if had_any || self.call_audio_for.is_some() || self.mac_audio_requested {
            log::info!("logName=ignoredVoipCall");
        }
        self.call_audio_for = None;
        self.mac_audio_requested = false;
        self.phone_route_key = None;
        self.follow_call_for_audio();
        if self.audio_on_mac {
            self.audio_on_mac = false;
            if let Ok(link) = self.connected_link() {
                link.disconnect_audio();
            }
            self.route_to_phone_in_background();
        }
        self.emit_state();
    }

    fn effective_call(&self) -> Option<&Call> {
        if self.awaiting_voip_check {
            return None;
        }
        self.tracker
            .call()
            .or_else(|| self.pending_unanswered.as_ref().map(|pending| &pending.call))
    }

    fn commit_pending_unanswered(&mut self, token: u64) {
        let Some(mut pending) = self.pending_unanswered.take() else {
            return;
        };
        if pending.token != token {
            self.pending_unanswered = Some(pending);
            return;
        }
        if self.call_watcher.is_some()
            && self.last_watched_state != callaudio::PhoneCallState::Idle
        {
            if self.last_watched_state == callaudio::PhoneCallState::Offhook && pending.polls >= 2 {
                log::info!("logName=pendingUnansweredPromotedOffhook, token={token}");
                self.pending_unanswered = Some(pending);
                self.apply_call_event(&HfpEvent::CallActive { active: true });
                return;
            }
            if pending.polls < 6 {
                pending.polls += 1;
                log::info!(
                    "logName=pendingUnansweredExtended, token={token}, polls={}, watched={:?}",
                    pending.polls,
                    self.last_watched_state
                );
                self.pending_unanswered = Some(pending);
                self.refresh_call_list();
                main_thread::after(CALL_SETUP_CLCC_POLL_SECOND, move |service| {
                    service.commit_pending_unanswered(token);
                });
                return;
            }
        }
        log::info!(
            "logName=pendingUnansweredCommitted, token={token}, watched={:?}",
            self.last_watched_state
        );
        self.user_ended_call = false;
        self.last_call_ended_at = Some(Instant::now());
        self.record_call(pending.record);
        self.follow_call_for_audio();
        self.emit_state();
    }

    fn on_connected(&mut self) {
        self.status = LinkStatus::Connected;
        self.retry_delay = FIRST_RETRY;
        self.retry_at_ms = None;
        self.report_about_phone(
            LogLevel::Info,
            "connected",
            format!("Connected to {}", self.phone_label()),
        );
        let failures: Vec<HfpError> = match &self.link {
            Some(link) => [
                link.request_operator_name(),
                link.request_subscriber_number(),
                link.request_call_list(),
            ]
            .into_iter()
            .filter_map(Result::err)
            .collect(),
            None => Vec::new(),
        };
        for failure in failures {
            self.report(
                LogLevel::Warn,
                "detailsRequestFailed",
                format!("Couldn't ask the phone for its details: {failure}"),
            );
        }
        if self.tracker.call().is_none() {
            self.route_to_phone_in_background();
        }
        self.start_call_watcher();
        self.start_message_watcher();
        crate::commands::sync_contacts_in_background(&self.app, self.connection_prefs());
    }

    fn on_link_lost(&mut self, log_name: &str, reason: String) {
        self.drop_link();
        self.report(LogLevel::Warn, log_name, reason);
        self.schedule_retry();
    }

    fn drop_link(&mut self) {
        self.attempt += 1;
        self.retry_at_ms = None;
        self.link = None;
        self.status = if self.selected_phone().is_some() {
            LinkStatus::Disconnected
        } else {
            LinkStatus::NoPhone
        };
        self.audio_on_mac = false;
        self.user_ended_call = false;
        self.call_watcher_generation += 1;
        self.call_watcher = None;
        self.last_watched_state = callaudio::PhoneCallState::Idle;
        self.awaiting_voip_check = false;
        self.voip_check_token += 1;
        self.voip_hfp_active = false;
        self.hfp_call_active = false;
        self.message_watcher_generation += 1;
        self.message_watcher = None;
        self.contacts_synced_this_link = false;
        if let Some(pending) = self.pending_unanswered.take() {
            self.record_call(pending.record);
        }
        if let Some(record) = self.tracker.reset(now_ms()) {
            self.record_call(record);
        }
    }

    fn start_call_watcher(&mut self) {
        self.call_watcher_generation += 1;
        self.call_watcher = None;
        let generation = self.call_watcher_generation;
        let prefs = self.connection_prefs();
        let spawned = std::thread::Builder::new().name("phone-call-watcher".into()).spawn(move || {
            let outcome = audio::locate_adb().and_then(|adb| {
                let target = callaudio::find_phone(&adb, &prefs)?;
                callaudio::watch_calls(
                    &adb,
                    &target.serial,
                    move |state| {
                        main_thread::post(move |service| service.on_phone_call_state(generation, state));
                    },
                    move || {
                        main_thread::post(move |service| service.on_call_watcher_stopped(generation));
                    },
                )
            });
            main_thread::post(move |service| match outcome {
                Ok(watcher) if service.call_watcher_generation == generation => {
                    log::info!("logName=callWatcherStarted");
                    service.call_watcher = Some(watcher);
                }
                Ok(_) => {}
                Err(error) => {
                    log::debug!("logName=callWatcherSkipped, error={error}");
                    service.schedule_call_watcher_retry(generation);
                }
            });
        });
        if let Err(error) = spawned {
            log::warn!("logName=callWatcherThreadFailed, error={error}");
        }
    }

    fn on_call_watcher_stopped(&mut self, generation: u64) {
        if generation != self.call_watcher_generation {
            return;
        }
        self.call_watcher = None;
        self.schedule_call_watcher_retry(generation);
    }

    fn schedule_call_watcher_retry(&self, generation: u64) {
        if generation != self.call_watcher_generation || self.status != LinkStatus::Connected {
            return;
        }
        main_thread::after(WATCHER_RETRY_DELAY, move |service| {
            if service.call_watcher_generation == generation && service.status == LinkStatus::Connected {
                service.start_call_watcher();
            }
        });
    }

    fn start_message_watcher(&mut self) {
        self.message_watcher_generation += 1;
        self.message_watcher = None;
        self.contacts_synced_this_link = false;
        let generation = self.message_watcher_generation;
        let prefs = self.connection_prefs();
        let spawned = std::thread::Builder::new()
            .name("phone-message-watcher".into())
            .spawn(move || {
                let outcome = audio::locate_adb().and_then(|adb| {
                    let target = callaudio::find_phone(&adb, &prefs)?;
                    callaudio::watch_messages(
                        &adb,
                        &target.serial,
                        move |message| {
                            main_thread::post(move |service| {
                                service.on_incoming_message(generation, message)
                            });
                        },
                        move || {
                            main_thread::post(move |service| {
                                service.on_message_watcher_stopped(generation)
                            });
                        },
                    )
                });
                main_thread::post(move |service| match outcome {
                    Ok(watcher) if service.message_watcher_generation == generation => {
                        log::info!("logName=messageWatcherStarted");
                        service.message_watcher = Some(watcher);
                        if !service.contacts_synced_this_link {
                            crate::commands::sync_contacts_in_background(
                                &service.app,
                                service.connection_prefs(),
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        log::debug!("logName=messageWatcherSkipped, error={error}");
                        service.schedule_message_watcher_retry(generation);
                    }
                });
            });
        if let Err(error) = spawned {
            log::warn!("logName=messageWatcherThreadFailed, error={error}");
        }
    }

    fn on_message_watcher_stopped(&mut self, generation: u64) {
        if generation != self.message_watcher_generation {
            return;
        }
        self.message_watcher = None;
        self.schedule_message_watcher_retry(generation);
    }

    fn schedule_message_watcher_retry(&self, generation: u64) {
        if generation != self.message_watcher_generation || self.status != LinkStatus::Connected {
            return;
        }
        main_thread::after(WATCHER_RETRY_DELAY, move |service| {
            if service.message_watcher_generation == generation
                && service.status == LinkStatus::Connected
            {
                service.start_message_watcher();
            }
        });
    }

    fn on_incoming_message(&mut self, generation: u64, message: callaudio::IncomingMessage) {
        if generation != self.message_watcher_generation || self.status != LinkStatus::Connected {
            return;
        }
        if self.seen_message_ids.contains(&message.id) {
            return;
        }
        self.seen_message_ids.push_back(message.id);
        if self.seen_message_ids.len() > MAX_SEEN_MESSAGES {
            self.seen_message_ids.pop_front();
        }
        let (name, photo) = self
            .contact_names
            .display_identity(Some(&message.address), None);
        let is_saved_contact = name.is_some();
        let otp = extract_otp(&message.body);
        let important = is_important_message(
            &message.address,
            &message.body,
            is_saved_contact,
            otp.is_some(),
        );
        if self.settings.important_message_notifications && !important {
            log::info!(
                "logName=incomingMessageSuppressed, hasOtp={}, savedContact={}",
                otp.is_some(),
                is_saved_contact
            );
            self.emit(MESSAGES_EVENT, ());
            return;
        }
        let sender = name.unwrap_or(message.address);
        log::info!("logName=incomingMessage, hasOtp={}", otp.is_some());
        let banner = MessageBanner {
            id: crate::notifications::next_notification_id(),
            sender,
            body: message.body,
            thread: message.thread,
            otp,
            photo,
        };
        self.notifications.notify_message(
            &banner.sender,
            &banner.body,
            banner.thread,
            banner.otp.as_deref(),
            banner.photo.as_deref(),
        );
        self.last_message_banner = Some(banner.clone());
        self.emit(MESSAGE_BANNER_EVENT, &banner);
        crate::window::show_message_hud(&self.app, banner.otp.is_some());
        self.emit(MESSAGES_EVENT, ());
    }

    pub fn last_message_banner(&self) -> Option<MessageBanner> {
        self.last_message_banner.clone()
    }

    pub fn copy_otp_to_clipboard(&mut self, otp: String) {
        crate::notifications::copy_to_clipboard(&otp);
        self.on_otp_copied();
    }

    pub fn open_message_notification(&mut self, thread: Option<i64>) {
        self.last_message_banner = None;
        crate::window::hide_message_hud(&self.app);
        self.open_notification_target(thread);
    }

    pub fn dismiss_message_hud(&mut self) {
        self.last_message_banner = None;
        crate::window::hide_message_hud(&self.app);
    }

    pub fn on_otp_copied(&mut self) {
        log::info!("logName=otpCopiedToClipboard");
        self.emit(OTP_COPIED_EVENT, ());
    }

    pub fn open_notification_target(&mut self, thread: Option<i64>) {
        crate::window::show_main_window(&self.app);
        self.emit(OPEN_MESSAGE_EVENT, thread);
    }

    fn on_phone_call_state(&mut self, generation: u64, state: callaudio::PhoneCallState) {
        if generation != self.call_watcher_generation || self.status != LinkStatus::Connected {
            return;
        }
        log::info!("logName=phoneCallWatch, state={state:?}");
        self.last_watched_state = state;
        if state == callaudio::PhoneCallState::Voip {
            self.discard_voip_call();
            return;
        }
        if matches!(
            state,
            callaudio::PhoneCallState::Ringing
                | callaudio::PhoneCallState::Dialing
                | callaudio::PhoneCallState::Offhook
        ) && self.awaiting_voip_check
        {
            self.awaiting_voip_check = false;
            self.voip_check_token += 1;
            self.follow_call_for_audio();
            self.emit_state();
        }
        match state {
            callaudio::PhoneCallState::Voip => {}
            callaudio::PhoneCallState::Ringing => {
                self.refresh_call_list();
                main_thread::after(WATCHER_RING_CLCC_DELAY, move |service| {
                    if service.last_watched_state == callaudio::PhoneCallState::Ringing
                        && service.tracker.call().is_some_and(|c| c.number.is_none())
                    {
                        service.refresh_call_list();
                    }
                });
                if self.effective_call().is_none() {
                    self.apply_call_event(&HfpEvent::CallSetup {
                        setup: CallSetup::Incoming,
                    });
                }
            }
            callaudio::PhoneCallState::Dialing => {
                self.refresh_call_list();
            }
            callaudio::PhoneCallState::Offhook => {
                self.refresh_call_list();
                main_thread::after(WATCHER_OFFHOOK_CONFIRM_DELAY, move |service| {
                    if service.call_watcher_generation != generation
                        || service.last_watched_state != callaudio::PhoneCallState::Offhook
                    {
                        return;
                    }
                    let should_activate = match service.tracker.call() {
                        None => true,
                        Some(call) => call.phase == CallPhase::Ringing,
                    };
                    if should_activate {
                        service.apply_call_event(&HfpEvent::CallActive { active: true });
                    }
                });
            }
            callaudio::PhoneCallState::Idle => {
                if self.tracker.waiting().is_some() {
                    self.refresh_call_list();
                }
                main_thread::after(WATCHER_IDLE_CLEAR_DELAY, move |service| {
                    if service.call_watcher_generation != generation
                        || service.last_watched_state != callaudio::PhoneCallState::Idle
                    {
                        return;
                    }
                    if let Some(pending) = service.pending_unanswered.take() {
                        service.user_ended_call = false;
                        service.record_call(pending.record);
                        service.follow_call_for_audio();
                        service.emit_state();
                    }
                    if service.tracker.call().is_some() {
                        service.finish_stale_call();
                    } else if service.pending_unanswered.is_none() {
                        service.user_ended_call = false;
                    }
                });
            }
        }
    }

    fn schedule_retry(&mut self) {
        if !self.wants_link {
            return;
        }
        let delay = self.retry_delay;
        self.retry_delay = (delay * 2).min(MAX_RETRY);
        self.retry_at_ms = Some(now_ms() + delay.as_millis() as u64);
        let attempt = self.attempt;
        main_thread::after(delay, move |service| {
            if service.attempt == attempt && service.wants_link {
                service.begin_attempt();
            }
        });
    }

    fn refresh_call_list(&self) {
        if let Ok(link) = self.connected_link() {
            if let Err(error) = link.request_call_list() {
                log::warn!("logName=callListRequestFailed, error={error}");
            }
        }
    }

    pub fn sync_hud(&self) {
        let call = self.effective_call();
        let has_waiting = self.tracker.waiting().is_some();
        self.headset_remote.borrow_mut().sync(call);
        self.ringtone
            .borrow_mut()
            .sync(active_ring_call_id(call, self.ring_silenced_for), has_waiting);
        sync_call_hud(
            &self.app,
            call.is_some(),
            matches!(call, Some(current) if current.phase == CallPhase::Ringing),
            has_waiting,
        );
    }

    pub fn sync_huds_on_space_change(&self) {
        self.sync_hud();
        crate::window::sync_visible_message_hud(&self.app);
    }

    fn route_to_phone_in_background(&self) {
        let mac_bt = self.local_bt_address.clone();
        self.spawn_adb_action(
            move |adb, serial| callaudio::route_to_phone(adb, serial, mac_bt.as_deref()),
            |service, result| {
                if let Err(error) = result {
                    log::debug!("logName=routeToPhoneSkipped, error={error}");
                }
                let _ = service;
            },
        );
    }

    fn answer_call_via_adb(&self, call_started_at: Option<u64>) {
        self.spawn_adb_action(
            callaudio::answer_call,
            move |service, result| service.on_adb_answer_call(call_started_at, result),
        );
    }

    fn end_call_via_adb(&self, call_started_at: Option<u64>) {
        self.spawn_adb_action(
            callaudio::end_call,
            move |service, result| service.on_adb_end_call(call_started_at, result),
        );
    }

    fn spawn_adb_action<T: Send + 'static>(
        &self,
        action: impl FnOnce(&callaudio::Adb, &str) -> Result<T, String> + Send + 'static,
        on_done: impl FnOnce(&mut PhoneService, Result<T, String>) + Send + 'static,
    ) {
        let prefs = self.connection_prefs();
        let spawned = std::thread::Builder::new().name("phone-adb-action".into()).spawn(move || {
            let outcome = audio::locate_adb().and_then(|adb| {
                let target = callaudio::find_phone(&adb, &prefs)?;
                action(&adb, &target.serial)
            });
            main_thread::post(move |service| on_done(service, outcome));
        });
        if let Err(error) = spawned {
            log::warn!("logName=adbActionThreadFailed, error={error}");
        }
    }

    fn on_adb_answer_call(
        &mut self,
        call_started_at: Option<u64>,
        result: Result<callaudio::AnswerCallOutcome, String>,
    ) {
        match result {
            Ok(callaudio::AnswerCallOutcome::Answered) => {
                log::info!("logName=adbAnswerSucceeded");
                self.ui_log(LogLevel::Info, "Answered call on phone".to_owned());
                self.refresh_call_list();
                if self.tracker.call().is_some_and(|call| {
                    (call_started_at.is_none() || Some(call.started_at_ms) == call_started_at)
                        && call.phase == CallPhase::Ringing
                }) {
                    self.apply_call_event(&HfpEvent::CallActive { active: true });
                }
            }
            Ok(callaudio::AnswerCallOutcome::Idle) => {
                log::info!("logName=adbAnswerIdle");
                if call_started_at.is_some()
                    && self.tracker.call().map(|c| c.started_at_ms) == call_started_at
                {
                    self.finish_stale_call();
                }
            }
            Err(error) => {
                log::warn!("logName=adbAnswerFailed, error={error}");
                self.ui_log(LogLevel::Warn, format!("Couldn't answer the call: {error}"));
            }
        }
    }

    fn on_adb_end_call(
        &mut self,
        call_started_at: Option<u64>,
        result: Result<callaudio::EndCallOutcome, String>,
    ) {
        match result {
            Ok(callaudio::EndCallOutcome::Ended) => {
                self.ui_log(LogLevel::Info, "Ended call on phone".to_owned());
                self.refresh_call_list();
                if call_started_at.is_some() {
                    main_thread::after(STALE_CALL_CLEAR_DELAY, move |service| {
                        if service.tracker.call().map(|c| c.started_at_ms) == call_started_at {
                            service.finish_stale_call();
                        }
                    });
                }
            }
            Ok(callaudio::EndCallOutcome::Idle) => {
                if call_started_at.is_some()
                    && self.tracker.call().map(|c| c.started_at_ms) == call_started_at
                {
                    self.finish_stale_call();
                }
            }
            Err(error) => {
                log::warn!("logName=adbEndCallFailed, error={error}");
                self.ui_log(LogLevel::Warn, format!("Couldn't end the call: {error}"));
                if call_started_at.is_some()
                    && self.tracker.call().map(|c| c.started_at_ms) == call_started_at
                    && (self.user_ended_call || self.connected_link().is_err())
                {
                    self.finish_stale_call();
                }
            }
        }
    }

    fn finish_stale_call(&mut self) {
        self.user_ended_call = false;
        self.pending_mac_dial_until_ms = None;
        self.ring_silenced_for = None;
        if let Some(pending) = self.pending_unanswered.take() {
            self.record_call(pending.record);
        }
        if let Some(record) = self.tracker.reset(now_ms()) {
            self.record_call(record);
        }
        self.last_call_ended_at = Some(Instant::now());
        self.follow_call_for_audio();
        self.emit_state();
    }

    fn record_call(&mut self, record: CallRecord) {
        if record.outcome == CallOutcome::Missed {
            let number = record.number.as_deref();
            let (name, _) = self.contact_names.display_identity(number, record.name.as_deref());
            let caller = caller_label(name.as_deref(), number);
            self.notify("Missed call", &caller);
        }
        self.history.insert(0, record);
        self.history.truncate(MAX_HISTORY);
        if let Err(error) = self.store.save_history(&self.history) {
            self.report(
                LogLevel::Error,
                "historySaveFailed",
                format!("Couldn't save the call history: {error}"),
            );
        }
        self.emit(HISTORY_EVENT, ());
    }

    fn notify(&mut self, title: &str, body: &str) {
        self.notifications.notify_plain(title, body);
    }

    fn with_link(&self, action: impl FnOnce(&HandsFree) -> Result<(), HfpError>) -> Result<(), String> {
        action(self.connected_link()?).map_err(|e| e.to_string())
    }

    fn connected_link(&self) -> Result<&HandsFree, String> {
        match (&self.link, self.status) {
            (Some(link), LinkStatus::Connected) => Ok(link),
            _ => Err("The phone isn't connected.".to_owned()),
        }
    }

    fn selected_phone(&self) -> Option<&PhoneInfo> {
        let saved = self.settings.phone_address.as_deref();
        saved
            .and_then(|address| self.phones.iter().find(|p| p.address.eq_ignore_ascii_case(address)))
            .or_else(|| self.phones.iter().find(|p| p.hands_free_gateway))
            .or_else(|| self.phones.first())
    }

    fn phone_label(&self) -> String {
        self.selected_phone()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "The phone".to_owned())
    }

    fn save_settings(&mut self) -> Result<(), String> {
        self.store.save_settings(&self.settings).map_err(|error| {
            let message = format!("Couldn't save settings: {error}");
            self.report(LogLevel::Error, "settingsSaveFailed", message.clone());
            message
        })
    }

    /// Writes to the app's log file and the window's log. Messages passed
    /// here must not contain phone numbers, names or addresses.
    fn report(&mut self, level: LogLevel, log_name: &str, message: String) {
        log::log!(file_level(level), "logName={log_name}, message={message:?}");
        self.ui_log(level, message);
    }

    /// For messages that name the phone or quote an address: the log file
    /// gets only the event, the window's log the whole message.
    fn report_about_phone(&mut self, level: LogLevel, log_name: &str, message: String) {
        log::log!(file_level(level), "logName={log_name}");
        self.ui_log(level, message);
    }

    /// Shows a line in the window's log only; it is kept in memory.
    fn ui_log(&mut self, level: LogLevel, message: String) {
        let line = LogLine {
            at_ms: now_ms(),
            level,
            message,
        };
        self.log.push_back(line.clone());
        if self.log.len() > MAX_LOG_LINES {
            self.log.pop_front();
        }
        self.emit(LOG_EVENT, line);
    }

    fn emit_state(&self) {
        self.emit(STATE_EVENT, self.snapshot());
        self.sync_hud();
    }

    fn emit<S: serde::Serialize + Clone>(&self, event: &str, payload: S) {
        if let Err(error) = self.app.emit(event, payload) {
            log::warn!("logName=uiEmitFailed, event={event}, error={error}");
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn should_auto_start_call_audio(
    current_call: Option<u64>,
    setting_enabled: bool,
    mac_audio_requested: bool,
    already_started_for: Option<u64>,
) -> Option<u64> {
    let call = current_call?;
    (setting_enabled && mac_audio_requested && already_started_for != Some(call)).then_some(call)
}

fn should_close_ui_immediately_on_end(
    had_tracker_call: bool,
    was_user_ended: bool,
    watcher_active: bool,
    watched_state: callaudio::PhoneCallState,
) -> bool {
    !had_tracker_call
        || was_user_ended
        || (watcher_active && watched_state == callaudio::PhoneCallState::Idle)
}

fn should_ignore_stale_clcc(
    tracker_empty: bool,
    watcher_active: bool,
    watched_state: callaudio::PhoneCallState,
    last_call_ended_at: Option<Instant>,
    now: Instant,
) -> bool {
    tracker_empty
        && watcher_active
        && watched_state == callaudio::PhoneCallState::Idle
        && last_call_ended_at
            .is_some_and(|ended_at| now.saturating_duration_since(ended_at) <= STALE_CLCC_SUPPRESS_WINDOW)
}

pub fn caller_label(name: Option<&str>, number: Option<&str>) -> String {
    name.or(number)
        .filter(|label| !label.is_empty())
        .unwrap_or("Unknown number")
        .to_owned()
}

fn file_level(level: LogLevel) -> log::Level {
    match level {
        LogLevel::Info => log::Level::Info,
        LogLevel::Warn => log::Level::Warn,
        LogLevel::Error => log::Level::Error,
    }
}

fn event_level(event: &HfpEvent) -> LogLevel {
    match event {
        HfpEvent::Connected { status } if *status != 0 => LogLevel::Error,
        HfpEvent::AudioOpened { status } if *status != 0 => LogLevel::Warn,
        HfpEvent::Disconnected { .. } => LogLevel::Warn,
        _ => LogLevel::Info,
    }
}

fn is_voip_hfp_identity(
    own_number: Option<&str>,
    number: Option<&str>,
    name: Option<&str>,
) -> bool {
    if let Some(num) = number.map(str::trim).filter(|n| !n.is_empty()) {
        let lower = num.to_ascii_lowercase();
        if lower.contains("whatsapp") || num.contains('@') {
            return true;
        }
        if let Some(own) = own_number {
            let own_digits: String = own.chars().filter(|c| c.is_ascii_digit()).collect();
            let num_digits: String = num.chars().filter(|c| c.is_ascii_digit()).collect();
            if own_digits.len() >= 6 && num_digits.len() >= 6 {
                if own_digits == num_digits {
                    return true;
                }
                if own_digits.len() >= 10 && num_digits.len() >= 10 {
                    let own_tail = &own_digits[own_digits.len() - 10..];
                    let num_tail = &num_digits[num_digits.len() - 10..];
                    if own_tail == num_tail {
                        return true;
                    }
                }
            }
        }
        return false;
    }
    name.map(|n| n.to_ascii_lowercase())
        .is_some_and(|lower| lower.contains("whatsapp"))
}

fn is_call_hfp_event(event: &HfpEvent) -> bool {
    matches!(
        event,
        HfpEvent::CallActive { .. }
            | HfpEvent::CallSetup { .. }
            | HfpEvent::CallHeld { .. }
            | HfpEvent::IncomingCall { .. }
            | HfpEvent::CallWaiting { .. }
            | HfpEvent::Ring { .. }
            | HfpEvent::CurrentCall { .. }
    )
}

fn event_kind(event: &HfpEvent) -> &'static str {
    match event {
        HfpEvent::Connected { .. } => "connected",
        HfpEvent::Disconnected { .. } => "disconnected",
        HfpEvent::AudioOpened { .. } => "audioOpened",
        HfpEvent::AudioClosed { .. } => "audioClosed",
        HfpEvent::Service { .. } => "service",
        HfpEvent::CallActive { .. } => "callActive",
        HfpEvent::CallSetup { .. } => "callSetup",
        HfpEvent::CallHeld { .. } => "callHeld",
        HfpEvent::Signal { .. } => "signal",
        HfpEvent::Roaming { .. } => "roaming",
        HfpEvent::Battery { .. } => "battery",
        HfpEvent::IncomingCall { .. } => "incomingCall",
        HfpEvent::CallWaiting { .. } => "callWaiting",
        HfpEvent::Ring { .. } => "ring",
        HfpEvent::CurrentCall { .. } => "currentCall",
        HfpEvent::SubscriberNumber { .. } => "subscriberNumber",
        HfpEvent::Operator { .. } => "operator",
        HfpEvent::UnhandledResult { .. } => "unhandledResult",
    }
}

fn describe(event: &HfpEvent) -> String {
    let yes_no = |value: bool| if value { "yes" } else { "no" };
    match event {
        HfpEvent::Connected { status: 0 } => "Hands-free link is up".to_owned(),
        HfpEvent::Connected { status } => format!("Hands-free link failed ({})", io_return_hex(*status)),
        HfpEvent::Disconnected { status } => format!("Hands-free link closed ({})", io_return_hex(*status)),
        HfpEvent::AudioOpened { status: 0 } => "Call audio is on the Mac".to_owned(),
        HfpEvent::AudioOpened { status } if *status == IO_RETURN_UNSUPPORTED => {
            "macOS refused the call-audio link (kIOReturnUnsupported)".to_owned()
        }
        HfpEvent::AudioOpened { status } => format!("Call-audio link failed ({})", io_return_hex(*status)),
        HfpEvent::AudioClosed { .. } => "Call-audio link closed".to_owned(),
        HfpEvent::Service { available } => format!("Network service: {}", yes_no(*available)),
        HfpEvent::CallActive { active } => format!("Call in progress: {}", yes_no(*active)),
        HfpEvent::CallSetup { setup } => format!(
            "Call setup: {}",
            match setup {
                CallSetup::None => "none",
                CallSetup::Incoming => "incoming",
                CallSetup::Outgoing => "dialling",
                CallSetup::Alerting => "ringing at the other end",
            }
        ),
        HfpEvent::CallHeld { state } => format!("Held calls: {state}"),
        HfpEvent::Signal { bars } => format!("Signal: {bars}/5"),
        HfpEvent::Roaming { roaming } => format!("Roaming: {}", yes_no(*roaming)),
        HfpEvent::Battery { level } => format!("Phone battery: {level}/5"),
        HfpEvent::IncomingCall { number } => format!("Caller ID: {number}"),
        HfpEvent::CallWaiting { number } => format!("Call waiting from {number}"),
        HfpEvent::Ring { attempt } => format!("Ring {attempt}"),
        HfpEvent::CurrentCall { call } => format!(
            "Call #{}: {:?}, {:?}, {}",
            call.index,
            call.direction,
            call.status,
            call.number.as_deref().unwrap_or("no number")
        ),
        HfpEvent::SubscriberNumber { number } => format!("This phone's number: {number}"),
        HfpEvent::Operator { name } => format!("Carrier: {name}"),
        HfpEvent::UnhandledResult { code } => format!("Phone says: {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caller_label_prefers_name_then_number() {
        assert_eq!(caller_label(Some("Asha"), Some("+911")), "Asha");
        assert_eq!(caller_label(None, Some("+911")), "+911");
        assert_eq!(caller_label(Some(""), None), "Unknown number");
        assert_eq!(caller_label(None, None), "Unknown number");
    }

    #[test]
    fn describes_audio_refusal_plainly() {
        let text = describe(&HfpEvent::AudioOpened {
            status: IO_RETURN_UNSUPPORTED,
        });
        assert!(text.contains("refused"), "{text}");
        assert_eq!(
            event_level(&HfpEvent::AudioOpened {
                status: IO_RETURN_UNSUPPORTED
            }),
            LogLevel::Warn
        );
        assert_eq!(event_level(&HfpEvent::Signal { bars: 3 }), LogLevel::Info);
    }

    #[test]
    fn now_is_after_2025() {
        assert!(now_ms() > 1_735_689_600_000);
    }

    #[test]
    fn call_audio_only_auto_starts_for_mac_initiated_or_answered_calls() {
        assert_eq!(should_auto_start_call_audio(Some(100), true, false, None), None);
        assert_eq!(should_auto_start_call_audio(Some(100), true, true, None), Some(100));
        assert_eq!(should_auto_start_call_audio(Some(100), true, true, Some(100)), None);
        assert_eq!(should_auto_start_call_audio(Some(100), false, true, None), None);
        assert_eq!(should_auto_start_call_audio(None, true, true, None), None);
    }

    #[test]
    fn identifies_call_hfp_events_for_voip_filtering() {
        assert!(is_call_hfp_event(&HfpEvent::CallSetup {
            setup: CallSetup::Incoming
        }));
        assert!(is_call_hfp_event(&HfpEvent::CallActive { active: true }));
        assert!(is_call_hfp_event(&HfpEvent::IncomingCall {
            number: "+919876543210".into()
        }));
        assert!(!is_call_hfp_event(&HfpEvent::Signal { bars: 4 }));
        assert!(!is_call_hfp_event(&HfpEvent::Battery { level: 3 }));
        assert!(!is_call_hfp_event(&HfpEvent::Connected { status: 0 }));
    }

    #[test]
    fn detects_voip_hfp_identity_from_own_number_or_whatsapp_label() {
        assert!(is_voip_hfp_identity(
            Some("918743985309"),
            Some("918743985309"),
            None
        ));
        assert!(is_voip_hfp_identity(
            Some("918743985309"),
            Some("+918743985309"),
            None
        ));
        assert!(is_voip_hfp_identity(
            Some("918743985309"),
            Some("8743985309"),
            None
        ));
        assert!(is_voip_hfp_identity(
            Some("918743985309"),
            Some("WhatsApp Audio"),
            None
        ));
        assert!(is_voip_hfp_identity(
            Some("918743985309"),
            Some("12345@s.whatsapp.net"),
            None
        ));
        assert!(is_voip_hfp_identity(
            Some("918743985309"),
            None,
            Some("WhatsApp Call")
        ));
        assert!(!is_voip_hfp_identity(
            Some("918743985309"),
            Some("+919810686364"),
            None
        ));
        assert!(!is_voip_hfp_identity(
            Some("918743985309"),
            Some("+919810686364"),
            Some("Rohan WhatsApp")
        ));
    }

    #[test]
    fn cut_closes_ui_immediately_when_call_is_already_idle_or_retried() {
        assert!(should_close_ui_immediately_on_end(
            true,
            false,
            true,
            callaudio::PhoneCallState::Idle
        ));
        assert!(should_close_ui_immediately_on_end(
            true,
            true,
            false,
            callaudio::PhoneCallState::Offhook
        ));
        assert!(should_close_ui_immediately_on_end(
            false,
            false,
            false,
            callaudio::PhoneCallState::Offhook
        ));
        assert!(!should_close_ui_immediately_on_end(
            true,
            false,
            true,
            callaudio::PhoneCallState::Offhook
        ));
        assert!(!should_close_ui_immediately_on_end(
            true,
            false,
            false,
            callaudio::PhoneCallState::Idle
        ));
    }

    #[test]
    fn ignores_stale_clcc_right_after_call_ends_while_watcher_is_idle() {
        let now = Instant::now();
        assert!(should_ignore_stale_clcc(
            true,
            true,
            callaudio::PhoneCallState::Idle,
            Some(now - Duration::from_secs(1)),
            now
        ));
        assert!(!should_ignore_stale_clcc(
            true,
            true,
            callaudio::PhoneCallState::Idle,
            Some(now - Duration::from_secs(5)),
            now
        ));
        assert!(!should_ignore_stale_clcc(
            false,
            true,
            callaudio::PhoneCallState::Idle,
            Some(now),
            now
        ));
        assert!(!should_ignore_stale_clcc(
            true,
            true,
            callaudio::PhoneCallState::Offhook,
            Some(now),
            now
        ));
    }
}
