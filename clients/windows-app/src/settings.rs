//! What the app remembers between runs, and the decisions made from it
//! (which company sees the screen, which mode actually runs). Pure, so it is
//! tested on any OS.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// dry-run, background, guide or drive. Dry run until the user picks.
    pub mode: String,
    /// Private mode: the executable name of the one app Freefall may see.
    pub private_app: Option<String>,
    /// The user allowed drive mode (real pointer and keyboard).
    pub drive_consent: bool,
    /// Companies the user agreed to send the screen to, asked once each.
    pub shared_with: Vec<String>,
    pub brain: Brain,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Brain {
    /// Start the brain in WSL when none is listening.
    pub start_in_wsl: bool,
    /// The `freefall` command inside WSL.
    pub wsl_freefall: String,
    pub port: u16,
    /// Planner, e.g. `chatgpt:` (the ChatGPT plan through Codex) or `ollama:qwen3-vl`.
    pub provider: String,
    /// Speech to text; `parakeet:v3` runs on this computer.
    pub stt: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: "dry-run".into(),
            private_app: None,
            drive_consent: false,
            shared_with: Vec::new(),
            brain: Brain::default(),
        }
    }
}

impl Default for Brain {
    fn default() -> Self {
        Brain {
            start_in_wsl: true,
            wsl_freefall: "~/.venvs/freefall-brain/bin/freefall".into(),
            port: 8765,
            provider: "chatgpt:".into(),
            stt: "parakeet:v3".into(),
        }
    }
}

impl Brain {
    pub fn url(&self) -> String {
        format!("ws://127.0.0.1:{}/v1/session", self.port)
    }
}

pub const MODES: [(&str, &str); 4] = [
    ("dry-run", "Dry run"),
    ("background", "Background"),
    ("guide", "Guide"),
    ("drive", "Drive"),
];

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s: Settings = serde_json::from_str(text).unwrap_or_default();
        if !MODES.iter().any(|(m, _)| *m == s.mode) {
            s.mode = "dry-run".into();
        }
        s
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// The mode that runs: drive needs the user's consent, else background.
    pub fn effective_mode(&self) -> &str {
        if self.mode == "drive" && !self.drive_consent {
            "background"
        } else {
            &self.mode
        }
    }

    /// The company that would see the screen, or None when nothing leaves
    /// this computer. Asked about before the first frame.
    pub fn needs_disclosure(&self) -> Option<&'static str> {
        let company = company(&self.brain.provider)?;
        (!self.shared_with.iter().any(|c| c == company)).then_some(company)
    }
}

/// Who receives the screen for a planner spec, as the macOS app names them.
pub fn company(provider: &str) -> Option<&'static str> {
    let vendor = provider.split(':').next().unwrap_or("").to_ascii_lowercase();
    match vendor.as_str() {
        "openrouter" => Some("OpenRouter"),
        "openai" | "openai-realtime" | "realtime" | "chatgpt" | "codex" => Some("OpenAI"),
        "anthropic" => Some("Anthropic"),
        "gemini" | "gemini-live" | "gemini-computer-use" => Some("Google"),
        "deepseek" => Some("DeepSeek"),
        "dashscope" | "qwen" | "qwen-omni" => Some("Alibaba Cloud"),
        "ollama" | "lmstudio" | "vllm" | "fake" => None,
        // Unknown: assume it leaves the computer and say so.
        _ => Some("the model provider"),
    }
}

/// The planners the tray offers. Others can be set in app.json.
pub const MODELS: [(&str, &str); 3] = [
    ("chatgpt:", "ChatGPT plan (Codex in WSL)"),
    ("ollama:qwen3-vl:8b-instruct", "On this computer: Qwen3-VL 8B (Ollama)"),
    ("fake:demo", "Demo (scripted, plans only)"),
];

pub fn mode_label(mode: &str) -> &'static str {
    MODES.iter().find(|(m, _)| *m == mode).map_or("Dry run", |(_, l)| l)
}

/// The text of the one-time disclosure for `company`.
pub fn disclosure_text(company: &str, s: &Settings) -> String {
    let what = match &s.private_app {
        Some(app) => format!("pictures of the {app} windows"),
        None => "pictures of your whole screen".into(),
    };
    let via = if s.brain.provider.starts_with("chatgpt") {
        " (your ChatGPT plan, through Codex in WSL)"
    } else {
        ""
    };
    format!(
        "While Freefall works on a request it sends {what} and what you type or say to {company}{via}.\n\n\
         Speech is turned into text on this computer. Press Esc twice at any time to stop everything.\n\n\
         Send to {company}?"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offered_models_are_local_or_named() {
        assert_eq!(company(MODELS[0].0), Some("OpenAI"));
        assert_eq!(company(MODELS[1].0), None, "Ollama runs here: no disclosure");
        assert_eq!(company(MODELS[2].0), None);
    }

    #[test]
    fn defaults_are_dry_run_with_codex_in_wsl() {
        let s = Settings::parse("");
        assert_eq!((s.mode.as_str(), s.effective_mode()), ("dry-run", "dry-run"));
        assert_eq!(s.brain.url(), "ws://127.0.0.1:8765/v1/session");
        assert_eq!(s.needs_disclosure(), Some("OpenAI"));
    }

    #[test]
    fn drive_without_consent_runs_as_background() {
        let mut s = Settings::parse(r#"{"mode":"drive"}"#);
        assert_eq!(s.effective_mode(), "background");
        s.drive_consent = true;
        assert_eq!(s.effective_mode(), "drive");
        assert_eq!(Settings::parse(r#"{"mode":"warp"}"#).mode, "dry-run");
    }

    #[test]
    fn disclosure_is_asked_once_per_company_and_never_for_local_models() {
        let mut s = Settings::default();
        s.shared_with.push("OpenAI".into());
        assert_eq!(s.needs_disclosure(), None);
        s.brain.provider = "anthropic:claude".into();
        assert_eq!(s.needs_disclosure(), Some("Anthropic"));
        s.brain.provider = "ollama:qwen3-vl".into();
        assert_eq!(s.needs_disclosure(), None);
        s.brain.provider = "mystery:x".into();
        assert_eq!(s.needs_disclosure(), Some("the model provider"));
    }

    #[test]
    fn disclosure_names_what_is_sent() {
        let mut s = Settings::default();
        assert!(disclosure_text("OpenAI", &s).contains("whole screen"));
        assert!(disclosure_text("OpenAI", &s).contains("ChatGPT plan"));
        s.private_app = Some("notepad".into());
        assert!(disclosure_text("OpenAI", &s).contains("notepad windows"));
    }

    #[test]
    fn settings_round_trip() {
        let s = Settings {
            mode: "guide".into(),
            private_app: Some("notepad".into()),
            ..Default::default()
        };
        assert_eq!(Settings::parse(&s.to_json()), s);
    }
}
