//! App configuration persisted as JSON under XDG_CONFIG_HOME/transcriber.

use gtk::glib;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    // Transcription service (OpenAI-compatible)
    pub stt_base_url: String,
    pub stt_api_key: String,
    pub stt_model: String,
    // Summarization service (may be a completely different provider)
    pub chat_base_url: String,
    pub chat_api_key: String,
    pub chat_model: String,
    // Notes
    pub system_prompt: String,
    pub notes_dir: String,
    // Advanced (config-file only)
    pub language: String,
    pub mic_source: String,
    pub sys_source: String,
    pub chunk_seconds: u32,
    pub silence_threshold: u32,
    // Deprecated: older config files used one shared endpoint; kept so they
    // keep working (used as fallback when the per-service value is empty).
    pub base_url: String,
    pub api_key: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            stt_base_url: String::new(),
            stt_api_key: String::new(),
            stt_model: "gpt-4o-transcribe".into(),
            chat_base_url: String::new(),
            chat_api_key: String::new(),
            chat_model: "gpt-4o-mini".into(),
            system_prompt: String::new(),
            notes_dir: String::new(),
            language: String::new(),
            mic_source: String::new(),
            sys_source: String::new(),
            chunk_seconds: 20,
            silence_threshold: 450,
            base_url: String::new(),
            api_key: String::new(),
        }
    }
}

impl Config {
    fn path() -> PathBuf {
        glib::user_config_dir().join("transcriber").join("config.json")
    }

    pub fn load() -> Config {
        let mut cfg = fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str::<Config>(&s).ok())
            .unwrap_or_default();
        if cfg.api_key.is_empty() {
            for env in ["TRANSCRIBER_API_KEY", "OPENAI_API_KEY", "GROQ_API_KEY"] {
                if let Ok(v) = std::env::var(env) {
                    if !v.is_empty() {
                        cfg.api_key = v;
                        break;
                    }
                }
            }
        }
        cfg
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(&path, json);
        }
    }

    /// Effective endpoints: per-service value, else the deprecated shared
    /// value from older config files, else the OpenAI endpoint.
    fn pick(specific: &str, legacy: &str) -> String {
        if !specific.is_empty() {
            specific.to_string()
        } else if !legacy.is_empty() {
            legacy.to_string()
        } else {
            "https://api.openai.com/v1".into()
        }
    }

    pub fn stt_base(&self) -> String {
        Self::pick(&self.stt_base_url, &self.base_url)
    }

    pub fn chat_base(&self) -> String {
        Self::pick(&self.chat_base_url, &self.base_url)
    }

    pub fn stt_key(&self) -> String {
        Self::pick(&self.stt_api_key, &self.api_key)
    }

    pub fn chat_key(&self) -> String {
        Self::pick(&self.chat_api_key, &self.api_key)
    }
}

/// Folder holding one subfolder per saved meeting.
pub fn notes_root(cfg: &Config) -> PathBuf {
    if cfg.notes_dir.is_empty() {
        glib::user_data_dir().join("transcriber").join("sessions")
    } else {
        PathBuf::from(&cfg.notes_dir)
    }
}

/// The location used when `notes_dir` is empty — shown in Preferences.
pub fn default_notes_root() -> PathBuf {
    glib::user_data_dir().join("transcriber").join("sessions")
}
