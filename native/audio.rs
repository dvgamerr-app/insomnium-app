use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::{self, JoinHandle},
};

use windows::{
    Foundation::TypedEventHandler,
    Media::{Core::MediaSource, Playback::MediaPlayer},
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::HSTRING,
};

const MAX_BYTES: usize = 20 * 1024 * 1024;
const ENDED: u8 = 1;
const FAILED: u8 = 2;

pub struct Player {
    stopping: Arc<AtomicBool>,
    result: Arc<Mutex<Result<bool, String>>>,
    worker: Option<JoinHandle<()>>,
}

impl Player {
    pub fn finished(&self) -> Result<bool, String> {
        self.result
            .lock()
            .map_err(|_| "Audio playback state is unavailable")?
            .clone()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

pub fn play(bytes: &[u8]) -> Result<Player, String> {
    if bytes.len() > MAX_BYTES {
        return Err("Audio playback supports up to 20 MiB".into());
    }
    let mime = audio_type(bytes).ok_or("Expected WAV, MP3, FLAC, ADTS AAC, or Ogg audio bytes")?;
    let bytes = bytes.to_vec();
    let stopping = Arc::new(AtomicBool::new(false));
    let result = Arc::new(Mutex::new(Ok(false)));
    let flag = stopping.clone();
    let outcome = result.clone();
    let worker = thread::Builder::new()
        .name("insomnium-audio".into())
        .spawn(move || {
            let played = play_sound(&bytes, mime, &flag).map(|()| true);
            *outcome
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = played;
        })
        .map_err(|error| format!("Could not start audio worker: {error}"))?;
    Ok(Player {
        stopping,
        result,
        worker: Some(worker),
    })
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

struct Playback {
    player: MediaPlayer,
    ended: Option<i64>,
    failed: Option<i64>,
}

impl Drop for Playback {
    fn drop(&mut self) {
        if let Some(token) = self.ended {
            let _ = self.player.RemoveMediaEnded(token);
        }
        if let Some(token) = self.failed {
            let _ = self.player.RemoveMediaFailed(token);
        }
        let _ = self.player.Close();
    }
}

fn play_sound(bytes: &[u8], mime: &str, stopping: &AtomicBool) -> Result<(), String> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
        .map_err(|error| format!("Could not initialize Windows audio: {error}"))?;
    let _apartment = Apartment;
    if stopping.load(Ordering::Acquire) {
        return Ok(());
    }
    let stream = InMemoryRandomAccessStream::new()
        .map_err(|error| format!("Could not allocate an audio stream: {error}"))?;
    let writer = DataWriter::new()
        .map_err(|error| format!("Could not allocate an audio buffer: {error}"))?;
    writer
        .WriteBytes(bytes)
        .map_err(|error| format!("Could not stage audio bytes: {error}"))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|error| format!("Could not prepare audio buffer: {error}"))?;
    let written = stream
        .WriteAsync(&buffer)
        .and_then(|operation| operation.join())
        .map_err(|error| format!("Could not fill the audio stream: {error}"))?;
    if written as usize != bytes.len() {
        return Err("The in-memory audio stream is incomplete".into());
    }
    if stopping.load(Ordering::Acquire) {
        return Ok(());
    }
    stream
        .Seek(0)
        .map_err(|error| format!("Could not rewind the audio stream: {error}"))?;
    let source = MediaSource::CreateFromStream(&stream, &HSTRING::from(mime))
        .map_err(|error| format!("Could not open in-memory audio: {error}"))?;
    let mut playback = Playback {
        player: MediaPlayer::new()
            .map_err(|error| format!("Could not create audio player: {error}"))?,
        ended: None,
        failed: None,
    };
    let status = Arc::new(AtomicU8::new(0));
    let signal = thread::current();
    let ended = status.clone();
    let wake = signal.clone();
    playback.ended = Some(
        playback
            .player
            .MediaEnded(&TypedEventHandler::new(move |_, _| {
                let _ = ended.compare_exchange(0, ENDED, Ordering::AcqRel, Ordering::Acquire);
                wake.unpark();
                Ok(())
            }))
            .map_err(|error| format!("Could not observe audio completion: {error}"))?,
    );
    let failed = status.clone();
    playback.failed = Some(
        playback
            .player
            .MediaFailed(&TypedEventHandler::new(move |_, _| {
                let _ = failed.compare_exchange(0, FAILED, Ordering::AcqRel, Ordering::Acquire);
                signal.unpark();
                Ok(())
            }))
            .map_err(|error| format!("Could not observe audio errors: {error}"))?,
    );
    if stopping.load(Ordering::Acquire) {
        return Ok(());
    }
    playback
        .player
        .SetSource(&source)
        .and_then(|()| playback.player.Play())
        .map_err(|error| format!("Could not start audio playback: {error}"))?;
    while !stopping.load(Ordering::Acquire) {
        match status.load(Ordering::Acquire) {
            ENDED => break,
            FAILED => return Err("Windows could not decode or play this audio format".into()),
            _ => thread::park(),
        }
    }
    Ok(())
}

fn audio_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        let length = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
        return (length >= 4 && length.checked_add(8)? <= bytes.len()).then_some("audio/wav");
    }
    if bytes.starts_with(b"fLaC\0\0\0\x22") && bytes.len() >= 42 {
        return Some("audio/flac");
    }
    if bytes.starts_with(b"OggS\0") {
        let segments = *bytes.get(26)? as usize;
        let packet = bytes.get(27 + segments..)?;
        if packet.starts_with(b"OpusHead") || packet.starts_with(b"\x01vorbis") {
            return Some("audio/ogg");
        }
        return None;
    }
    if bytes.starts_with(b"ID3") {
        let length = bytes.get(6..10)?.iter().try_fold(0usize, |size, byte| {
            (*byte < 128).then_some((size << 7) | *byte as usize)
        })?;
        return (length.checked_add(10)? < bytes.len()).then_some("audio/mpeg");
    }
    if bytes.len() >= 7 && bytes[0] == 0xff {
        let marker = bytes[1];
        if marker & 0xf6 == 0xf0 && (bytes[2] >> 2) & 0xf != 0xf {
            return Some("audio/aac");
        }
        let bitrate = bytes[2] >> 4;
        let frequency = (bytes[2] >> 2) & 0b11;
        if marker & 0xe0 == 0xe0
            && marker & 0x18 != 0x08
            && marker & 0x06 != 0
            && !matches!(bitrate, 0 | 15)
            && frequency != 0b11
        {
            return Some("audio/mpeg");
        }
    }
    None
}
