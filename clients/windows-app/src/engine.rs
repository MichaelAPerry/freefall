//! The session thread. It owns the brain connection, the Windows backends,
//! the input hooks and the voice, all of which stay on one thread. The UI
//! sends it requests; it reports back with short events.

use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use freefall_client_core::Client;
use freefall_client_core::ClientConfig;
use freefall_client_core::privacy::CaptureScope;
use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::transport::WsTransport;

use crate::brain::{self, BrainProcess};
use crate::settings::{self, Settings};

pub enum ToEngine {
    /// (Re)build the session with these settings.
    Connect(Settings),
    /// Stop sharing: close the session and stay idle.
    Disconnect,
    Task(String),
    Audio(Vec<u8>),
    AudioEnd,
    /// The Stop button: end the task at once (held keys are let go).
    Stop,
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FromEngine {
    /// The backends are up (process DPI awareness is set): the UI may start.
    Ready,
    /// One short line for the bar.
    Status(String),
    /// A request is running (true) or finished (false).
    Busy(bool),
    Confirm {
        id: String,
        summary: String,
        seconds: u64,
    },
    ConfirmDone,
    /// The session is connected (true) or not.
    Connected(bool),
    /// Freefall is about to act (or, in dry run, would act) at this global
    /// point: the line, e.g. `click 640 360`.
    Action {
        x: f64,
        y: f64,
        line: String,
    },
}

pub type Notify = std::sync::Arc<dyn Fn(FromEngine) + Send + Sync>;

/// The answers to confirmations, from the UI: (confirm_id, approved).
pub type Answers = Receiver<(String, bool)>;

pub fn run(rx: Receiver<ToEngine>, answers: Answers, notify: Notify) {
    if let Err(e) = freefall_windows::win::init() {
        notify(FromEngine::Status(format!("Windows setup failed: {e}")));
        return;
    }
    let monitor = match freefall_windows::win::monitor::Monitor::start() {
        Ok(m) => m,
        Err(e) => {
            notify(FromEngine::Ready);
            notify(FromEngine::Status(format!(
                "Esc twice cannot be watched ({e}), so Freefall will not act."
            )));
            return;
        }
    };
    notify(FromEngine::Ready);
    let mut e = Engine {
        notify,
        monitor: Rc::new(monitor),
        answers,
        asking: None,
        tasks: Default::default(),
        said: None,
        settings: None,
        brain: None,
        brain_cfg: None,
        client: None,
        want: false,
        retry_at: Instant::now(),
        busy: false,
        last_frame: Instant::now(),
        seen: Seen::default(),
    };
    e.main(rx);
}

#[derive(Default)]
struct Seen {
    labels: usize,
    results: usize,
    log: usize,
}

struct Engine {
    notify: Notify,
    monitor: Rc<freefall_windows::win::monitor::Monitor>,
    answers: Answers,
    /// The confirmation shown in the bar, and when it is denied unanswered.
    asking: Option<(String, Instant)>,
    /// The latest state of each task the brain reported, by task id.
    tasks: std::collections::HashMap<String, String>,
    /// What the brain last said during the current request: a question or
    /// an answer is shown in place of a bare "Done".
    said: Option<String>,
    settings: Option<Settings>,
    brain: Option<BrainProcess>,
    /// The settings the running brain was started with.
    brain_cfg: Option<settings::Brain>,
    client: Option<Client<WsTransport>>,
    /// The user wants a session (consent given, not disconnected).
    want: bool,
    retry_at: Instant,
    busy: bool,
    last_frame: Instant,
    seen: Seen,
}

impl Engine {
    fn main(&mut self, rx: Receiver<ToEngine>) {
        loop {
            // Requests from the UI.
            let msg = if self.client.is_some() {
                match rx.try_recv() {
                    Ok(m) => Some(m),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };
            if let Some(m) = msg {
                if !self.request(m) {
                    return;
                }
                continue;
            }
            if self.client.is_none() {
                if self.want && Instant::now() >= self.retry_at {
                    self.connect();
                }
                continue;
            }
            self.step();
        }
    }

    /// Handle one request; false to quit.
    fn request(&mut self, m: ToEngine) -> bool {
        match m {
            ToEngine::Connect(s) => {
                self.close("");
                self.settings = Some(s);
                self.want = true;
                self.retry_at = Instant::now();
            }
            ToEngine::Disconnect => {
                self.want = false;
                self.close("Not sharing anything.");
                self.brain = None;
            }
            ToEngine::Task(text) => {
                self.said = None;
                self.with_client(|c| {
                    c.capture_once()?;
                    c.send_text(&text)
                })
            }
            ToEngine::Audio(pcm) => self.with_client(|c| c.send_audio(&pcm)),
            ToEngine::AudioEnd => {
                self.said = None;
                self.with_client(|c| {
                    c.capture_once()?;
                    c.end_audio()
                })
            }
            ToEngine::Stop => {
                if self.client.is_some() {
                    self.close("Stopped.");
                    self.retry_at = Instant::now();
                }
            }
            ToEngine::Quit => {
                self.close("");
                self.brain = None;
                return false;
            }
        }
        true
    }

    fn with_client(&mut self, f: impl FnOnce(&mut Client<WsTransport>) -> Result<(), String>) {
        let Some(c) = self.client.as_mut() else {
            (self.notify)(FromEngine::Status("Not connected to the brain yet.".into()));
            return;
        };
        match f(c) {
            Ok(()) => {
                self.set_busy(true);
                self.last_frame = Instant::now();
            }
            Err(e) => self.close(&format!("Lost the session: {e}")),
        }
    }

    fn set_busy(&mut self, busy: bool) {
        if self.busy != busy {
            self.busy = busy;
            (self.notify)(FromEngine::Busy(busy));
        }
    }

    /// End the session (dropping the client lets go of anything held).
    fn close(&mut self, why: &str) {
        if self.client.take().is_some() {
            (self.notify)(FromEngine::Connected(false));
        }
        if self.asking.take().is_some() {
            (self.notify)(FromEngine::ConfirmDone);
        }
        self.set_busy(false);
        self.seen = Seen::default();
        self.tasks.clear();
        if !why.is_empty() {
            (self.notify)(FromEngine::Status(why.into()));
        }
    }

    fn connect(&mut self) {
        let Some(s) = self.settings.clone() else { return };
        self.retry_at = Instant::now() + Duration::from_secs(5);
        let notify = self.notify.clone();
        // Another model or port: restart the brain this app started.
        if self.brain.is_some() && self.brain_cfg.as_ref() != Some(&s.brain) {
            let ours = self.brain.as_ref().is_some_and(BrainProcess::started_here);
            if ours {
                notify(FromEngine::Status("Restarting the brain for the new model…".into()));
                self.brain = None;
                if !brain::wait_free(s.brain.port, Duration::from_secs(10)) {
                    notify(FromEngine::Status("The old brain did not stop.".into()));
                    return;
                }
            } else {
                notify(FromEngine::Status(format!(
                    "A brain you started is on port {}: restart it with --provider {} to change the model.",
                    s.brain.port, s.brain.provider
                )));
                self.brain_cfg = Some(s.brain.clone());
            }
        }
        if self.brain.is_none() || !brain::listening(s.brain.port) {
            if s.brain.start_in_wsl && !brain::listening(s.brain.port) {
                if let Err(e) = first_run(&s.brain, &*notify) {
                    notify(FromEngine::Status(e));
                    self.retry_at = Instant::now() + Duration::from_secs(60);
                    return;
                }
            }
            notify(FromEngine::Status("Starting the brain…".into()));
            match brain::ensure(&s.brain, Duration::from_secs(60)) {
                Ok(b) => {
                    self.brain = Some(b);
                    self.brain_cfg = Some(s.brain.clone());
                }
                Err(e) => {
                    notify(FromEngine::Status(e));
                    return;
                }
            }
        }
        let target = match &s.private_app {
            Some(app) => match freefall_windows::win::find_target(app) {
                Ok(t) => Some(t),
                Err(e) => {
                    notify(FromEngine::Status(format!("{app}: {e}")));
                    return;
                }
            },
            None => None,
        };
        let backends = match freefall_windows::win::backends(target) {
            Ok(b) => b,
            Err(e) => {
                notify(FromEngine::Status(format!("Windows backends: {e}")));
                return;
            }
        };
        let mut cfg = ClientConfig::new(freefall_windows::CLIENT_NAME);
        cfg.mode = Mode::parse(s.effective_mode()).unwrap_or(Mode::DryRun);
        cfg.drive_consent = s.drive_consent;
        if let (Some(binding), Some(app)) = (target, &s.private_app) {
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding,
                name: app.clone(),
            };
        }
        let t = match WsTransport::connect(&s.brain.url(), Duration::from_secs(5)) {
            Ok(t) => t,
            Err(e) => {
                notify(FromEngine::Status(format!("Cannot reach the brain: {e}")));
                return;
            }
        };
        let mut c = Client::new(cfg, t, backends).with_speech(freefall_windows::speech::system());
        cfg_ask(&mut c);
        let tell = notify.clone();
        c.set_action_observer(Box::new(move |line, point| {
            if let Some((x, y)) = point {
                tell(FromEngine::Action {
                    x,
                    y,
                    line: line.to_string(),
                });
            }
        }));
        let monitor = self.monitor.clone();
        c.set_user_monitor(Box::new(move || monitor.drain()));
        if let Err(e) = c.start(Duration::from_secs(10)) {
            notify(FromEngine::Status(format!("The brain did not answer: {e}")));
            return;
        }
        self.client = Some(c);
        self.seen = Seen::default();
        notify(FromEngine::Connected(true));
        let what = match &s.private_app {
            Some(app) => format!("only {app}"),
            None => "the whole screen".into(),
        };
        notify(FromEngine::Status(format!(
            "Ready. {} mode, sharing {what} when you ask.",
            settings::mode_label(s.effective_mode())
        )));
    }

    /// Show the oldest pending confirmation, pass on the user's answers, and
    /// deny it when its countdown runs out. Esc twice is handled by the
    /// client: it denies what is pending and stops the session.
    fn confirms(&mut self) -> Result<(), String> {
        let Some(c) = self.client.as_mut() else { return Ok(()) };
        while let Ok((id, ok)) = self.answers.try_recv() {
            c.answer_confirm(&id, ok)?;
            if self.asking.as_ref().is_some_and(|(a, _)| *a == id) {
                self.asking = None;
            }
        }
        if let Some((id, deadline)) = &self.asking
            && Instant::now() >= *deadline
        {
            c.answer_confirm(id, false)?;
            self.asking = None;
            (self.notify)(FromEngine::ConfirmDone);
        }
        if self.asking.is_none()
            && let Some(r) = c.pending_confirm()
        {
            let seconds = r.countdown_s.clamp(1.0, 120.0);
            let deadline = Instant::now() + Duration::from_secs_f64((seconds - 0.5).max(0.5));
            self.asking = Some((r.confirm_id.clone(), deadline));
            (self.notify)(FromEngine::Confirm {
                id: r.confirm_id.clone(),
                summary: r.summary.clone(),
                seconds: seconds as u64,
            });
        }
        Ok(())
    }

    /// One turn of the session loop: user input, brain events, frames.
    fn step(&mut self) {
        let Some(c) = self.client.as_mut() else { return };
        let polled = c.poll_user();
        let event = match polled.and_then(|_| {
            if c.stopped() {
                Ok(None)
            } else {
                c.pump(Duration::from_millis(100))
            }
        }) {
            Ok(ev) => ev,
            Err(e) => {
                self.close(&format!("Lost the session: {e}"));
                self.retry_at = Instant::now() + Duration::from_secs(2);
                return;
            }
        };
        if c.stopped() {
            self.close("Stopped: Esc pressed twice.");
            self.retry_at = Instant::now();
            return;
        }
        if let Err(e) = self.confirms() {
            self.close(&format!("Lost the session: {e}"));
            self.retry_at = Instant::now() + Duration::from_secs(2);
            return;
        }
        let Some(c) = self.client.as_mut() else { return };
        // What happened, newest first.
        let mut line = None;
        if c.labels.len() > self.seen.labels {
            // "Listening" is the brain's idle label; the bar already says it is ready.
            line = c.labels.last().filter(|l| l.as_str() != "Listening").cloned();
            self.seen.labels = c.labels.len();
        }
        if c.results.len() > self.seen.results {
            if let Some(r) = c.results[self.seen.results..].iter().rev().find(|r| !r.ok) {
                line = Some(format!("Not done: {}", r.error.as_deref().unwrap_or("refused")));
            }
            self.seen.results = c.results.len();
        }
        if c.log.len() > self.seen.log {
            for l in &c.log[self.seen.log..] {
                if let Some(rest) = l.strip_prefix("brain error ") {
                    line = Some(rest.to_string());
                }
            }
            self.seen.log = c.log.len();
        }
        // The brain republishes every task on each change: a task counts as
        // finished when its own state turns done or stopped, and the session
        // is idle when no task is still queued or active.
        if let Some(BrainEvent::Say(say)) = &event {
            self.said = Some(say.text.clone());
            line = Some(say.text.clone());
        }
        let mut finished = None;
        if let Some(BrainEvent::TaskUpdated(t)) = &event {
            let before = self.tasks.insert(t.task_id.to_string(), t.state.clone());
            if before.as_deref() != Some(t.state.as_str()) {
                match t.state.as_str() {
                    "done" => {
                        finished = Some(match self.said.take() {
                            Some(said) => said,
                            None => format!("Done: {}", t.title),
                        })
                    }
                    "stopped" => finished = Some(format!("Not done: {}", t.title)),
                    _ => {}
                }
            }
        }
        let open = self.tasks.values().any(|s| s == "queued" || s == "active");
        if let Some(l) = line {
            (self.notify)(FromEngine::Status(l));
        }
        if let Some(f) = finished {
            if !open {
                self.set_busy(false);
            }
            (self.notify)(FromEngine::Status(f));
        }
        // Frames only while a request runs: idle, nothing is captured.
        if self.busy && self.last_frame.elapsed() >= Duration::from_secs(1) {
            self.last_frame = Instant::now();
            if let Some(c) = self.client.as_mut()
                && let Err(e) = c.capture_once()
            {
                self.close(&format!("Capture stopped: {e}"));
            }
        }
    }
}

/// Confirmations wait in the client until the user answers in the bar
/// (the session keeps running meanwhile, so the brain's keepalive pings
/// are answered).
fn cfg_ask(c: &mut Client<WsTransport>) {
    c.cfg.confirm = ConfirmPolicy::Ask;
}

/// First run in WSL: install the brain if it is missing, and sign Codex in for the
/// ChatGPT provider. Quick checks when everything is already there.
fn first_run(b: &crate::settings::Brain, notify: &dyn Fn(FromEngine)) -> Result<(), String> {
    use crate::setup;
    let missing = !setup::brain_installed(&b.wsl_freefall);
    if missing {
        if !setup::wsl_ready() {
            return Err("Freefall needs WSL with Ubuntu. In PowerShell run: wsl --install, restart Windows, then open Freefall again.".into());
        }
        if b.wsl_freefall != setup::DEFAULT_FREEFALL {
            return Err(format!(
                "No brain at {} in WSL (wsl_freefall in app.json).",
                b.wsl_freefall
            ));
        }
        notify(FromEngine::Status(
            "Setting up Freefall in WSL (first run, a few minutes)…".into(),
        ));
        let stt = setup::safe_model(&b.stt);
        setup::install_brain(stt, &|step| notify(FromEngine::Status(format!("Setup: {step}…"))))?;
    }
    if b.provider.starts_with("chatgpt") && !setup::signed_in() {
        notify(FromEngine::Status(
            "Sign in to ChatGPT in the window that opened.".into(),
        ));
        setup::sign_in()?;
        if !setup::signed_in() {
            return Err("Codex is not signed in with ChatGPT. Choose Model in the tray menu to try again, or pick a local model.".into());
        }
    }
    Ok(())
}
