//! What the window can ask for. Work that uses the phone service runs on the
//! main thread, while device and file I/O can run in the background.

use callaudio::{PhoneContact, SoundDevice};
use hfp::PhoneInfo;
use serde::Serialize;
use tauri::{Manager, State};
use tokio::sync::Mutex;

use crate::audio::{self, AudioSettings};
use crate::calls::CallRecord;
use crate::contacts::ContactNames;
use crate::main_thread::call;
use crate::state::{LogLine, Snapshot};
use crate::store::Store;

pub struct Contacts {
    pub store: Store,
    pub sync: Mutex<()>,
}

/// What the call-audio settings need to show.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioOptions {
    settings: AudioSettings,
    /// Where adb was found, if it was.
    adb_path: Option<String>,
    microphones: Vec<SoundDevice>,
    speakers: Vec<SoundDevice>,
}

#[tauri::command]
pub async fn get_state() -> Result<Snapshot, String> {
    call(|service| service.snapshot()).await
}

#[tauri::command]
pub async fn get_history() -> Result<Vec<CallRecord>, String> {
    call(|service| service.history()).await
}

#[tauri::command]
pub async fn clear_history() -> Result<(), String> {
    call(|service| service.clear_history()).await?
}

#[tauri::command]
pub async fn get_contacts(contacts: State<'_, Contacts>) -> Result<Vec<PhoneContact>, String> {
    let store = contacts.store.clone();
    blocking(move || {
        store.load_contacts().map_err(|error| format!("Couldn't read saved contacts: {error}"))
    })
    .await
}

#[tauri::command]
pub async fn sync_contacts(contacts: State<'_, Contacts>) -> Result<Vec<PhoneContact>, String> {
    let _sync = contacts.sync.try_lock().map_err(|_| "Contact sync is already running.")?;
    let prefs = call(|service| service.connection_prefs()).await?;
    let store = contacts.store.clone();
    let (imported, names) = blocking(move || sync_contacts_blocking(&store, &prefs)).await?;
    call(move |service| service.replace_contact_names(names)).await?;
    Ok(imported)
}

pub fn sync_contacts_in_background(app: &tauri::AppHandle, prefs: callaudio::ConnectionPrefs) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let contacts = handle.state::<Contacts>();
        let Ok(_sync) = contacts.sync.try_lock() else {
            return;
        };
        let store = contacts.store.clone();
        match blocking(move || sync_contacts_blocking(&store, &prefs)).await {
            Ok((imported, names)) => {
                let count = imported.len();
                let _ = call(move |service| service.on_contacts_synced(names, count)).await;
            }
            Err(error) => {
                log::debug!("logName=contactsAutoSyncSkipped, error={error}");
            }
        }
    });
}

fn sync_contacts_blocking(
    store: &Store,
    prefs: &callaudio::ConnectionPrefs,
) -> Result<(Vec<PhoneContact>, ContactNames), String> {
    let adb = audio::locate_adb()?;
    let target = callaudio::find_phone(&adb, prefs)?;
    let imported = callaudio::read_contacts(&adb, &target.serial)?;
    let names = ContactNames::new(&imported);
    store
        .save_contacts(&imported)
        .map_err(|error| format!("Couldn't save contacts: {error}"))?;
    Ok((imported, names))
}

#[derive(Serialize)]
pub struct SmsInbox {
    phone: String,
    #[serde(flatten)]
    history: callaudio::MessageHistory,
}

#[tauri::command]
pub async fn read_messages() -> Result<SmsInbox, String> {
    let prefs = call(|service| service.connection_prefs()).await?;
    blocking(move || {
        let adb = audio::locate_adb()?;
        let target = callaudio::find_phone(&adb, &prefs)?;
        let history = callaudio::read_messages(&adb, &target.serial)?;
        Ok(SmsInbox { phone: target.serial, history })
    })
    .await
}

#[tauri::command]
pub async fn send_sms(phone: Option<String>, number: String, body: String) -> Result<(), String> {
    let prefs = call(|service| service.connection_prefs()).await?;
    blocking(move || {
        let adb = audio::locate_adb()?;
        let target = callaudio::find_phone(&adb, &prefs)?;
        if phone.as_ref().is_some_and(|expected| expected != &target.serial) {
            return Err("The phone connection changed. Refresh Messages before sending.".into());
        }
        callaudio::send_sms(&adb, &target.serial, &number, &body)
    })
    .await
}

#[tauri::command]
pub async fn open_rcs_chat(
    app: tauri::AppHandle,
    phone: Option<String>,
    number: Option<String>,
) -> Result<(), String> {
    let prefs = call(|service| service.connection_prefs()).await?;
    let handle = app.clone();
    let pid = blocking(move || {
        let adb = audio::locate_adb()?;
        let target = callaudio::find_phone(&adb, &prefs)?;
        if phone.as_ref().is_some_and(|expected| expected != &target.serial) {
            return Err("The phone connection changed. Refresh Messages before opening the chat.".into());
        }
        handle.state::<crate::rcs::ChatWindow>().open(&adb, &target.serial, number.as_deref())
    })
    .await?;
    app.run_on_main_thread(move || crate::rcs::bring_forward(pid)).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_log() -> Result<Vec<LogLine>, String> {
    call(|service| service.log_lines()).await
}

#[tauri::command]
pub async fn refresh_phones() -> Result<Vec<PhoneInfo>, String> {
    call(|service| service.refresh_phones()).await
}

#[tauri::command]
pub async fn select_phone(address: String) -> Result<(), String> {
    call(move |service| service.select_phone(&address)).await?
}

#[tauri::command]
pub async fn set_auto_connect(enabled: bool) -> Result<(), String> {
    call(move |service| service.set_auto_connect(enabled)).await?
}

#[tauri::command]
pub async fn set_important_message_notifications(enabled: bool) -> Result<(), String> {
    call(move |service| service.set_important_message_notifications(enabled)).await?
}

#[tauri::command]
pub async fn connect() -> Result<(), String> {
    call(|service| service.connect()).await?
}

#[tauri::command]
pub async fn disconnect() -> Result<(), String> {
    call(|service| service.disconnect()).await
}

#[tauri::command]
pub async fn dial(number: String) -> Result<String, String> {
    call(move |service| service.dial(&number)).await?
}

#[tauri::command]
pub async fn redial() -> Result<(), String> {
    call(|service| service.redial()).await?
}

#[tauri::command]
pub async fn answer() -> Result<(), String> {
    call(|service| service.answer()).await?
}

#[tauri::command]
pub async fn decline() -> Result<(), String> {
    call(|service| service.decline()).await?
}

#[tauri::command]
pub async fn hang_up() -> Result<(), String> {
    call(|service| service.hang_up()).await?
}

#[tauri::command]
pub async fn send_dtmf(key: String) -> Result<(), String> {
    let key = single_char(&key).ok_or("Send one keypad key at a time.")?;
    call(move |service| service.send_dtmf(key)).await?
}

#[tauri::command]
pub async fn swap_calls() -> Result<(), String> {
    call(|service| service.swap_calls()).await?
}

#[tauri::command]
pub async fn end_and_accept_waiting() -> Result<(), String> {
    call(|service| service.end_and_accept_waiting()).await?
}

#[tauri::command]
pub async fn decline_waiting() -> Result<(), String> {
    call(|service| service.decline_waiting()).await?
}

#[tauri::command]
pub async fn test_mac_audio() -> Result<(), String> {
    call(|service| service.test_mac_audio()).await?
}

#[tauri::command]
pub async fn get_audio_options() -> Result<AudioOptions, String> {
    let settings = call(|service| service.audio_settings()).await?;
    let (adb_path, microphones, speakers) = blocking(|| {
        let adb = audio::locate_adb().ok().map(|adb| adb.path().display().to_string());
        Ok((adb, callaudio::input_devices(), callaudio::output_devices()))
    })
    .await?;
    Ok(AudioOptions { settings, adb_path, microphones, speakers })
}

#[tauri::command]
pub async fn save_audio_settings(settings: AudioSettings) -> Result<(), String> {
    call(move |service| service.save_audio_settings(settings)).await?
}

#[tauri::command]
pub async fn start_call_audio() -> Result<(), String> {
    call(|service| service.start_call_audio()).await?
}

#[tauri::command]
pub async fn stop_call_audio() -> Result<(), String> {
    call(|service| service.stop_call_audio()).await
}

#[tauri::command]
pub async fn set_mac_mic_muted(muted: bool) -> Result<(), String> {
    call(move |service| service.set_mac_mic_muted(muted)).await?
}

/// With the phone on the cable: turns on adb over Wi-Fi until the phone restarts.
#[tauri::command]
pub async fn set_up_wireless() -> Result<String, String> {
    let setup = blocking(|| callaudio::set_up_wireless(&audio::locate_adb()?)).await?;
    let address = setup.addresses.first().cloned();
    let remembered = address.clone();
    call(move |service| service.remember_wifi_address(remembered)).await??;
    Ok(match address {
        Some(address) => format!(
            "Wireless is on until the phone restarts. Its Wi-Fi address is {address}; you can unplug the cable."
        ),
        None => "Wireless is on until the phone restarts, but the phone isn't on Wi-Fi. \
                 Use its hotspot or Tailscale, or join Wi-Fi and set up again."
            .to_owned(),
    })
}

/// Finds the phone the chosen way and asks it whether call audio can work.
#[tauri::command]
pub async fn check_phone() -> Result<String, String> {
    let prefs = call(|service| service.connection_prefs()).await?;
    blocking(move || {
        let adb = audio::locate_adb()?;
        let target = callaudio::find_phone(&adb, &prefs)?;
        let support = callaudio::check_support(&adb, &target.serial)?;
        let found = format!("{} (Android {}) over {}", support.model, support.android, target.via.label());
        Ok(if support.call_audio {
            format!("{found}: call audio works with this phone.")
        } else {
            format!("{found}: this phone doesn't let call audio reach the Mac (it needs Android 13 or later).")
        })
    })
    .await
}

/// Restarts adb from PhoneConnect so it gets PhoneConnect's Local Network permission.
#[tauri::command]
pub async fn restart_adb() -> Result<String, String> {
    blocking(|| {
        let adb = audio::locate_adb()?;
        adb.restart_server().map_err(|error| error.to_string())?;
        Ok("adb restarted from PhoneConnect.".to_owned())
    })
    .await
}

/// Runs slow work (adb, device lists) off both the main thread and the async runtime.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| format!("The background task failed: {error}"))?
}

/// Brings up the main window (for example from the floating call banner).
#[tauri::command]
pub fn open_main_window(app: tauri::AppHandle) {
    crate::window::show_main_window(&app);
}

#[tauri::command]
pub async fn get_message_banner() -> Result<Option<crate::service::MessageBanner>, String> {
    call(|service| service.last_message_banner()).await
}

#[tauri::command]
pub async fn copy_otp(otp: String) -> Result<(), String> {
    call(|service| service.copy_otp_to_clipboard(otp)).await
}

#[tauri::command]
pub async fn open_message_notification(thread: Option<i64>) -> Result<(), String> {
    call(move |service| service.open_message_notification(thread)).await
}

#[tauri::command]
pub async fn dismiss_message_hud() -> Result<(), String> {
    call(|service| service.dismiss_message_hud()).await
}

/// The window calls this once it has loaded; the phone service starts then.
#[tauri::command]
pub async fn window_ready() -> Result<(), String> {
    log::info!("logName=windowReady");
    call(|service| service.start()).await
}

/// Lets the window's script errors reach the app log file.
#[tauri::command]
pub fn report_ui_error(message: String) {
    let message: String = message.chars().take(MAX_UI_ERROR_CHARS).collect();
    log::error!("logName=uiError, message={message:?}");
}

const MAX_UI_ERROR_CHARS: usize = 500;

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_ui_error_accepts_long_messages() {
        report_ui_error("x".repeat(MAX_UI_ERROR_CHARS * 4));
    }

    #[test]
    fn single_char_accepts_exactly_one() {
        assert_eq!(single_char("5"), Some('5'));
        assert_eq!(single_char("#"), Some('#'));
        assert_eq!(single_char(""), None);
        assert_eq!(single_char("12"), None);
    }
}
