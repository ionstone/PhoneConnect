//! Open Google Messages on its own Android display and control it from the Mac.
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use callaudio::Adb;

const MESSAGES: &str = "com.google.android.apps.messaging";

#[derive(Default)]
pub struct ChatWindow(Mutex<Option<Mirror>>);

struct Mirror {
    child: Child,
    serial: String,
    display: u32,
}

impl ChatWindow {
    pub fn open(&self, adb: &Adb, serial: &str, number: Option<&str>) -> Result<u32, String> {
        let intent = chat_intent(number)?;
        let mut slot = self
            .0
            .lock()
            .map_err(|_| "Couldn't access the Google Messages window.")?;
        let reusable = match slot.as_mut() {
            Some(mirror) => mirror.serial == serial && matches!(mirror.child.try_wait(), Ok(None)),
            None => false,
        };
        if !reusable {
            slot.take();
            *slot = Some(Mirror::start(adb, serial)?);
        }
        let mirror = slot.as_ref().expect("a mirror was started or reused");
        // Launching in a new task on this display keeps the compose UI in the Mac window.
        let launch = format!(
            "am start -W --display {} -f 0x18000000 {intent} -p {MESSAGES}",
            mirror.display
        );
        let result = adb.shell_with_timeout(serial, &launch, Duration::from_secs(30));
        if !result.is_ok_and(|out| {
            out.lines().any(|line| line.trim() == "Status: ok")
                && !out
                    .lines()
                    .any(|line| line.trim_start().starts_with("Error"))
        }) {
            if !reusable {
                slot.take();
            }
            return Err("Couldn't open this chat. Unlock your phone, check that Google Messages is installed, and try again.".into());
        }
        Ok(mirror.child.id())
    }

    pub fn close(&self) {
        if let Ok(mut slot) = self.0.lock() {
            slot.take();
        }
    }
}

fn chat_intent(number: Option<&str>) -> Result<String, String> {
    if let Some(number) = number {
        let digits = number.strip_prefix('+').unwrap_or(number);
        if digits.is_empty() || digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Enter a phone number or choose a recipient.".into());
        }
        return Ok(format!("-a android.intent.action.SENDTO -d smsto:{number}"));
    }
    Ok("-a android.intent.action.MAIN -c android.intent.category.LAUNCHER".into())
}

impl Mirror {
    fn start(adb: &Adb, serial: &str) -> Result<Self, String> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let scrcpy = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("scrcpy"))
            .chain(["/opt/homebrew/bin/scrcpy", "/usr/local/bin/scrcpy"].map(PathBuf::from))
            .find(|file| file.is_file())
            .ok_or(
                "Install scrcpy on this Mac with brew install scrcpy, then open the chat again.",
            )?;
        let child = Command::new(scrcpy)
            .env("ADB", adb.path())
            .args([
                "--serial",
                serial,
                "--new-display=900x1440/320",
                "--no-vd-system-decorations",
                "--no-audio",
                "--no-clipboard-autosync",
                "--window-title=PhoneConnect — Google Messages",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Couldn't start scrcpy: {e}"))?;
        let mut mirror = Self {
            child,
            serial: serial.to_owned(),
            display: 0,
        };
        let stdout = mirror.child.stdout.take().expect("scrcpy stdout was piped");
        let (tx, rx) = mpsc::channel();
        // Drain output for the life of the session. Only the new display ID crosses this channel.
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(id) = display_id(&line) {
                    let _ = tx.send(id);
                }
            }
        });
        mirror.display = rx.recv_timeout(Duration::from_secs(20)).map_err(|_|
            "Couldn't create a Google Messages window. Unlock your phone and check that scrcpy 4.1 or later is installed.")?;
        Ok(mirror)
    }
}

fn display_id(line: &str) -> Option<u32> {
    let (_, info) = line.split_once("New display: ")?;
    let (_, id) = info.rsplit_once("(id=")?;
    id.strip_suffix(')')?.parse().ok().filter(|id| *id > 0)
}

impl Drop for Mirror {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        // Let scrcpy release the Android display before falling back to a forced exit.
        let _ = Command::new("/bin/kill")
            .arg("-INT")
            .arg(self.child.id().to_string())
            .status();
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn bring_forward(pid: u32) {
    use objc2::{
        class, msg_send,
        rc::Retained,
        runtime::{AnyObject, Bool},
    };
    // SAFETY: These are NSRunningApplication's documented signatures; called on the main thread.
    unsafe {
        let app: Option<Retained<AnyObject>> = msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid as i32];
        if let Some(app) = app {
            let _: Bool = msg_send![&*app, activateWithOptions: 2usize];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_a_single_recipient_or_the_chat_list() {
        assert!(chat_intent(Some("+12025550101"))
            .unwrap()
            .ends_with("smsto:+12025550101"));
        assert!(chat_intent(None).unwrap().contains("LAUNCHER"));
        assert!(chat_intent(Some("12;345")).is_err());
        assert!(chat_intent(Some("12,34")).is_err());
    }

    #[test]
    fn only_accepts_the_virtual_display_reported_by_scrcpy() {
        assert_eq!(
            display_id("[server] INFO: New display: 900x1440/320 (id=7)"),
            Some(7)
        );
        assert_eq!(display_id("INFO: Display (id=7)"), None);
        assert_eq!(
            display_id("[server] INFO: New display: 900x1440/320 (id=0)"),
            None
        );
    }
}
