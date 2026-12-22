//! The phone-side helper (android/helper): pushed over adb and run as the
//! shell user with app_process, so nothing is installed on the phone.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStdin};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::adb::{Adb, AdbError};

const HELPER_JAR: &[u8] = include_bytes!("../../../android/helper/phoneconnect-helper.jar");
const REMOTE_JAR: &str = "/data/local/tmp/phoneconnect-helper.jar";
const REMOTE_CONTACTS_JAR: &str = "/data/local/tmp/phoneconnect-contacts-helper.jar";
const MAIN_CLASS: &str = "dev.ionstone.phoneconnect.Main";
const READY_TIMEOUT: Duration = Duration::from_secs(15);
const EXIT_GRACE: Duration = Duration::from_secs(2);
const CONTACTS_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneContact {
    pub name: String,
    pub numbers: Vec<String>,
    pub emails: Vec<String>,
    /// Base64-encoded JPEG thumbnail from the Android contacts provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<String>,
}

/// What `Main info` reports about the phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneSupport {
    pub model: String,
    pub android: String,
    /// The phone exposes a call-uplink output and lets the shell user use it.
    pub call_audio: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerCallOutcome {
    Answered,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndCallOutcome {
    Ended,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneCallState {
    Idle,
    Ringing,
    Dialing,
    Offhook,
    Voip,
}

pub type PhoneCallWatcher = HelperWatcher;
pub type PhoneMessageWatcher = HelperWatcher;

pub struct HelperWatcher {
    child: Child,
    // Kept open while watching; closing stdin signals the phone helper to exit cleanly.
    stdin: Option<ChildStdin>,
}

impl Drop for HelperWatcher {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        stop_child(&mut self.child);
    }
}

fn spawn_helper_watcher(
    adb: &Adb,
    serial: &str,
    shell_command: &str,
    label: &str,
    on_line: impl Fn(&str) + Send + 'static,
    on_exit: impl FnOnce() + Send + 'static,
) -> Result<HelperWatcher, String> {
    let mut child = adb
        .spawn_shell_piped_stdin(serial, shell_command)
        .map_err(|error| format!("Couldn't start the {label}: {error}"))?;
    let stdin = child.stdin.take();
    let (ready_tx, ready_rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        let label = label.to_owned();
        thread::spawn(move || {
            let mut tx = Some(ready_tx);
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let line = line.trim();
                if let Some(sender) = tx.take() {
                    if line.starts_with("READY") {
                        let _ = sender.send(Ok(()));
                        continue;
                    }
                    let msg = line
                        .strip_prefix("ERROR")
                        .map(|r| r.trim().to_owned())
                        .unwrap_or_else(|| format!("Unexpected {label} line: {line}"));
                    let _ = sender.send(Err(msg));
                    on_exit();
                    return;
                }
                on_line(line);
            }
            if let Some(sender) = tx {
                let _ = sender.send(Err(format!("The {label} exited right away.")));
            }
            on_exit();
        });
    } else {
        on_exit();
    }
    if let Some(mut stderr) = child.stderr.take() {
        thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
        });
    }
    match ready_rx.recv_timeout(READY_TIMEOUT) {
        Ok(Ok(())) => Ok(HelperWatcher { child, stdin }),
        Ok(Err(error)) => {
            stop_child(&mut child);
            Err(error)
        }
        Err(_) => {
            stop_child(&mut child);
            let mut label_cap = label.to_owned();
            if let Some(first) = label_cap.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            Err(format!("{label_cap} didn't start in time."))
        }
    }
}

pub fn watch_calls(
    adb: &Adb,
    serial: &str,
    on_state: impl Fn(PhoneCallState) + Send + 'static,
    on_exit: impl FnOnce() + Send + 'static,
) -> Result<PhoneCallWatcher, String> {
    install(adb, serial)?;
    spawn_helper_watcher(
        adb,
        serial,
        &format!("CLASSPATH={REMOTE_JAR} app_process / {MAIN_CLASS} watch-calls"),
        "call watcher",
        move |line| {
            if let Some(state) = line.strip_prefix("STATE ").and_then(parse_call_state) {
                on_state(state);
            }
        },
        on_exit,
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingMessage {
    pub id: String,
    pub thread: i64,
    pub address: String,
    pub body: String,
    pub date: i64,
    pub kind: u8,
}

pub fn watch_messages(
    adb: &Adb,
    serial: &str,
    on_message: impl Fn(IncomingMessage) + Send + 'static,
    on_exit: impl FnOnce() + Send + 'static,
) -> Result<PhoneMessageWatcher, String> {
    let command = messages_command(adb, serial, "watch-messages")?;
    spawn_helper_watcher(
        adb,
        serial,
        &command,
        "message watcher",
        move |line| {
            if let Some(message) = parse_incoming_message(line) {
                on_message(message);
            }
        },
        on_exit,
    )
}

fn parse_incoming_message(line: &str) -> Option<IncomingMessage> {
    let payload = line.strip_prefix("MESSAGE ")?;
    serde_json::from_str(payload).ok()
}

pub fn check_support(adb: &Adb, serial: &str) -> Result<PhoneSupport, String> {
    install(adb, serial)?;
    let output = adb
        .shell(serial, &format!("CLASSPATH={REMOTE_JAR} app_process / {MAIN_CLASS} info"))
        .map_err(|error| error.to_string())?;
    parse_info(&output)
}

pub fn read_contacts(adb: &Adb, serial: &str) -> Result<Vec<PhoneContact>, String> {
    adb.push(serial, &local_jar()?, REMOTE_CONTACTS_JAR)
        .map_err(|error| error.to_string())?;
    let command = format!("CLASSPATH={REMOTE_CONTACTS_JAR} app_process / {MAIN_CLASS} contacts");
    let output = adb
        .shell_with_timeout(serial, &command, CONTACTS_TIMEOUT)
        .map_err(|error| {
            match error {
                AdbError::TimedOut { .. } => "Contact sync timed out. Unlock the phone and try again.",
                _ => "Couldn't read contacts. Unlock the phone, check its debugging connection, and try again.",
            }
            .to_owned()
        })?;
    parse_contacts(&output)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PhoneMessage {
    pub thread: i64,
    pub address: String,
    pub body: String,
    pub date: i64,
    pub kind: u8,
}

fn messages_command(adb: &Adb, serial: &str, command: &str) -> Result<String, String> {
    const REMOTE: &str = "/data/local/tmp/phoneconnect-messages-helper.jar";
    let jar = local_jar()?;
    adb.run_with_input(
        "copy the SMS helper",
        &["-s", serial, "push", "--sync", &jar.to_string_lossy(), REMOTE],
        Duration::from_secs(30),
        None,
    )
    .map_err(|error| error.to_string())?;
    Ok(format!("CLASSPATH={REMOTE} app_process / {MAIN_CLASS} {command}"))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageHistory {
    pub messages: Vec<PhoneMessage>,
    pub mms_available: bool,
}

pub fn read_messages(adb: &Adb, serial: &str) -> Result<MessageHistory, String> {
    let command = messages_command(adb, serial, "messages")?;
    let output = adb.shell_with_timeout(serial, &command, Duration::from_secs(45))
        .map_err(|_| "Couldn't read SMS. Unlock the phone and check its debugging connection and SMS access.")?;
    parse_message_history(&output)
}

fn parse_message_history(output: &str) -> Result<MessageHistory, String> {
    let payload = output.lines().find_map(|line| line.strip_prefix("MESSAGES "))
        .ok_or("The phone didn't return its SMS history.")?;
    let messages = serde_json::from_str(payload).map_err(|_| "The phone returned incomplete message history.")?;
    Ok(MessageHistory { messages, mms_available: !output.lines().any(|line| line == "MMS_UNAVAILABLE") })
}

pub fn send_sms(adb: &Adb, serial: &str, number: &str, body: &str) -> Result<(), String> {
    let digits = number.strip_prefix('+').unwrap_or(number);
    if digits.is_empty() || digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Enter one phone number, including its country code if needed.".into());
    }
    if body.trim().is_empty() || body.encode_utf16().count() > 1600 {
        return Err("Enter a text message of up to 1,600 characters.".into());
    }
    let command = messages_command(adb, serial, "send-sms")?;
    let input = serde_json::to_vec(&serde_json::json!({ "number": number, "body": body }))
        .map_err(|_| "Couldn't prepare the message.")?;
    let output = adb.run_with_input(
        "submit SMS", &["-s", serial, "shell", "-T", &command], Duration::from_secs(30), Some(input),
    ).map_err(|_| "Couldn't confirm submission. Check Messages on the phone before trying again.")?;
    match output.lines().find_map(|line| line.strip_prefix("SMS ")) {
        Some("SUBMITTED") => Ok(()),
        Some("NO_SIM") => Err("Select a default SIM for text messages on the phone.".into()),
        Some("INVALID") => Err("Check the phone number and message text.".into()),
        _ => Err("Couldn't confirm submission. Check Messages on the phone before trying again.".into()),
    }
}

fn parse_contacts(output: &str) -> Result<Vec<PhoneContact>, String> {
    // The helper only prints this line after it has finished reading the phonebook.
    output
        .lines()
        .find_map(|line| line.strip_prefix("CONTACTS "))
        .and_then(|payload| serde_json::from_str(payload).ok())
        .ok_or_else(|| "The phone returned an incomplete contact list. Try syncing again.".to_owned())
}

pub fn answer_call(adb: &Adb, serial: &str) -> Result<AnswerCallOutcome, String> {
    install(adb, serial)?;
    let output = adb
        .shell(serial, &format!("CLASSPATH={REMOTE_JAR} app_process / {MAIN_CLASS} answer-call"))
        .map_err(|error| error.to_string())?;
    parse_answer_call(&output)
}

pub fn end_call(adb: &Adb, serial: &str) -> Result<EndCallOutcome, String> {
    install(adb, serial)?;
    let output = adb
        .shell(serial, &format!("CLASSPATH={REMOTE_JAR} app_process / {MAIN_CLASS} end-call"))
        .map_err(|error| error.to_string())?;
    parse_end_call(&output)
}

pub fn route_to_phone(adb: &Adb, serial: &str, mac_bt_address: Option<&str>) -> Result<(), String> {
    install(adb, serial)?;
    let command = match mac_bt_address.filter(|addr| is_valid_bt_address(addr)) {
        Some(address) => format!("CLASSPATH={REMOTE_JAR} app_process / {MAIN_CLASS} route-phone {address}"),
        None => format!("CLASSPATH={REMOTE_JAR} app_process / {MAIN_CLASS} route-phone"),
    };
    let output = adb
        .shell(serial, &command)
        .map_err(|error| error.to_string())?;
    if let Some(error) = output.lines().find_map(|line| line.trim().strip_prefix("ERROR")) {
        return Err(format!("The phone helper failed: {}", error.trim()));
    }
    Ok(())
}

/// A running `Main serve`, reachable on `port` through `adb forward`.
pub(crate) struct HelperProcess {
    adb: Adb,
    serial: String,
    child: Child,
    pub(crate) port: u16,
}

impl HelperProcess {
    pub(crate) fn start(adb: &Adb, serial: &str, prebuffer_ms: u32, mute_phone_mic: bool) -> Result<Self, String> {
        install(adb, serial)?;
        let socket = socket_name();
        let mut command =
            format!("CLASSPATH={REMOTE_JAR} app_process / {MAIN_CLASS} serve {socket} {prebuffer_ms}");
        if mute_phone_mic {
            command.push_str(" mute-mic");
        }
        let mut child = adb
            .spawn_shell(serial, &command)
            .map_err(|error| format!("Couldn't start the phone helper: {error}"))?;
        let ready = watch_output(&mut child);
        let outcome = match ready.recv_timeout(READY_TIMEOUT) {
            Ok(Ok(())) => adb
                .forward(serial, &socket)
                .map_err(|error| error.to_string()),
            Ok(Err(reason)) => Err(format!("The phone helper failed to start: {reason}")),
            Err(_) => Err("The phone helper didn't start in time.".to_owned()),
        };
        match outcome {
            Ok(port) => Ok(Self { adb: adb.clone(), serial: serial.to_owned(), child, port }),
            Err(error) => {
                stop_child(&mut child);
                Err(error)
            }
        }
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        // The helper exits by itself once the connection closes.
        let deadline = Instant::now() + EXIT_GRACE;
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        stop_child(&mut self.child);
        if let Err(error) = self.adb.remove_forward(&self.serial, self.port) {
            log::warn!("logName=forwardRemoveFailed, port={}, error={error}", self.port);
        }
    }
}

fn stop_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) {
        if let Err(error) = child.kill() {
            log::warn!("logName=helperKillFailed, error={error}");
        }
    }
    if let Err(error) = child.wait() {
        log::warn!("logName=helperWaitFailed, error={error}");
    }
}

/// Forwards the helper's first READY or ERROR line; keeps draining after
/// that so a chatty helper can't block on a full pipe.
fn watch_output(child: &mut Child) -> mpsc::Receiver<Result<(), String>> {
    let (sender, receiver) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || {
            let mut reported = false;
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let line = line.trim().to_owned();
                if reported {
                    log::debug!("logName=helperOutput, line={line:?}");
                } else if line.starts_with("READY") {
                    reported = sender.send(Ok(())).is_ok();
                } else if let Some(reason) = line.strip_prefix("ERROR") {
                    reported = sender.send(Err(reason.trim().to_owned())).is_ok();
                }
            }
            if !reported && sender.send(Err("it exited right away".to_owned())).is_err() {
                log::debug!("logName=helperWatcherOrphaned");
            }
        });
    }
    if let Some(mut stderr) = child.stderr.take() {
        thread::spawn(move || {
            let mut text = String::new();
            if stderr.read_to_string(&mut text).is_ok() && !text.trim().is_empty() {
                log::debug!("logName=helperStderr, text={:?}", text.trim());
            }
        });
    }
    receiver
}

fn install(adb: &Adb, serial: &str) -> Result<(), String> {
    adb.push(serial, &local_jar()?, REMOTE_JAR)
        .map_err(|error| error.to_string())
}

/// The embedded jar written to a temporary file adb can push. The name
/// carries a hash of the contents, so different builds never share a file.
fn local_jar() -> Result<PathBuf, String> {
    let path = std::env::temp_dir().join(format!("phoneconnect-helper-{:016x}.jar", fnv1a(HELPER_JAR)));
    if fs::read(&path).map_or(true, |bytes| bytes != HELPER_JAR) {
        fs::write(&path, HELPER_JAR).map_err(|error| format!("Couldn't write the phone helper: {error}"))?;
    }
    Ok(path)
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn socket_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    format!("phoneconnect-{}-{nanos}", std::process::id())
}

fn parse_info(output: &str) -> Result<PhoneSupport, String> {
    let value = |key: &str| {
        output
            .lines()
            .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
            .map(str::to_owned)
    };
    if let Some(error) = output.lines().find_map(|line| line.trim().strip_prefix("ERROR")) {
        return Err(format!("The phone helper failed: {}", error.trim()));
    }
    let model = value("model").ok_or("The phone helper gave no answer.")?;
    Ok(PhoneSupport {
        model,
        android: value("android").unwrap_or_default(),
        call_audio: value("telephony_tx").as_deref() == Some("true")
            && value("interceptable").as_deref() == Some("true"),
    })
}

fn parse_call_state(text: &str) -> Option<PhoneCallState> {
    match text.trim() {
        "idle" => Some(PhoneCallState::Idle),
        "ringing" => Some(PhoneCallState::Ringing),
        "dialing" => Some(PhoneCallState::Dialing),
        "offhook" => Some(PhoneCallState::Offhook),
        "voip" => Some(PhoneCallState::Voip),
        _ => None,
    }
}

fn parse_answer_call(output: &str) -> Result<AnswerCallOutcome, String> {
    if let Some(error) = output.lines().find_map(|line| line.trim().strip_prefix("ERROR")) {
        return Err(format!("The phone helper failed: {}", error.trim()));
    }
    match output.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some("answered") => Ok(AnswerCallOutcome::Answered),
        Some("idle") => Ok(AnswerCallOutcome::Idle),
        Some(other) => Err(format!("Unexpected answer-call response: {other}")),
        None => Err("The phone helper gave no answer.".to_owned()),
    }
}

fn parse_end_call(output: &str) -> Result<EndCallOutcome, String> {
    if let Some(error) = output.lines().find_map(|line| line.trim().strip_prefix("ERROR")) {
        return Err(format!("The phone helper failed: {}", error.trim()));
    }
    match output.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some("ended") => Ok(EndCallOutcome::Ended),
        Some("idle") => Ok(EndCallOutcome::Idle),
        Some("failed") => Err("Android Telecom declined to end the call.".to_owned()),
        Some(other) => Err(format!("Unexpected end-call response: {other}")),
        None => Err("The phone helper gave no answer.".to_owned()),
    }
}

fn is_valid_bt_address(address: &str) -> bool {
    let parts: Vec<&str> = address.split([':', '-']).collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_mms_preserves_sms_and_reports_partial_history() {
        let output = r#"MMS_UNAVAILABLE
MESSAGES [{"thread":17,"address":"12345","body":"sample","date":10000,"kind":1}]"#;
        let history = parse_message_history(output).unwrap();
        assert!(!history.mms_available);
        assert_eq!(history.messages[0].thread, 17);
        assert!(parse_message_history("MESSAGES []").unwrap().mms_available);
        assert!(parse_message_history("MMS_UNAVAILABLE").is_err());
    }

    #[test]
    fn contacts_require_a_complete_phonebook_response() {
        let output = concat!(
            "Phone diagnostic\r\n",
            r#"CONTACTS [{"name":"Zoë, \"Z\"\n李","numbers":["+1 555 0100","555 0101"],"emails":["zoe@example.test"],"photo":"/9j/2Q=="},{"name":"Name only","numbers":[],"emails":[]}]"#,
            "\r\n"
        );
        let contacts = parse_contacts(output).unwrap();
        assert_eq!(contacts.len(), 2);
        assert_eq!(contacts[0].name, "Zoë, \"Z\"\n李");
        assert_eq!(contacts[0].numbers, ["+1 555 0100", "555 0101"]);
        assert_eq!(contacts[0].emails, ["zoe@example.test"]);
        assert_eq!(contacts[0].photo.as_deref(), Some("/9j/2Q=="));
        assert!(contacts[1].numbers.is_empty());
        assert!(contacts[1].photo.is_none());
        assert!(parse_contacts("CONTACTS []\n").unwrap().is_empty());
        assert!(parse_contacts("CONTACTS [{").is_err());
        assert!(parse_contacts("ERROR Permission denied").is_err());
    }

    #[test]
    fn parses_phone_support() {
        let output = "model=Google Pixel 9\nandroid=16\nsdk=36\ntelephony_tx=true\ninterceptable=true\n";
        assert_eq!(
            parse_info(output),
            Ok(PhoneSupport { model: "Google Pixel 9".into(), android: "16".into(), call_audio: true })
        );
        let older = "model=Pixel 4\nandroid=12\nsdk=31\ntelephony_tx=true\ninterceptable=false\n";
        assert!(!parse_info(older).unwrap().call_audio);
        assert!(parse_info("ERROR java.lang.Boom").unwrap_err().contains("Boom"));
        assert!(parse_info("").is_err());
    }

    #[test]
    fn helper_jar_is_embedded() {
        // A dex jar is a zip file.
        assert_eq!(&HELPER_JAR[..2], b"PK");
        assert_ne!(fnv1a(b"a"), fnv1a(b"b"));
    }

    #[test]
    fn parses_answer_call_output() {
        assert_eq!(parse_answer_call("answered\n"), Ok(AnswerCallOutcome::Answered));
        assert_eq!(parse_answer_call("idle\n"), Ok(AnswerCallOutcome::Idle));
        assert!(parse_answer_call("unexpected\n").is_err());
        assert!(parse_answer_call("ERROR SecurityException\n").unwrap_err().contains("SecurityException"));
    }

    #[test]
    fn parses_end_call_output() {
        assert_eq!(parse_end_call("ended\n"), Ok(EndCallOutcome::Ended));
        assert_eq!(parse_end_call("idle\n"), Ok(EndCallOutcome::Idle));
        assert!(parse_end_call("failed\n").is_err());
        assert!(parse_end_call("ERROR SecurityException\n").unwrap_err().contains("SecurityException"));
        assert!(is_valid_bt_address("84:2F:57:52:7E:0D"));
        assert!(!is_valid_bt_address("84:2F;rm -rf"));
        assert_eq!(parse_call_state("ringing"), Some(PhoneCallState::Ringing));
        assert_eq!(parse_call_state("offhook"), Some(PhoneCallState::Offhook));
        assert_eq!(parse_call_state("dialing"), Some(PhoneCallState::Dialing));
        assert_eq!(parse_call_state("voip"), Some(PhoneCallState::Voip));
        assert_eq!(parse_call_state("idle"), Some(PhoneCallState::Idle));
        assert_eq!(parse_call_state("other"), None);
    }

    #[test]
    fn socket_names_are_unique_per_process() {
        assert!(socket_name().starts_with(&format!("phoneconnect-{}-", std::process::id())));
    }

    #[test]
    fn parses_incoming_message_events() {
        let line = r#"MESSAGE {"id":"sms:42","thread":7,"address":"VM-HDFCBK-T","body":"123456 is your OTP","date":1797395560228,"kind":1}"#;
        let msg = parse_incoming_message(line).unwrap();
        assert_eq!(msg.id, "sms:42");
        assert_eq!(msg.thread, 7);
        assert_eq!(msg.address, "VM-HDFCBK-T");
        assert_eq!(msg.body, "123456 is your OTP");
        assert_eq!(msg.kind, 1);
        assert!(parse_incoming_message("READY").is_none());
    }
}
