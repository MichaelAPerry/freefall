//! Push to talk: the default microphone through WASAPI, converted by Windows
//! to what the brain takes (PCM16, 24 kHz, mono), handed on in 100 ms chunks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

pub const RATE: u32 = 24_000;
/// 100 ms of PCM16 mono at 24 kHz.
pub const CHUNK_BYTES: usize = (RATE as usize / 10) * 2;

pub struct Recorder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<usize, String>>>,
}

impl Recorder {
    /// Stop and flush; the number of bytes recorded.
    pub fn finish(mut self) -> Result<usize, String> {
        self.stop.store(true, Ordering::SeqCst);
        match self.thread.take() {
            Some(t) => t.join().map_err(|_| "the microphone thread failed".to_string())?,
            None => Ok(0),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Collects samples and hands them on in whole chunks.
pub struct Chunker<F: FnMut(Vec<u8>)> {
    buf: Vec<u8>,
    sink: F,
    pub total: usize,
}

impl<F: FnMut(Vec<u8>)> Chunker<F> {
    pub fn new(sink: F) -> Self {
        Chunker {
            buf: Vec::with_capacity(CHUNK_BYTES * 2),
            sink,
            total: 0,
        }
    }
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        self.total += bytes.len();
        while self.buf.len() >= CHUNK_BYTES {
            let rest = self.buf.split_off(CHUNK_BYTES);
            (self.sink)(std::mem::replace(&mut self.buf, rest));
        }
    }
    pub fn flush(&mut self) {
        if !self.buf.is_empty() {
            (self.sink)(std::mem::take(&mut self.buf));
        }
    }
}

/// Start recording on its own thread; `sink` gets each chunk.
pub fn start(sink: impl FnMut(Vec<u8>) + Send + 'static) -> Result<Recorder, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("freefall-microphone".into())
        .spawn(move || capture(flag, sink, ready_tx))
        .map_err(|e| e.to_string())?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(Recorder {
            stop,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => Err(thread
            .join()
            .map_err(|_| "the microphone thread failed".to_string())?
            .err()
            .unwrap_or_else(|| "the microphone did not start".into())),
    }
}

#[cfg(not(windows))]
fn capture(
    _stop: Arc<AtomicBool>,
    _sink: impl FnMut(Vec<u8>),
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<usize, String> {
    let _ = ready.send(Err("the microphone works on Windows only".into()));
    Ok(0)
}

#[cfg(windows)]
fn capture(
    stop: Arc<AtomicBool>,
    sink: impl FnMut(Vec<u8>),
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<usize, String> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;

    let fail = |e: windows::core::Error, what: &str| format!("microphone ({what}): {e}");
    // SAFETY: COM objects created and used on this thread only; every buffer
    // pointer comes from GetBuffer and is read before ReleaseBuffer.
    let opened = unsafe {
        (|| -> Result<(IAudioClient, IAudioCaptureClient), String> {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|e| fail(e, "COM"))?;
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| fail(e, "devices"))?;
            let device = devices
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .map_err(|e| fail(e, "no default microphone"))?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| fail(e, "open"))?;
            let format = WAVEFORMATEX {
                wFormatTag: 1, // WAVE_FORMAT_PCM
                nChannels: 1,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    2_000_000, // 200 ms buffer, in 100 ns units
                    0,
                    &format,
                    None,
                )
                .map_err(|e| fail(e, "format"))?;
            let cap: IAudioCaptureClient = client.GetService().map_err(|e| fail(e, "capture"))?;
            client.Start().map_err(|e| fail(e, "start"))?;
            Ok((client, cap))
        })()
    };
    let (client, cap) = match opened {
        Ok(v) => {
            let _ = ready.send(Ok(()));
            v
        }
        Err(e) => {
            let _ = ready.send(Err(e.clone()));
            return Err(e);
        }
    };
    let mut out = Chunker::new(sink);
    let mut result = Ok(());
    while !stop.load(Ordering::SeqCst) && result.is_ok() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        result = unsafe { drain(&cap, &mut out) };
    }
    if result.is_ok() {
        result = unsafe { drain(&cap, &mut out) };
    }
    unsafe {
        let _ = client.Stop();
    }
    out.flush();
    result.map(|()| out.total)
}

/// Copy every packet that is ready.
#[cfg(windows)]
unsafe fn drain<F: FnMut(Vec<u8>)>(
    cap: &windows::Win32::Media::Audio::IAudioCaptureClient,
    out: &mut Chunker<F>,
) -> Result<(), String> {
    use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;
    unsafe {
        loop {
            let n = cap.GetNextPacketSize().map_err(|e| format!("microphone: {e}"))?;
            if n == 0 {
                return Ok(());
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                .map_err(|e| format!("microphone: {e}"))?;
            let bytes = frames as usize * 2;
            if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                out.push(&vec![0u8; bytes]);
            } else {
                out.push(std::slice::from_raw_parts(data, bytes));
            }
            cap.ReleaseBuffer(frames).map_err(|e| format!("microphone: {e}"))?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_goes_out_in_whole_100_ms_chunks_then_the_rest() {
        let mut got = Vec::new();
        {
            let mut c = Chunker::new(|b: Vec<u8>| got.push(b.len()));
            c.push(&vec![0; CHUNK_BYTES - 10]);
            c.push(&[0; 30]);
            c.push(&vec![0; CHUNK_BYTES]);
            c.flush();
            assert_eq!(c.total, 2 * CHUNK_BYTES + 20);
        }
        assert_eq!(got, [CHUNK_BYTES, CHUNK_BYTES, 20]);
        assert_eq!(CHUNK_BYTES, 4800);
    }
}
