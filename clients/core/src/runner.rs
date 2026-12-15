//! The command line both client binaries share.
//!
//! ```text
//! freefall-windows [--fake] [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
//!                  [--mode dry-run|background|guide] [--private NAME] [--seconds N]
//!                  [--tts system|off]
//! ```
//!
//! Dry-run is the default. `--fake` uses the fake backends (fixture frame,
//! scripted accessibility tree, input recorder). It stays silent unless
//! explicitly given `--tts system`. A headless client denies every confirmation.

use std::time::{Duration, Instant};

use crate::backend::{Backends, Speech};
use crate::fakes;
use crate::privacy::{CaptureScope, TargetBinding};
use crate::protocol::{BrainEvent, DEFAULT_BRAIN_URL, Mode};
use crate::safety::{UserEvent, UserEventKind};
use crate::session::{Client, ClientConfig, UserMonitor};
use crate::transport::{Transport, WsTransport};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tts {
    System,
    Off,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub brain: String,
    pub text: Option<String>,
    pub mode: Mode,
    pub private: Option<String>,
    pub fake: bool,
    pub seconds: u64,
    pub tts: Option<Tts>,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        brain: DEFAULT_BRAIN_URL.into(),
        text: None,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: 30,
        tts: None,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--brain" => a.brain = value()?,
            "--text" => a.text = Some(value()?),
            "--mode" => a.mode = Mode::parse(&value()?).ok_or("mode is dry-run, background, guide or drive")?,
            "--private" => a.private = Some(value()?),
            "--seconds" => a.seconds = value()?.parse().map_err(|_| "seconds must be a number")?,
            "--fake" => a.fake = true,
            "--tts" => {
                a.tts = Some(match value()?.as_str() {
                    "system" => Tts::System,
                    "off" => Tts::Off,
                    _ => return Err("tts is system or off".into()),
                });
            }
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    // TODO(drive): drive stays refused until (1) a consent flow exists and
    // (2) the drive fixes from the #55 review have run on a real Windows
    // desktop: held keys left out of the modifier guard and released on Esc
    // twice, takeover, a cut-short SendInput and exit (plan::Held,
    // Input::release_all, Client's Drop); takeover firing while a batch runs
    // (Client::poll_user before every command); drive points and keys
    // refused outside the target in Private mode (keys::require_on_target).
    // All are built and tested with fakes; none has run on Windows yet.
    if a.mode == Mode::Drive {
        return Err("drive mode needs the app's consent flow, which this headless client does not have".into());
    }
    if a.text.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err("--text needs a non-empty request".into());
    }
    Ok(a)
}

pub const USAGE: &str = "usage: [--fake] [--brain URL] [--text TEXT] [--mode dry-run|background|guide] [--private NAME] [--seconds N] [--tts system|off]";

/// The fake app instance `--private` binds to in fake runs.
pub const FAKE_TARGET: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};

impl Args {
    fn system_speech(&self) -> bool {
        self.tts == Some(Tts::System) || (!self.fake && self.tts.is_none())
    }
}

/// Feed distinct down edges into the existing one-second kill switch.
fn escapes(c: &mut Client<impl Transport>, presses: usize) -> Result<(), String> {
    for _ in 0..presses {
        c.on_user_event(UserEvent {
            kind: UserEventKind::KeyDown { escape: true },
            tag: 0,
            t: c.now(),
        })?;
        if c.stopped() {
            break;
        }
    }
    Ok(())
}

const TASK_TIMEOUT: &str = "timed out before the task ended";

/// The binaries' exit code for a run: 0 when the task finished (or there was
/// no task, only a connection check), 1 with the reason on stderr otherwise.
/// Lines already went to stdout, so a failed task still shows its results.
pub fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn main(client_name: &str, real: fn() -> Result<Backends, String>) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let backends = if a.fake {
        fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0
    } else {
        match real() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    };
    exit_code(run_with_output(client_name, &a, backends, RunHooks::fake(), |line| {
        println!("{line}")
    }))
}

/// What an OS binary adds to [`run`]: the real Private-mode target and the
/// user-input monitor (low-level hooks on Windows).
pub struct RunHooks {
    /// The app instance `--private NAME` binds to.
    pub target: TargetBinding,
    /// User input from the OS monitor. The session owns it and polls it
    /// between brain messages and before every command (Esc twice stops
    /// everything, other input takes over).
    pub user_events: UserMonitor,
}

impl RunHooks {
    /// The hooks of a `--fake` run: the fake target and no user input.
    pub fn fake() -> Self {
        RunHooks {
            target: FAKE_TARGET,
            user_events: Box::new(Vec::new),
        }
    }
}

/// Connect, send one request, answer the brain until the task ends or time is up.
/// A timeout or a task the brain stopped is an error; its lines are dropped
/// (the binaries use [`run_with_output`], which prints them first).
pub fn run(client_name: &str, a: &Args, backends: Backends) -> Result<Vec<String>, String> {
    run_with(client_name, a, backends, RunHooks::fake())
}

/// [`run`] with a real target and a user-input monitor.
pub fn run_with(client_name: &str, a: &Args, backends: Backends, hooks: RunHooks) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    run_with_output(client_name, a, backends, hooks, |line| lines.push(line))?;
    Ok(lines)
}

/// [`run_with`] that hands each line to `output` as it comes, so command
/// results and replies stay visible even when the task fails.
pub fn run_with_output(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    output: impl FnMut(String),
) -> Result<(), String> {
    run_with_speech(client_name, a, backends, hooks, || None, |_| 0, output)
}

/// Run with optional local speech. Platforms with a user monitor already
/// get Escape through RunHooks. The extra poll is for fake playback only.
pub fn run_with_speech(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    system_speech: impl FnOnce() -> Option<Box<dyn Speech>>,
    mut poll_escape: impl FnMut(bool) -> usize,
    mut output: impl FnMut(String),
) -> Result<(), String> {
    // Don't submit a task the client would abandon at once.
    if a.text.is_some() && a.seconds == 0 {
        return Err(TASK_TIMEOUT.into());
    }
    let mut cfg = ClientConfig::new(client_name);
    cfg.mode = a.mode;
    if let Some(name) = &a.private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: hooks.target,
            name: name.clone(),
        };
    }
    let speech = (a.text.is_some() && a.system_speech()).then(system_speech).flatten();
    let console = a.fake && speech.is_some();
    let mut presses = |playing| if console { poll_escape(playing) } else { 0 };
    let t = WsTransport::connect(&a.brain, Duration::from_secs(5))?;
    let mut c = Client::new(cfg, t, backends).with_speech(speech);
    c.set_user_monitor(hooks.user_events);
    let created = c.start(Duration::from_secs(5))?;
    output(format!("session {} with {}", created.session, created.brain));
    c.capture_once()?;
    let outcome = match &a.text {
        None => Ok(()), // a connection check
        Some(text) => {
            c.send_text(text)?;
            let start = Instant::now();
            wait_for_task(
                &mut c,
                text,
                Duration::from_secs(a.seconds),
                || start.elapsed(),
                &mut presses,
            )
        }
    };
    // Exit: let go of anything the agent still holds (the Drop does it too,
    // for error paths; this one reports what was released).
    let released = c.release_input();
    for r in &c.results {
        output(format!(
            "{} ok={} {}",
            r.cmd_id,
            r.ok,
            r.error.as_deref().unwrap_or_default()
        ));
    }
    for s in &c.said {
        output(format!("say: {s}"));
    }
    if outcome.is_ok() && !c.stopped() {
        finish_playback(&mut c, &mut presses);
    }
    if c.stopped() {
        output("stopped: Esc pressed twice".into());
    }
    if !released.is_empty() {
        output(format!("released: {}", released.join(", ")));
    }
    outcome
}

/// Keep both phases responsive to the same stop request.
fn poll_controls(
    c: &mut Client<impl Transport>,
    presses: &mut impl FnMut(bool) -> usize,
    playing: bool,
) -> Result<(), String> {
    c.poll_user()?;
    if !c.stopped() {
        escapes(c, presses(playing))?;
    }
    Ok(())
}

/// Give the last reply time to finish after the results are visible.
/// A stalled audio device must not keep a one-shot CLI alive forever.
fn finish_playback(c: &mut Client<impl Transport>, presses: &mut impl FnMut(bool) -> usize) {
    let started = Instant::now();
    while c.speaking() && started.elapsed() < Duration::from_secs(120) {
        if poll_controls(c, presses, true).is_err() || c.stopped() || c.poll_speech(Duration::from_millis(10)).is_err()
        {
            break;
        }
    }
}

/// Answer the brain until the task ends. `Ok` when it is done or the user
/// pressed Esc twice (their own stop, reported as a line); an error when the
/// brain stopped it or `budget` ran out. Polls take the remaining budget, so a
/// huge `--seconds` never overflows an `Instant`.
fn wait_for_task<T: Transport>(
    c: &mut Client<T>,
    request: &str,
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
    presses: &mut impl FnMut(bool) -> usize,
) -> Result<(), String> {
    let mut last_frame = Duration::ZERO;
    loop {
        let remaining = budget.saturating_sub(elapsed());
        if remaining.is_zero() {
            break;
        }
        let playing = c.speaking();
        poll_controls(c, presses, playing)?;
        if c.stopped() {
            return Ok(());
        }
        let poll = Duration::from_millis(if playing { 10 } else { 100 });
        let event = c.pump(remaining.min(poll))?;
        if c.stopped() {
            return Ok(()); // Esc twice while a batch ran
        }
        if let Some(BrainEvent::TaskUpdated(t)) = event
            && c.current_task(&t, Some(request))
        {
            match t.state.as_str() {
                "done" => return Ok(()),
                "stopped" => return Err("task stopped".into()),
                _ => {}
            }
        }
        // A read can cross both the refresh interval and the task timeout.
        let now = elapsed();
        if now >= budget {
            break;
        }
        if now.saturating_sub(last_frame) >= Duration::from_secs(1) {
            c.capture_once()?;
            last_frame = elapsed();
        }
    }
    Err(TASK_TIMEOUT.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn refresh_only_while_the_task_is_pending() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let check = |states: &[&str], seconds, expected, frames| {
            let (transport, mut brain) = mem_pair();
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut c = Client::new(cfg, transport, backends);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            c.capture_once().unwrap();
            for (i, state) in states.iter().enumerate() {
                let task = json!({"task_id": 1, "state": state, "title": "test"});
                brain
                    .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, i as u64 + 2, &task))
                    .unwrap();
            }
            // The first read reaches the one-second refresh boundary.
            let budget = Duration::from_secs(seconds);
            let mut clock = [0, 1, 1, 1].into_iter().map(Duration::from_secs);
            let outcome = wait_for_task(&mut c, "test", budget, || clock.next().unwrap_or(budget), &mut |_| 0);
            assert_eq!(outcome, expected);
            assert_eq!(*h.grabs.borrow(), frames);
            assert_eq!(h.ax_reads.borrow().len(), frames as usize);
        };
        check(&["done"], u64::MAX, Ok(()), 1);
        check(&["stopped"], 2, Err("task stopped".into()), 1);
        check(&["active"], 1, Err(TASK_TIMEOUT.into()), 1);
        check(&["active", "done"], 2, Ok(()), 2);
    }

    #[test]
    fn two_buffered_presses_stop_the_client_in_one_poll() {
        let (client, _brain) = crate::transport::mem_pair();
        let mut c = Client::new(ClientConfig::new("test"), client, fakes::backends(None).0);
        escapes(&mut c, 2).unwrap();
        assert!(c.stopped());
    }

    #[test]
    fn old_task_updates_cannot_finish_a_new_request() {
        let (client, mut brain) = crate::transport::mem_pair();
        let mut c = Client::new(ClientConfig::new("test"), client, fakes::backends(None).0);
        c.send_text("next").unwrap();
        for (id, state, current) in [
            (1, "done", false),
            (2, "active", true),
            (1, "stopped", false),
            (2, "done", true),
        ] {
            brain
                .send_text(format!(
                    r#"{{"type":"task.updated","ts":0,"data":{{"task_id":{id},"title":"t","state":"{state}"}}}}"#
                ))
                .unwrap();
            let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::ZERO).unwrap() else {
                panic!("missing task update");
            };
            assert_eq!(c.current_task(&t, Some("next")), current);
        }
    }

    #[test]
    fn final_playback_accepts_a_stop_but_no_more_commands() {
        use crate::fakes::SpeechCall::{Speak, Stop};
        let (client, mut brain) = crate::transport::mem_pair();
        let voice = fakes::FakeSpeech::default();
        let calls = voice.calls.clone();
        let mut c =
            Client::new(ClientConfig::new("test"), client, fakes::backends(None).0).with_speech(Some(Box::new(voice)));
        for message in [
            r#"{"type":"say","ts":0,"data":{"text":"last"}}"#,
            r#"{"type":"task.updated","ts":1,"data":{"task_id":1,"title":"t","state":"done"}}"#,
            r#"{"type":"computer.commands","ts":2,"data":{"cmds":[{"cmd_id":"c","line":"say 1"}]}}"#,
            r#"{"type":"task.updated","ts":3,"data":{"task_id":1,"title":"t","state":"stopped"}}"#,
        ] {
            brain.send_text(message.into()).unwrap();
        }
        c.pump(Duration::ZERO).unwrap();
        c.pump(Duration::ZERO).unwrap();
        assert_eq!(*calls.borrow(), [Speak("last".into())]);
        c.poll_speech(Duration::ZERO).unwrap();
        assert!(c.results.is_empty());
        c.poll_speech(Duration::ZERO).unwrap();
        assert_eq!(*calls.borrow(), [Speak("last".into()), Stop]);
    }

    #[test]
    fn speech_is_local_by_default_and_fake_runs_stay_silent() {
        assert!(parse_args(&[]).unwrap().system_speech());
        assert!(!parse_args(&s(&["--fake"])).unwrap().system_speech());
        assert!(!parse_args(&s(&["--tts", "off"])).unwrap().system_speech());
        assert!(parse_args(&s(&["--fake", "--tts", "system"])).unwrap().system_speech());
        assert!(parse_args(&s(&["--tts"])).is_err());
        assert!(parse_args(&s(&["--tts", "cloud"])).is_err());
    }

    #[test]
    fn dry_run_is_the_default_and_drive_is_refused() {
        let a = parse_args(&s(&["--fake", "--text", "hi"])).unwrap();
        assert_eq!(
            (a.mode, a.fake, a.brain.as_str()),
            (Mode::DryRun, true, DEFAULT_BRAIN_URL)
        );
        assert!(parse_args(&s(&["--text", "  "])).is_err());
        assert!(parse_args(&s(&["--mode", "drive"])).is_err());
        assert!(parse_args(&s(&["--mode"])).is_err());
        assert!(parse_args(&s(&["--bogus"])).is_err());
        assert_eq!(
            parse_args(&s(&["--mode", "background", "--private", "FixtureApp"]))
                .unwrap()
                .private
                .as_deref(),
            Some("FixtureApp")
        );
    }
}
