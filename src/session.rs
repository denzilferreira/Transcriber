//! Meeting model: live session, persistence and loading of past meetings.

use crate::config::{notes_root, Config};
use gtk::glib;
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Segment {
    pub start: f64,
    #[allow(dead_code)] // kept as part of the transcript model
    pub duration: f64,
    pub text: String,
}

/// Normalised text used to detect the same sentence arriving on both the
/// microphone and the speaker-monitor stream.
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Dedup + sorted insert on a bare segment list (shared by `Meeting` and the
/// live worker threads).
pub fn add_segment_to(segments: &mut Vec<Segment>, seg: Segment) {
    let norm = normalize(&seg.text);
    if !norm.is_empty()
        && segments.iter().any(|s| {
            (s.start - seg.start).abs() < 10.0 && normalize(&s.text) == norm
        })
    {
        return;
    }
    segments.push(seg);
    segments.sort_by(|a, b| a.start.total_cmp(&b.start));
}

/// Plain-text rendering used for prompts and the clipboard.
pub fn transcript_of(segments: &[Segment]) -> String {
    segments
        .iter()
        .map(|s| format!("[{}] {}", fmt_ts(s.start), s.text))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone, Debug, Default)]
pub struct Meeting {
    pub start_ts: f64,
    pub duration: f64,
    pub title: String,
    pub notes: String,
    pub mic_name: String,
    pub sys_name: String,
    pub stt_model: String,
    pub chat_model: String,
    pub segments: Vec<Segment>,
    pub folder: Option<PathBuf>,
}

pub fn fmt_ts(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn fmt_when(ts: f64, long: bool) -> String {
    let fmt = if long {
        "%b %d, %Y — %H:%M"
    } else {
        "%b %d, %H:%M"
    };
    glib::DateTime::from_unix_local(ts as i64)
        .ok()
        .and_then(|d| d.format(fmt).ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

impl Meeting {

    pub fn transcript_text(&self) -> String {
        self.segments
            .iter()
            .map(|s| format!("[{}] {}", fmt_ts(s.start), s.text))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn transcript_markdown(&self) -> String {
        let mut out = format!("# {}\n\n", self.display_title());
        for s in &self.segments {
            out.push_str(&format!("`[{}]` {}\n\n", fmt_ts(s.start), s.text));
        }
        out
    }

    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            return self.title.clone();
        }
        fmt_when(self.start_ts, true)
    }

    pub fn subtitle(&self) -> String {
        let when = fmt_when(self.start_ts, false);
        let mins = (self.duration / 60.0) as u64;
        if mins > 0 {
            format!("{when} · {mins} min")
        } else {
            when
        }
    }

    pub fn save(&mut self, cfg: &Config) -> PathBuf {
        let stamp = glib::DateTime::from_unix_local(self.start_ts as i64)
            .ok()
            .and_then(|d| d.format("%Y%m%d-%H%M%S").ok())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let folder = notes_root(cfg).join(stamp);
        let _ = fs::create_dir_all(&folder);
        let meta = serde_json::json!({
            "start_ts": self.start_ts,
            "duration": self.duration,
            "title": self.title,
            "mic_name": self.mic_name,
            "sys_name": self.sys_name,
            "stt_model": self.stt_model,
            "chat_model": self.chat_model,
        });
        let _ = fs::write(folder.join("meta.json"), meta.to_string());
        let _ = fs::write(folder.join("notes.md"), &self.notes);
        let _ = fs::write(folder.join("transcript.md"), self.transcript_markdown());
        self.folder = Some(folder.clone());
        folder
    }
}

pub fn extract_title(notes: &str) -> String {
    for line in notes.lines() {
        if let Some(rest) = line.strip_prefix("# ") {
            let t = rest.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    String::new()
}

#[derive(Deserialize)]
struct MetaFile {
    #[serde(default)]
    start_ts: f64,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    mic_name: String,
    #[serde(default)]
    sys_name: String,
    #[serde(default)]
    stt_model: String,
    #[serde(default)]
    chat_model: String,
}

pub fn load_meetings(cfg: &Config) -> Vec<Meeting> {
    let root = notes_root(cfg);
    let mut meetings = Vec::new();
    let Ok(entries) = fs::read_dir(&root) else {
        return meetings;
    };
    for entry in entries.flatten() {
        let folder = entry.path();
        let meta_path = folder.join("meta.json");
        if !folder.is_dir() || !meta_path.is_file() {
            continue;
        }
        let Ok(meta_text) = fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<MetaFile>(&meta_text) else {
            continue;
        };
        let notes = fs::read_to_string(folder.join("notes.md")).unwrap_or_default();
        let start_ts = if meta.start_ts > 0.0 {
            meta.start_ts
        } else {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| {
                    t.duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0)
                })
                .unwrap_or(0.0)
        };
        let title = if meta.title.is_empty() {
            extract_title(&notes)
        } else {
            meta.title
        };
        meetings.push(Meeting {
            start_ts,
            duration: meta.duration,
            title,
            notes,
            mic_name: meta.mic_name,
            sys_name: meta.sys_name,
            stt_model: meta.stt_model,
            chat_model: meta.chat_model,
            segments: Vec::new(),
            folder: Some(folder),
        });
    }
    meetings.sort_by(|a, b| b.start_ts.total_cmp(&a.start_ts));
    meetings
}

pub fn delete_meeting(meeting: &Meeting) {
    if let Some(folder) = &meeting.folder {
        if folder.is_dir() {
            let _ = fs::remove_dir_all(folder);
        }
    }
}
