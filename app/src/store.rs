//! Call history, contacts, and settings, kept as JSON in the app's data folder
//! (`~/Library/Application Support/dev.ionstone.phoneconnect`).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use callaudio::{ConnectionMode, PhoneContact};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::calls::CallRecord;

pub const MAX_HISTORY: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Bluetooth address of the phone to connect to.
    pub phone_address: Option<String>,
    /// Connect to the phone when the app starts and whenever the link drops.
    pub auto_connect: bool,
    /// Route call audio through the Mac's microphone and speakers.
    pub call_audio: bool,
    /// How the Mac reaches the phone for call audio (over adb).
    pub connection_mode: ConnectionMode,
    /// `ip:port` saved when wireless was set up over the cable.
    pub wifi_address: Option<String>,
    /// A phone address the user typed.
    pub custom_address: Option<String>,
    /// Mac input device id for call audio; `None` means the system default.
    pub microphone: Option<String>,
    pub speaker: Option<String>,
    /// Mute the phone's own mic while the Mac's mic feeds the call.
    pub mute_phone_mic: bool,
    /// Last logical size chosen by the user for the main window.
    pub window_size: Option<WindowSize>,
    /// Only notify for contacts, OTPs, and important alerts (skip promotions).
    pub important_message_notifications: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            phone_address: None,
            auto_connect: true,
            call_audio: true,
            connection_mode: ConnectionMode::Automatic,
            wifi_address: None,
            custom_address: None,
            microphone: None,
            speaker: None,
            mute_phone_mic: false,
            window_size: None,
            important_message_notifications: false,
        }
    }
}

#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn load_settings(&self) -> io::Result<Settings> {
        self.load("settings.json")
    }

    pub fn save_settings(&self, settings: &Settings) -> io::Result<()> {
        self.save("settings.json", settings)
    }

    /// Newest first.
    pub fn load_history(&self) -> io::Result<Vec<CallRecord>> {
        self.load("history.json")
    }

    pub fn save_history(&self, history: &[CallRecord]) -> io::Result<()> {
        self.save("history.json", &history[..history.len().min(MAX_HISTORY)])
    }

    pub fn load_contacts(&self) -> io::Result<Vec<PhoneContact>> {
        self.load("contacts.json")
    }

    pub fn save_contacts(&self, contacts: &[PhoneContact]) -> io::Result<()> {
        self.save("contacts.json", contacts)
    }

    /// A missing file means "nothing saved yet"; a corrupt one is an error so
    /// the caller can tell the user instead of silently starting over.
    fn load<T: DeserializeOwned + Default>(&self, name: &str) -> io::Result<T> {
        match fs::read(self.dir.join(name)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{name}: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e),
        }
    }

    /// Writes to a temporary file first so a crash can't leave half a file.
    fn save<T: Serialize + ?Sized>(&self, name: &str, value: &T) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
        let target = self.dir.join(name);
        let temporary = temporary_path(&target);
        OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?
            .write_all(&bytes)?;
        fs::rename(&temporary, &target)
    }
}

fn temporary_path(target: &Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    target.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::CallOutcome;
    use hfp::CallDirection;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_store(label: &str) -> Store {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "phoneconnect-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        Store::new(dir)
    }

    fn record(n: u64) -> CallRecord {
        CallRecord {
            number: Some(format!("+91{n:010}")),
            name: None,
            photo: None,
            direction: CallDirection::Incoming,
            outcome: CallOutcome::Missed,
            started_at_ms: n,
            duration_secs: 0,
        }
    }

    #[test]
    fn missing_files_give_defaults() {
        let store = scratch_store("defaults");
        assert_eq!(store.load_settings().unwrap(), Settings::default());
        assert!(store.load_history().unwrap().is_empty());
        assert!(Settings::default().auto_connect);
    }

    #[test]
    fn settings_and_history_round_trip() {
        let store = scratch_store("round-trip");
        let settings = Settings {
            phone_address: Some("00-11-22-33-44-55".into()),
            auto_connect: false,
            connection_mode: ConnectionMode::Tailscale,
            custom_address: Some("192.0.2.10:5555".into()),
            window_size: Some(WindowSize { width: 840, height: 610 }),
            ..Settings::default()
        };
        store.save_settings(&settings).unwrap();
        assert_eq!(store.load_settings().unwrap(), settings);

        let history = vec![record(2), record(1)];
        store.save_history(&history).unwrap();
        assert_eq!(store.load_history().unwrap(), history);
        fs::remove_dir_all(&store.dir).unwrap();
    }

    #[test]
    fn contact_sync_replaces_the_saved_phonebook() {
        let store = scratch_store("contacts");
        assert!(store.load_contacts().unwrap().is_empty());
        let initial = PhoneContact {
            name: "Asha".into(),
            numbers: vec!["+91 555 0100".into()],
            emails: vec![],
            photo: Some("thumbnail-data".into()),
        };
        store.save_contacts(std::slice::from_ref(&initial)).unwrap();
        assert_eq!(store.load_contacts().unwrap(), [initial]);

        let updated = PhoneContact {
            name: "李".into(),
            numbers: vec![],
            emails: vec!["example@example.test".into()],
            photo: None,
        };
        store.save_contacts(std::slice::from_ref(&updated)).unwrap();
        assert_eq!(store.load_contacts().unwrap(), [updated]);
        let permissions = fs::metadata(store.dir.join("contacts.json")).unwrap().permissions();
        assert_eq!(permissions.mode() & 0o777, 0o600);
        fs::remove_dir_all(&store.dir).unwrap();
    }

    #[test]
    fn settings_from_before_call_audio_still_load() {
        let store = scratch_store("old-settings");
        fs::create_dir_all(&store.dir).unwrap();
        fs::write(
            store.dir.join("settings.json"),
            br#"{ "phoneAddress": "00-11-22-33-44-55", "autoConnect": false }"#,
        )
        .unwrap();
        let settings = store.load_settings().unwrap();
        assert_eq!(settings.phone_address.as_deref(), Some("00-11-22-33-44-55"));
        assert!(!settings.auto_connect);
        assert!(settings.call_audio);
        assert_eq!(settings.connection_mode, ConnectionMode::Automatic);
        assert_eq!(settings.window_size, None);
        fs::remove_dir_all(&store.dir).unwrap();
    }

    #[test]
    fn history_is_capped() {
        let store = scratch_store("cap");
        let history: Vec<_> = (0..(MAX_HISTORY as u64 + 20)).map(record).collect();
        store.save_history(&history).unwrap();
        assert_eq!(store.load_history().unwrap().len(), MAX_HISTORY);
        fs::remove_dir_all(&store.dir).unwrap();
    }

    #[test]
    fn corrupt_file_is_reported() {
        let store = scratch_store("corrupt");
        fs::create_dir_all(&store.dir).unwrap();
        fs::write(store.dir.join("history.json"), b"{not json").unwrap();
        let error = store.load_history().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(&store.dir).unwrap();
    }
}
