//! What the user chose, as JSON in the app's config folder. API keys are never
//! in it: they live in Windows Credential Manager or the macOS Keychain.

use std::path::Path;

use serde::{Deserialize, Serialize};

const KEY_SERVICE: &str = "app.deskpilot.desktop";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// openai, anthropic, gemini, openrouter, ollama or demo.
    pub provider: String,
    pub model: String,
    /// The brain's speech-to-text spec, or "off".
    pub stt: String,
    /// dry-run, background or drive.
    pub mode: String,
    /// Background mode: the app to act in.
    pub target: String,
    /// The user allowed full mouse and keyboard control.
    pub drive_ok: bool,
    /// Keep the microphone open for "Hey Jarvis", heard on this computer.
    pub wake: bool,
    /// Services the user agreed may receive the screen, text or audio.
    pub accepted: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            provider: "demo".into(),
            model: "demo".into(),
            stt: "off".into(),
            mode: "dry-run".into(),
            target: String::new(),
            drive_ok: false,
            wake: false,
            accepted: Vec::new(),
        }
    }
}

impl Settings {
    /// A missing or unreadable file means the safe defaults (Preview, demo).
    pub fn load(path: &Path) -> Settings {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, json).map_err(|e| format!("cannot save settings: {e}"))
    }

    /// The brain's `--provider`.
    pub fn planner(&self) -> String {
        let vendor = if self.provider == "demo" { "fake" } else { &self.provider };
        format!("{vendor}:{}", self.model)
    }

    /// The brain's `--decider`: OpenAI's fast checker when OpenAI already gets
    /// the screen, else the offline one. Never a company the user did not pick.
    pub fn decider(&self) -> &'static str {
        if self.provider == "openai" { "openai:gpt-6-luna" } else { "local" }
    }

    /// A live conversation sends the voice and screen to Google: only for
    /// someone who chose Google's model for the screen already.
    pub fn can_talk(&self) -> bool {
        self.provider == "gemini"
    }

    /// Vendors whose key the brain needs, planner first.
    pub fn key_vendors(&self) -> Vec<&str> {
        let mut vendors = vec![self.provider.as_str(), self.stt.split(':').next().unwrap_or_default()];
        vendors.retain(|v| key_env(v).is_some());
        vendors.dedup();
        vendors
    }
}

/// The environment variable the brain reads a vendor's key from.
pub fn key_env(vendor: &str) -> Option<&'static str> {
    Some(match vendor {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "gemini" => "GEMINI_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        _ => return None,
    })
}

pub fn label(vendor: &str) -> &str {
    match vendor {
        "openai" => "OpenAI",
        "anthropic" => "Anthropic",
        "gemini" => "Gemini",
        "openrouter" => "OpenRouter",
        other => other,
    }
}

fn entry(vendor: &str) -> Result<keyring::Entry, String> {
    let env = key_env(vendor).ok_or("this provider has no key")?;
    keyring::Entry::new(KEY_SERVICE, env).map_err(|e| e.to_string())
}

pub fn key(vendor: &str) -> Option<String> {
    entry(vendor).ok()?.get_password().ok()
}

/// Save a key, or remove it when `value` is empty.
pub fn set_key(vendor: &str, value: &str) -> Result<(), String> {
    let e = entry(vendor)?;
    let value = value.trim();
    if value.is_empty() {
        return match e.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        };
    }
    e.set_password(value).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_is_safe_and_offline() {
        let s = Settings::default();
        assert_eq!((s.mode.as_str(), s.drive_ok), ("dry-run", false));
        assert_eq!((s.planner().as_str(), s.decider(), s.stt.as_str()), ("fake:demo", "local", "off"));
        assert!(s.key_vendors().is_empty());
        assert!(!s.wake && !s.can_talk(), "no open microphone, nothing to Google");
    }

    #[test]
    fn only_the_chosen_companies_get_a_key() {
        let s = Settings {
            provider: "anthropic".into(),
            stt: "openai:gpt-4o-mini-transcribe".into(),
            ..Default::default()
        };
        assert_eq!(s.key_vendors(), ["anthropic", "openai"]);
        assert_eq!(s.decider(), "local", "OpenAI gets the voice here, not the screen");
        let s = Settings {
            provider: "openai".into(),
            stt: "openai:gpt-4o-mini-transcribe".into(),
            ..Default::default()
        };
        assert_eq!(s.key_vendors(), ["openai"]);
    }
}
