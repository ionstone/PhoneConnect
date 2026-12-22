//! Call audio on the Mac. A session connects to the phone helper ahead of
//! time (while the phone rings, say) and waits; when the phone reports that a
//! call's audio is live, it opens the Mac's speaker and microphone, plays the
//! caller and sends the microphone into the call, and closes them again when
//! the call ends. The session thread owns the audio streams.

use std::collections::VecDeque;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Serialize;

use crate::adb::Adb;
use crate::helper::HelperProcess;
use crate::network::{self, ConnectionPrefs, Via};
use crate::playout::PlayoutBuffer;
use crate::protocol::{self, Frame};
use crate::resample::Resampler;
use crate::sound::{self, OpenStream};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// A stalled link this long ends the session instead of freezing it.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
/// Time for Bluetooth headsets (e.g. AirPods) to finish switching from A2DP to HFP after mic open.
const BLUETOOTH_SETTLE: Duration = Duration::from_millis(150);
const MAX_STREAM_REOPENS: u32 = 5;
/// Microphone chunks and phone notices waiting for the session thread.
const INPUT_QUEUE: usize = 64;

pub struct SessionConfig {
    pub adb: Adb,
    pub prefs: ConnectionPrefs,
    /// Saved device ids; `None` means the system default.
    pub microphone: Option<String>,
    pub speaker: Option<String>,
    pub mute_phone_mic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SessionEvent {
    Connecting { step: String },
    /// Connected to the phone and waiting for a call's audio to go live.
    Ready { via: Via },
    /// A call is live and its audio runs through the Mac.
    Live { via: Via },
    /// Audio flows, but something is missing or degraded.
    Warning { message: String },
    Stopped { error: Option<String> },
}

type Events = Arc<dyn Fn(SessionEvent) + Send + Sync>;

enum Input {
    MicrophoneReady,
    CallLive(bool),
    ReopenSpeaker(String),
    ReopenMicrophone(String),
    PhoneGone(Result<(), String>),
}

/// Bounded sample buffer for captured microphone audio so startup pauses or
/// temporary socket stalls drop oldest audio instead of stacking seconds of lag.
struct MicBuffer {
    samples: VecDeque<f32>,
    limit: usize,
    target: usize,
}

impl MicBuffer {
    fn new(buffer_ms: u32, sample_rate: u32) -> Self {
        let mut buf = Self {
            samples: VecDeque::new(),
            limit: 0,
            target: 0,
        };
        buf.configure(buffer_ms, sample_rate);
        buf
    }

    fn configure(&mut self, buffer_ms: u32, sample_rate: u32) {
        let per_ms = (sample_rate as usize / 1000).max(1);
        let max_ms = (buffer_ms as usize * 2).max(160);
        self.limit = per_ms * max_ms;
        self.target = self.limit / 2;
    }

    fn push(&mut self, chunk: &[f32]) {
        self.samples.extend(chunk);
        if self.samples.len() > self.limit {
            let excess = self.samples.len() - self.target;
            self.samples.drain(..excess);
        }
    }

    fn drain_into(&mut self, out: &mut Vec<f32>) {
        out.clear();
        out.extend(self.samples.drain(..));
    }

    fn clear(&mut self) {
        self.samples.clear();
    }
}

pub struct Session {
    stop: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    pub fn start(config: SessionConfig, on_event: impl Fn(SessionEvent) + Send + Sync + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mic_muted = Arc::new(AtomicBool::new(false));
        let events: Events = Arc::new(on_event);
        let spawned = {
            let stop = Arc::clone(&stop);
            let mic_muted = Arc::clone(&mic_muted);
            let events = Arc::clone(&events);
            thread::Builder::new().name("call-audio".into()).spawn(move || {
                let error = run(&config, &stop, &mic_muted, &events).err();
                events(SessionEvent::Stopped { error });
            })
        };
        match spawned {
            Ok(thread) => Self { stop, mic_muted, thread: Some(thread) },
            Err(error) => {
                events(SessionEvent::Stopped { error: Some(format!("Couldn't start call audio: {error}")) });
                Self { stop, mic_muted, thread: None }
            }
        }
    }

    pub fn set_mic_muted(&self, muted: bool) {
        self.mic_muted.store(muted, Ordering::SeqCst);
    }

    /// Stops and waits; the phone helper can take a second or two to exit.
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                log::error!("logName=callAudioThreadPanicked");
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.halt();
    }
}

/// Shared between the session thread, the network reader and the speaker.
struct Playback {
    buffer: Arc<Mutex<PlayoutBuffer>>,
    /// The open speaker's sample rate; 0 while no call is live.
    rate: Arc<AtomicU32>,
}

fn run(
    config: &SessionConfig,
    stop: &Arc<AtomicBool>,
    mic_muted: &Arc<AtomicBool>,
    events: &Events,
) -> Result<(), String> {
    events(SessionEvent::Connecting { step: "Finding the phone…".to_owned() });
    let target = network::find_phone(&config.adb, &config.prefs)?;
    if stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    let via = target.via;
    events(SessionEvent::Connecting { step: format!("Connecting over {}…", via.label()) });
    let helper = HelperProcess::start(&config.adb, &target.serial, via.buffer_ms(), config.mute_phone_mic)?;
    let mut link = connect(helper.port)?;

    let playback = Playback {
        buffer: Arc::new(Mutex::new(PlayoutBuffer::new(0, 0))),
        rate: Arc::new(AtomicU32::new(0)),
    };
    let (inputs, received) = mpsc::sync_channel::<Input>(INPUT_QUEUE);
    let reader_link = link
        .try_clone()
        .map_err(|error| format!("Couldn't share the audio link: {error}"))?;
    let reader = spawn_reader(reader_link, &playback, inputs.clone(), Arc::clone(events), Arc::clone(stop))?;
    events(SessionEvent::Ready { via });

    let mut live: Option<LiveAudio> = None;
    let outcome = loop {
        if stop.load(Ordering::SeqCst) {
            break Ok(());
        }
        match received.recv_timeout(POLL) {
            Ok(Input::MicrophoneReady) => {
                if let Some(audio) = &mut live {
                    if let Err(error) = audio.send_available(&mut link) {
                        break Err(error);
                    }
                }
            }
            Ok(Input::CallLive(true)) if live.is_none() => {
                match LiveAudio::open(config, &playback, via.buffer_ms(), mic_muted, &inputs) {
                    Ok(audio) => {
                        live = Some(audio);
                        events(SessionEvent::Live { via });
                    }
                    Err(error) => events(SessionEvent::Warning { message: error }),
                }
            }
            Ok(Input::CallLive(false)) => {
                if live.take().is_some() {
                    events(SessionEvent::Ready { via });
                }
            }
            Ok(Input::CallLive(true)) => {}
            Ok(Input::ReopenSpeaker(reason)) => {
                if let Some(audio) = &mut live {
                    if let Err(error) = audio.reopen_speaker(config.speaker.as_deref(), via.buffer_ms(), &inputs, &reason) {
                        events(SessionEvent::Warning { message: format!("Speaker problem: {error}") });
                    }
                }
            }
            Ok(Input::ReopenMicrophone(reason)) => {
                if let Some(audio) = &mut live {
                    if let Err(error) = audio.reopen_microphone(config.microphone.as_deref(), via.buffer_ms(), &inputs, &reason) {
                        events(SessionEvent::Warning { message: format!("Microphone problem: {error}") });
                    }
                }
            }
            Ok(Input::PhoneGone(result)) => break result,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break Err("The audio reader stopped.".to_owned()),
        }
    };

    drop(live);
    if let Err(error) = protocol::write_frame(&mut link, protocol::QUIT, &[]) {
        log::debug!("logName=quitNotSent, error={error}");
    }
    if let Err(error) = link.shutdown(Shutdown::Both) {
        log::debug!("logName=linkShutdownFailed, error={error}");
    }
    // Unblocks a reader stuck handing over a notice.
    drop(received);
    if reader.join().is_err() {
        log::error!("logName=audioReaderPanicked");
    }
    drop(helper);
    outcome
}

fn connect(port: u16) -> Result<TcpStream, String> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut link = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
        .map_err(|error| format!("Couldn't reach the phone helper: {error}"))?;
    let configure =
        |result: std::io::Result<()>| result.map_err(|error| format!("Couldn't set up the audio link: {error}"));
    configure(link.set_nodelay(true))?;
    configure(link.set_read_timeout(Some(HELLO_TIMEOUT)))?;
    match protocol::read_frame(&mut link) {
        Ok(Some(Frame::Hello(hello))) => protocol::check_hello(&hello)?,
        Ok(Some(other)) => return Err(format!("The phone helper sent {other:?} before its greeting.")),
        Ok(None) => return Err("The phone helper closed the connection.".to_owned()),
        Err(error) => return Err(format!("The phone helper didn't answer: {error}")),
    }
    configure(link.set_read_timeout(None))?;
    configure(link.set_write_timeout(Some(WRITE_TIMEOUT)))?;
    Ok(link)
}

/// The Mac's speaker and microphone while a call is live.
struct LiveAudio {
    speaker: Option<OpenStream>,
    microphone: Option<OpenStream>,
    mic_buffer: Arc<Mutex<MicBuffer>>,
    mic_muted: Arc<AtomicBool>,
    mic_scratch: Vec<f32>,
    to_link: Resampler,
    pending: Vec<f32>,
    buffer: Arc<Mutex<PlayoutBuffer>>,
    rate: Arc<AtomicU32>,
    speaker_reopens: u32,
    mic_reopens: u32,
}

impl LiveAudio {
    fn open(
        config: &SessionConfig,
        playback: &Playback,
        buffer_ms: u32,
        mic_muted: &Arc<AtomicBool>,
        inputs: &SyncSender<Input>,
    ) -> Result<Self, String> {
        // Open the microphone before the speaker so Bluetooth headsets switch
        // from A2DP to HFP before the speaker queries its sample rate.
        let mic_buffer = Arc::new(Mutex::new(MicBuffer::new(buffer_ms, protocol::SAMPLE_RATE)));
        let microphone = open_mic_stream(config.microphone.as_deref(), &mic_buffer, buffer_ms, inputs)?;
        thread::sleep(BLUETOOTH_SETTLE);
        let speaker = open_speaker_stream(config.speaker.as_deref(), &playback.buffer, inputs)?;
        configure_playback(&playback.buffer, buffer_ms, speaker.rate, &playback.rate)?;
        if let Ok(mut buf) = mic_buffer.lock() {
            // Discard audio captured while Bluetooth HFP / speaker setup settled.
            buf.clear();
        }
        Ok(Self {
            to_link: Resampler::new(microphone.rate, protocol::SAMPLE_RATE),
            speaker: Some(speaker),
            microphone: Some(microphone),
            mic_buffer,
            mic_muted: Arc::clone(mic_muted),
            mic_scratch: Vec::new(),
            pending: Vec::new(),
            buffer: Arc::clone(&playback.buffer),
            rate: Arc::clone(&playback.rate),
            speaker_reopens: 0,
            mic_reopens: 0,
        })
    }

    fn reopen_speaker(
        &mut self,
        id: Option<&str>,
        buffer_ms: u32,
        inputs: &SyncSender<Input>,
        reason: &str,
    ) -> Result<(), String> {
        if self.speaker_reopens >= MAX_STREAM_REOPENS {
            return Err(reason.to_owned());
        }
        self.speaker_reopens += 1;
        log::info!("logName=reopeningSpeaker, attempt={}, reason={reason:?}", self.speaker_reopens);
        self.rate.store(0, Ordering::SeqCst);
        self.speaker.take();
        thread::sleep(BLUETOOTH_SETTLE);
        let speaker = open_speaker_stream(id, &self.buffer, inputs)?;
        configure_playback(&self.buffer, buffer_ms, speaker.rate, &self.rate)?;
        self.speaker = Some(speaker);
        Ok(())
    }

    fn reopen_microphone(
        &mut self,
        id: Option<&str>,
        buffer_ms: u32,
        inputs: &SyncSender<Input>,
        reason: &str,
    ) -> Result<(), String> {
        if self.mic_reopens >= MAX_STREAM_REOPENS {
            return Err(reason.to_owned());
        }
        self.mic_reopens += 1;
        log::info!("logName=reopeningMicrophone, attempt={}, reason={reason:?}", self.mic_reopens);
        self.microphone.take();
        thread::sleep(BLUETOOTH_SETTLE);
        let microphone = open_mic_stream(id, &self.mic_buffer, buffer_ms, inputs)?;
        if let Ok(mut buf) = self.mic_buffer.lock() {
            buf.clear();
        }
        self.to_link = Resampler::new(microphone.rate, protocol::SAMPLE_RATE);
        self.pending.clear();
        self.microphone = Some(microphone);
        Ok(())
    }

    fn send_available(&mut self, link: &mut TcpStream) -> Result<(), String> {
        {
            let mut buf = self.mic_buffer.lock().map_err(|_| "The microphone buffer broke.".to_owned())?;
            buf.drain_into(&mut self.mic_scratch);
        }
        if self.mic_scratch.is_empty() {
            return Ok(());
        }
        let muted = self.mic_muted.load(Ordering::SeqCst);
        if muted {
            self.mic_scratch.fill(0.0);
            self.pending.fill(0.0);
        }
        self.to_link.process(&self.mic_scratch, &mut self.pending);
        while self.pending.len() >= protocol::FRAME_SAMPLES {
            let pcm = protocol::f32_to_pcm16(&self.pending[..protocol::FRAME_SAMPLES]);
            self.pending.drain(..protocol::FRAME_SAMPLES);
            let frame = if muted { vec![0u8; pcm.len()] } else { pcm };
            protocol::write_frame(link, protocol::UPLINK, &frame)
                .map_err(|error| format!("The audio link broke: {error}"))?;
        }
        Ok(())
    }
}

impl Drop for LiveAudio {
    fn drop(&mut self) {
        self.rate.store(0, Ordering::SeqCst);
        if let Ok(mut buffer) = self.buffer.lock() {
            buffer.clear();
        }
    }
}

fn open_mic_stream(
    id: Option<&str>,
    mic_buffer: &Arc<Mutex<MicBuffer>>,
    buffer_ms: u32,
    inputs: &SyncSender<Input>,
) -> Result<OpenStream, String> {
    let audio_in = inputs.clone();
    let buffer = Arc::clone(mic_buffer);
    let error_in = inputs.clone();
    let stream = sound::open_microphone(
        id,
        move |samples| {
            // Drop oldest samples if the link falls behind instead of stacking seconds of delay.
            if let Ok(mut locked) = buffer.try_lock() {
                locked.push(samples);
            }
            let _ = audio_in.try_send(Input::MicrophoneReady);
        },
        move |error| {
            let _ = error_in.try_send(Input::ReopenMicrophone(error));
        },
    )?;
    if let Ok(mut locked) = mic_buffer.lock() {
        locked.configure(buffer_ms, stream.rate);
    }
    Ok(stream)
}

fn open_speaker_stream(
    id: Option<&str>,
    buffer: &Arc<Mutex<PlayoutBuffer>>,
    inputs: &SyncSender<Input>,
) -> Result<OpenStream, String> {
    let error_in = inputs.clone();
    sound::open_speaker(id, Arc::clone(buffer), move |error| {
        let _ = error_in.try_send(Input::ReopenSpeaker(error));
    })
}

fn configure_playback(
    buffer: &Arc<Mutex<PlayoutBuffer>>,
    buffer_ms: u32,
    speaker_rate: u32,
    rate_atomic: &AtomicU32,
) -> Result<(), String> {
    let per_ms = speaker_rate as usize / 1000;
    {
        let mut locked = buffer.lock().map_err(|_| "The playback buffer broke.".to_owned())?;
        locked.clear();
        locked.resize(per_ms * buffer_ms as usize, per_ms * buffer_ms as usize * 4);
    }
    rate_atomic.store(speaker_rate, Ordering::SeqCst);
    Ok(())
}

fn spawn_reader(
    mut link: TcpStream,
    playback: &Playback,
    inputs: SyncSender<Input>,
    events: Events,
    stop: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, String> {
    let buffer = Arc::clone(&playback.buffer);
    let rate = Arc::clone(&playback.rate);
    thread::Builder::new()
        .name("call-audio-downlink".into())
        .spawn(move || {
            let result = read_phone(&mut link, &buffer, &rate, &inputs, &events, &stop);
            if inputs.send(Input::PhoneGone(result)).is_err() {
                log::debug!("logName=audioReaderFinishedAfterSession");
            }
        })
        .map_err(|error| format!("Couldn't start the audio reader: {error}"))
}

fn read_phone(
    link: &mut TcpStream,
    buffer: &Mutex<PlayoutBuffer>,
    rate: &AtomicU32,
    inputs: &SyncSender<Input>,
    events: &Events,
    stop: &AtomicBool,
) -> Result<(), String> {
    let mut speaker_rate = 0;
    let mut to_speaker = Resampler::new(protocol::SAMPLE_RATE, protocol::SAMPLE_RATE);
    let mut converted = Vec::new();
    let ended = |reason: String| if stop.load(Ordering::SeqCst) { Ok(()) } else { Err(reason) };
    loop {
        match protocol::read_frame(link) {
            Ok(Some(Frame::Downlink(pcm))) => {
                let current = rate.load(Ordering::SeqCst);
                if current == 0 {
                    continue;
                }
                if current != speaker_rate {
                    speaker_rate = current;
                    to_speaker = Resampler::new(protocol::SAMPLE_RATE, speaker_rate);
                }
                converted.clear();
                to_speaker.process(&protocol::pcm16_to_f32(&pcm), &mut converted);
                buffer
                    .lock()
                    .map_err(|_| "The playback buffer broke.".to_owned())?
                    .push(&converted);
            }
            Ok(Some(Frame::Call(live))) => {
                if inputs.send(Input::CallLive(live)).is_err() {
                    return Ok(());
                }
            }
            Ok(Some(Frame::Error(message))) => events(SessionEvent::Warning { message: explain_phone_error(&message) }),
            Ok(Some(Frame::Status(status))) => log::debug!("logName=helperStatus, status={status:?}"),
            Ok(Some(_)) => {}
            Ok(None) => return ended("The phone ended the audio link.".to_owned()),
            Err(error) => return ended(format!("The audio link broke: {error}")),
        }
    }
}

fn explain_phone_error(message: &str) -> String {
    if let Some(detail) = message.strip_prefix("uplink:") {
        format!("The caller can't hear the Mac: this phone won't take audio into calls ({}).", detail.trim())
    } else if let Some(detail) = message.strip_prefix("downlink:") {
        format!("The caller's voice can't be captured on this phone ({}).", detail.trim())
    } else if let Some(detail) = message.strip_prefix("mute:") {
        format!("The phone's own microphone couldn't be muted ({}).", detail.trim())
    } else {
        format!("The phone helper reported: {message}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_helper_errors() {
        assert!(explain_phone_error("uplink: no telephony tx").contains("can't hear the Mac"));
        assert!(explain_phone_error("downlink: denied").contains("caller's voice"));
        assert!(explain_phone_error("mute: denied").contains("couldn't be muted"));
        assert!(explain_phone_error("other").contains("other"));
    }

    #[test]
    fn helper_greeting_is_checked_on_connect() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let phone = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            protocol::write_frame(&mut socket, protocol::HELLO, b"PhoneConnect 1 16000 20").unwrap();
            let mut frame = [0u8; 3];
            std::io::Read::read_exact(&mut socket, &mut frame).unwrap();
            frame
        });
        let mut link = connect(port).unwrap();
        protocol::write_frame(&mut link, protocol::QUIT, &[]).unwrap();
        assert_eq!(phone.join().unwrap(), [protocol::QUIT, 0, 0]);
    }

    #[test]
    fn wrong_greeting_is_refused() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let phone = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            protocol::write_frame(&mut socket, protocol::HELLO, b"PhoneConnect 9 8000 10").unwrap();
        });
        assert!(connect(port).unwrap_err().contains("different protocol"));
        phone.join().unwrap();
    }

    #[test]
    fn reader_forwards_call_state_and_ends_with_the_phone() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let phone = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            protocol::write_frame(&mut socket, protocol::CALL, b"1").unwrap();
            protocol::write_frame(&mut socket, protocol::DOWNLINK, &[0u8; 640]).unwrap();
            protocol::write_frame(&mut socket, protocol::CALL, b"0").unwrap();
        });
        let link = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let playback = Playback {
            buffer: Arc::new(Mutex::new(PlayoutBuffer::new(480, 4_800))),
            rate: Arc::new(AtomicU32::new(48_000)),
        };
        let (inputs, received) = mpsc::sync_channel(8);
        let events: Events = Arc::new(|_| {});
        let reader = spawn_reader(link, &playback, inputs, events, Arc::new(AtomicBool::new(false))).unwrap();
        phone.join().unwrap();
        let mut seen = Vec::new();
        while let Ok(input) = received.recv_timeout(Duration::from_secs(2)) {
            match input {
                Input::CallLive(live) => seen.push(format!("call {live}")),
                Input::PhoneGone(result) => {
                    seen.push(format!("gone {}", result.is_err()));
                    break;
                }
                Input::MicrophoneReady | Input::ReopenSpeaker(_) | Input::ReopenMicrophone(_) => {}
            }
        }
        reader.join().unwrap();
        assert_eq!(seen, ["call true", "call false", "gone true"]);
        // 20 ms at 16 kHz becomes about 20 ms at 48 kHz once the filter has filled.
        assert!(playback.buffer.lock().unwrap().len() > 0);
    }

    #[test]
    fn mic_buffer_drops_oldest_audio_past_limit() {
        let mut mic = MicBuffer::new(100, 16_000);
        assert_eq!(mic.limit, 3_200);
        let chunk: Vec<f32> = (0..4_000).map(|i| i as f32).collect();
        mic.push(&chunk);
        let mut drained = Vec::new();
        mic.drain_into(&mut drained);
        assert_eq!(drained.len(), 1_600);
        assert_eq!(drained[0], 2_400.0);
    }
}
