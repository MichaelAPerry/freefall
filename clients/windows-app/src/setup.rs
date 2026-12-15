//! First run: install the app where Windows keeps per-user programs, and the
//! brain inside WSL, so the release is one download and one double-click.
//!
//! The brain setup runs a bash script in WSL that is safe to run again: it
//! installs uv (Astral's Python manager) if missing, a Python 3.12 virtual
//! environment, Freefall itself from this app's own release tag, the Codex CLI
//! from OpenAI's releases, and the Parakeet speech model. Each step prints a
//! `FFSTEP` line that the bar shows; everything is logged to
//! `~/ff-runs/app/setup.log` in WSL.

/// The fork's tag this app was released from; the brain is installed from the same tag.
pub const RELEASE_TAG: &str = "windows-app-v0.2.0";
const REPO: &str = "https://github.com/MichaelAPerry/freefall";
/// The brain path the setup installs, the settings default.
pub const DEFAULT_FREEFALL: &str = "~/.venvs/freefall-brain/bin/freefall";

/// PATH for every WSL command: uv and the Codex binary go to ~/.local/bin.
pub const WSL_PATH: &str = "export PATH=\"$HOME/.local/bin:$PATH\"";

pub fn brain_source() -> String {
    format!("freefall[local-stt] @ {REPO}/archive/refs/tags/{RELEASE_TAG}.tar.gz")
}

/// The setup script, for `bash -lc`. `stt` is a speech model name, already checked.
pub fn setup_script(stt: Option<&str>) -> String {
    let mut s = format!(
        r#"set -eo pipefail
{WSL_PATH}
mkdir -p ~/ff-runs/app ~/.local/bin
exec > >(tee -a ~/ff-runs/app/setup.log) 2>&1
step() {{ echo "FFSTEP $*"; }}
step Installing uv
command -v uv >/dev/null 2>&1 || curl -LsSf https://astral.sh/uv/install.sh | env UV_NO_MODIFY_PATH=1 sh
step Installing Python 3.12
[ -x ~/.venvs/freefall-brain/bin/python ] || uv venv -q ~/.venvs/freefall-brain --python 3.12
step Installing Freefall
uv pip install -q --python ~/.venvs/freefall-brain/bin/python '{source}'
step Installing Codex
if ! command -v codex >/dev/null 2>&1; then
  arch=$(uname -m); [ "$arch" = aarch64 ] || arch=x86_64
  curl -LsSf "https://github.com/openai/codex/releases/latest/download/codex-$arch-unknown-linux-musl.tar.gz" | tar -xz -C ~/.local/bin
  mv ~/.local/bin/codex-$arch-unknown-linux-musl ~/.local/bin/codex
fi
"#,
        source = brain_source(),
    );
    if let Some(m) = stt {
        s.push_str(&format!(
            "step Downloading the speech model\n~/.venvs/freefall-brain/bin/freefall speech-model install '{m}'\n"
        ));
    }
    s.push_str("step Done\n");
    s
}

/// A speech model name safe to put in the script (the settings file is the user's own,
/// but a typo must not become shell syntax).
pub fn safe_model(stt: &str) -> Option<&str> {
    let ok = !stt.is_empty()
        && stt
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '-' | '_'));
    ok.then_some(stt)
}

/// The text after `FFSTEP`, if this output line is a step.
pub fn step_of(line: &str) -> Option<&str> {
    line.strip_prefix("FFSTEP ").map(str::trim)
}

/// `codex login status` output that means signed in with ChatGPT.
pub fn signed_in_text(out: &str) -> bool {
    out.contains("Logged in using ChatGPT")
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use std::io::{BufRead, BufReader};
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::*;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

    fn wsl(script: &str) -> Command {
        let mut c = Command::new("wsl.exe");
        c.args(["-e", "bash", "-lc", script]).stdin(Stdio::null());
        c.creation_flags(CREATE_NO_WINDOW);
        c
    }

    /// WSL has a Linux distribution that runs.
    pub fn wsl_ready() -> bool {
        wsl("true")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// The brain command exists in WSL. `freefall` is the settings path (a ~ path, unquoted on purpose).
    pub fn brain_installed(freefall: &str) -> bool {
        wsl(&format!("test -x {freefall}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Run the setup script, reporting each step. Err has the last lines of output.
    pub fn install_brain(stt: Option<&str>, progress: &dyn Fn(&str)) -> Result<(), String> {
        let mut child = wsl(&setup_script(stt))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start WSL: {e}"))?;
        let mut tail: Vec<String> = Vec::new();
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                match step_of(&line) {
                    Some(s) => progress(s),
                    None => {
                        tail.push(line);
                        if tail.len() > 3 {
                            tail.remove(0);
                        }
                    }
                }
            }
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "Setup in WSL failed ({}); see ~/ff-runs/app/setup.log in WSL.",
                tail.join(" ").trim()
            ))
        }
    }

    /// Codex in WSL is signed in with ChatGPT.
    pub fn signed_in() -> bool {
        wsl(&format!("{WSL_PATH}; codex login status 2>&1"))
            .output()
            .is_ok_and(|o| signed_in_text(&String::from_utf8_lossy(&o.stdout)))
    }

    /// Open a terminal running `codex login` and wait for it to close.
    pub fn sign_in() -> Result<(), String> {
        let script = format!(
            "{WSL_PATH}; echo 'Freefall: sign in to ChatGPT for Codex. A browser page opens; choose Sign in with ChatGPT.'; \
             codex login; echo; read -rp 'Press Enter to close this window. '"
        );
        let mut c = Command::new("wsl.exe");
        c.args(["-e", "bash", "-lc", &script]);
        c.creation_flags(CREATE_NEW_CONSOLE);
        let status = c.status().map_err(|e| format!("cannot start WSL: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err("Codex sign-in did not finish.".into())
        }
    }

    /// Where this app installs itself: %LOCALAPPDATA%\Programs\Freefall.
    pub fn install_dir() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("Freefall"))
    }

    fn start_menu() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join(r"Microsoft\Windows\Start Menu\Programs"))
    }

    /// A release copy (named Freefall.exe) started from anywhere but its install folder
    /// installs itself and starts the installed copy. Returns true when this process should exit.
    /// Developer builds (freefall-app.exe) and FREEFALL_APP_NO_INSTALL never install.
    pub fn self_install() -> Result<bool, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let named = exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Freefall.exe"));
        if !named || std::env::var_os("FREEFALL_APP_NO_INSTALL").is_some() {
            return Ok(false);
        }
        let Some(dir) = install_dir() else { return Ok(false) };
        let target = dir.join("Freefall.exe");
        if same_file(&exe, &target) {
            return Ok(false);
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        std::fs::copy(&exe, &target).map_err(|e| {
            format!(
                "cannot copy to {} (is Freefall already running? quit it first): {e}",
                target.display()
            )
        })?;
        if let Some(menu) = start_menu() {
            // Best effort: the app works without its shortcut.
            let _ = shortcut(&menu.join("Freefall.lnk"), &target);
        }
        Command::new(&target)
            .env("FREEFALL_APP_INSTALLED", "1")
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", target.display()))?;
        Ok(true)
    }

    fn same_file(a: &Path, b: &Path) -> bool {
        match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }

    /// A Start menu shortcut, through PowerShell's WScript.Shell (no extra COM bindings).
    fn shortcut(lnk: &Path, target: &Path) -> Result<(), String> {
        let q = |p: &Path| p.display().to_string().replace('\'', "''");
        let ps = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{}'; \
             $s.Description='Freefall for Windows'; $s.Save()",
            q(lnk),
            q(target)
        );
        let ok = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success());
        if ok { Ok(()) } else { Err("shortcut not made".into()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_installs_from_this_release_and_reports_steps() {
        let s = setup_script(Some("parakeet:v3"));
        assert!(s.contains("archive/refs/tags/windows-app-v0.2.0.tar.gz"), "{s}");
        assert!(s.contains("freefall speech-model install 'parakeet:v3'"), "{s}");
        assert!(s.starts_with("set -eo pipefail"), "{s}");
        assert!(s.trim_end().ends_with("step Done"), "{s}");
        assert!(!setup_script(None).contains("speech-model"));
        // Steps run again safely: each install is guarded or idempotent.
        assert!(s.contains("command -v uv") && s.contains("[ -x ~/.venvs/freefall-brain/bin/python ]"));
        assert!(s.contains("command -v codex"));
    }

    #[test]
    fn steps_and_sign_in_are_read_from_output() {
        assert_eq!(step_of("FFSTEP Installing uv"), Some("Installing uv"));
        assert_eq!(step_of("Resolved 40 packages"), None);
        assert!(signed_in_text("Logged in using ChatGPT\n"));
        assert!(!signed_in_text("Not logged in\n"));
        assert!(!signed_in_text("Logged in using an API key\n"));
    }

    #[test]
    fn only_plain_model_names_reach_the_script() {
        assert_eq!(safe_model("parakeet:v3"), Some("parakeet:v3"));
        assert_eq!(safe_model("canary:180m-flash"), Some("canary:180m-flash"));
        assert_eq!(safe_model("x'; rm -rf ~"), None);
        assert_eq!(safe_model(""), None);
    }
}
