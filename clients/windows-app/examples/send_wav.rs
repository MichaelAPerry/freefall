//! Send a WAV file to a brain as push-to-talk, as the app does with the
//! microphone, and print what comes back: a check of the voice path
//! without a microphone.
//!
//!     send_wav ws://127.0.0.1:8765/v1/session request.wav
//!
//! The WAV must be PCM16, 24 kHz, mono. Runs in dry-run mode.

#[cfg(windows)]
fn main() {
    use std::time::{Duration, Instant};

    use freefall_client_core::protocol::BrainEvent;
    use freefall_client_core::transport::WsTransport;
    use freefall_client_core::{Client, ClientConfig};

    let args: Vec<String> = std::env::args().collect();
    let (url, path) = match args.as_slice() {
        [_, url, path] => (url.clone(), path.clone()),
        _ => {
            eprintln!("usage: send_wav WS_URL FILE.wav");
            std::process::exit(2);
        }
    };
    let wav = std::fs::read(&path).expect("read the WAV");
    let pcm = pcm16_24k_mono(&wav).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(2);
    });
    freefall_windows::win::init().expect("Windows setup");
    let backends = freefall_windows::win::backends(None).expect("backends");
    let t = WsTransport::connect(&url, Duration::from_secs(5)).expect("connect");
    let mut c = Client::new(ClientConfig::new(freefall_windows::CLIENT_NAME), t, backends);
    c.start(Duration::from_secs(10)).expect("session");
    for chunk in pcm.chunks(4800) {
        c.send_audio(chunk).expect("audio");
    }
    c.capture_once().expect("frame");
    c.end_audio().expect("audio end");
    println!("sent {:.1} s of audio", pcm.len() as f64 / 48_000.0);
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        match c.pump(Duration::from_millis(200)).expect("session") {
            Some(BrainEvent::TaskUpdated(t)) => {
                println!("task {} {}: {}", t.task_id, t.state, t.title);
                if t.state == "done" || t.state == "stopped" {
                    break;
                }
            }
            Some(BrainEvent::Label(l)) => println!("label: {} {}", l.label, l.detail.unwrap_or_default()),
            Some(BrainEvent::Other(kind)) => println!("event: {kind}"),
            Some(other) => println!("{other:?}"),
            None => {}
        }
    }
}

/// The samples of a PCM16 24 kHz mono WAV.
#[cfg(windows)]
fn pcm16_24k_mono(wav: &[u8]) -> Result<Vec<u8>, String> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut at = 12;
    let mut format_ok = false;
    while at + 8 <= wav.len() {
        let id = &wav[at..at + 4];
        let len = u32::from_le_bytes(wav[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &wav[at + 8..(at + 8 + len).min(wav.len())];
        match id {
            b"fmt " if body.len() >= 16 => {
                let u16_at = |i: usize| u16::from_le_bytes([body[i], body[i + 1]]);
                let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
                format_ok = u16_at(0) == 1 && u16_at(2) == 1 && rate == 24_000 && u16_at(14) == 16;
            }
            b"data" => {
                return if format_ok {
                    Ok(body.to_vec())
                } else {
                    Err("needs PCM16, 24 kHz, mono".into())
                };
            }
            _ => {}
        }
        at += 8 + len + (len & 1);
    }
    Err("no data chunk".into())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("send_wav runs on Windows");
    std::process::exit(2);
}
