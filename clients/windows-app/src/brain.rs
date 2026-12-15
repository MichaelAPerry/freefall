//! The brain: use one already listening on the loopback port, or start
//! `freefall serve` inside WSL, where Codex is signed in. The WSL process
//! reads its stdin and stops the brain when that closes, so the brain never
//! outlives the app (WSL forwards the loopback port to Windows).

use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::settings::Brain;

pub struct BrainProcess {
    child: Option<Child>,
}

impl Drop for BrainProcess {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            drop(c.stdin.take()); // the WSL side stops the brain
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub fn listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// The bash script run inside WSL. Quoted for `bash -lc`.
pub fn wsl_script(b: &Brain) -> String {
    let arg = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    format!(
        "{path}; mkdir -p ~/ff-runs/app; {freefall} serve --host 127.0.0.1 --port {port} --provider {provider} --stt {stt} \
         --decider local --runs-dir ~/ff-runs/app >> ~/ff-runs/app/brain.log 2>&1 & P=$!; cat > /dev/null; kill $P",
        // ~ must expand, so the command itself is not quoted; it comes from the user's own settings file.
        path = crate::setup::WSL_PATH,
        freefall = b.wsl_freefall,
        port = b.port,
        provider = arg(&b.provider),
        stt = arg(&b.stt),
    )
}

/// A brain that is listening, started in WSL if needed. Waits up to `wait`.
impl BrainProcess {
    /// This app started the brain (and so may restart it).
    pub fn started_here(&self) -> bool {
        self.child.is_some()
    }
}

/// Wait up to `wait` for nothing to listen on `port`.
pub fn wait_free(port: u16, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    while listening(port) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

pub fn ensure(b: &Brain, wait: Duration) -> Result<BrainProcess, String> {
    if listening(b.port) {
        return Ok(BrainProcess { child: None });
    }
    if !b.start_in_wsl {
        return Err(format!("no brain is listening on port {}", b.port));
    }
    let mut cmd = Command::new("wsl.exe");
    cmd.args(["-e", "bash", "-lc", &wsl_script(b)])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("cannot start WSL: {e}"))?;
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if listening(b.port) {
            return Ok(BrainProcess { child: Some(child) });
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "the brain in WSL exited ({status}); see ~/ff-runs/app/brain.log in WSL"
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = child.kill();
    Err("the brain in WSL did not start in time; see ~/ff-runs/app/brain.log in WSL".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_quotes_the_specs_and_stops_with_stdin() {
        let b = Brain {
            provider: "ollama:it's".into(),
            ..Default::default()
        };
        let s = wsl_script(&b);
        assert!(s.contains("--provider 'ollama:it'\\''s'"), "{s}");
        assert!(s.contains("--stt 'parakeet:v3'"), "{s}");
        assert!(s.contains("--host 127.0.0.1 --port 8765"), "{s}");
        assert!(s.ends_with("cat > /dev/null; kill $P"), "{s}");
    }
}
