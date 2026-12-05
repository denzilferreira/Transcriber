//! PipeWire capture: source enumeration (pw-dump) and VAD-chunked recording (pw-record).
//!
//! We capture two independent mono 16 kHz streams:
//!   * "Me"   — the microphone
//!   * "Them" — the monitor of the output sink (what the computer plays)
//! Splitting them gives speaker attribution for free, which a single mixed
//! stream could not provide.

use serde_json::Value;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub const RATE: u32 = 16000;
pub const FRAME_SAMPLES: usize = 1600; // 100 ms
pub const FRAME_BYTES: usize = FRAME_SAMPLES * 2; // s16le

#[derive(Clone, Debug)]
pub struct Source {
    pub node_id: u32,
    pub name: String,
    pub description: String,
    pub kind: &'static str, // "mic" | "system"
}

fn pw_dump() -> Result<Vec<Value>, String> {
    let out = Command::new("pw-dump")
        .output()
        .map_err(|e| format!("failed to run pw-dump: {e}"))?
        .stdout;
    serde_json::from_slice(&out).map_err(|e| format!("bad pw-dump output: {e}"))
}

/// Returns (sources, default_mic_name, default_sys_name).
///
/// Defaults come from WirePlumber's `default` metadata (the devices the
/// user/desktop selected). `priority.session` is only a fallback, since it
/// reflects factory priorities, not the active choice — with two output
/// devices (e.g. HDMI + USB speakers) the highest-priority sink is often
/// not the one audio actually plays through.
pub fn enumerate_sources() -> Result<(Vec<Source>, String, String), String> {
    let objs = pw_dump()?;
    let mut mics: Vec<(Source, i64)> = Vec::new();
    let mut systems: Vec<(Source, i64)> = Vec::new();

    for obj in &objs {
        let Some(props) = obj.pointer("/info/props") else {
            continue;
        };
        let class = props.get("media.class").and_then(Value::as_str).unwrap_or("");
        if class != "Audio/Source" && class != "Audio/Sink" {
            continue;
        }
        let kind = if class == "Audio/Source" { "mic" } else { "system" };
        let get = |k: &str| {
            props
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let mut desc = get("node.description");
        if desc.is_empty() {
            desc = get("media.name");
        }
        if desc.is_empty() {
            desc = get("node.name");
        }
        let node_id = obj.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
        let prio = props
            .get("priority.session")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let cand = (
            Source {
                node_id,
                name: get("node.name"),
                description: desc,
                kind,
            },
            prio,
        );
        if kind == "mic" {
            mics.push(cand);
        } else {
            systems.push(cand);
        }
    }

    let (meta_mic, meta_sys) = metadata_defaults(&objs);
    let default_name = |v: &[(Source, i64)], meta: &str| {
        if !meta.is_empty() && v.iter().any(|(s, _)| s.name == meta) {
            return meta.to_string();
        }
        v.iter()
            .max_by_key(|(s, p)| (*p, s.node_id))
            .map(|(s, _)| s.name.clone())
            .unwrap_or_default()
    };
    let default_mic = default_name(&mics, &meta_mic);
    let default_sys = default_name(&systems, &meta_sys);

    mics.sort_by_key(|c| c.0.description.to_lowercase());
    systems.sort_by_key(|c| c.0.description.to_lowercase());
    let sources: Vec<Source> = mics.into_iter().chain(systems).map(|(s, _)| s).collect();
    Ok((sources, default_mic, default_sys))
}

/// Map a saved node.name to its current node id. For "system" this must
/// never be None: pw-record without a target records the default *source*
/// (the microphone), not the sink monitor we need.
pub fn resolve_node_id(name: &str, kind: &str) -> Option<u32> {
    let (sources, default_mic, default_sys) = enumerate_sources().ok()?;
    let name = if name.is_empty() || name == "default" {
        if kind == "mic" { &default_mic } else { &default_sys }
    } else {
        name
    };
    sources
        .iter()
        .find(|s| s.name == name && s.kind == kind)
        .map(|s| s.node_id)
}

/// WirePlumber's `default` metadata holds the devices the desktop actually
/// selected (default.audio.sink / default.audio.source). This is the source
/// of truth — static `priority.session` values say nothing about the user's
/// current choice.
fn metadata_defaults(objs: &[Value]) -> (String, String) {
    let mut mic = String::new();
    let mut sink = String::new();
    for obj in objs {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Metadata") {
            continue;
        }
        if obj.pointer("/props/metadata.name").and_then(Value::as_str) != Some("default") {
            continue;
        }
        let Some(entries) = obj.get("metadata").and_then(Value::as_array) else {
            continue;
        };
        for e in entries {
            let key = e.get("key").and_then(Value::as_str).unwrap_or("");
            if let Some(v) = e.get("value").and_then(|v| v.get("name")).and_then(Value::as_str) {
                match key {
                    "default.audio.source" => mic = v.into(),
                    "default.audio.sink" => sink = v.into(),
                    _ => {}
                }
            }
        }
    }
    (mic, sink)
}

#[derive(Debug)]
pub struct Chunk {
    pub label: &'static str,
    pub start: f64, // seconds since recording start
    pub duration: f64,
    pub wav: Vec<u8>,
}

/// Reads raw s16 mono from pw-record and emits VAD-delimited chunks.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    child: Arc<Mutex<Child>>,
    pub level: Arc<AtomicU32>, // f32 bits, smoothed 0.0..=1.0
}

// VAD tuning
const SILENCE_GAP: usize = 5; // 500 ms of silence closes a chunk
const MIN_UTTERANCE: f64 = 0.45; // ignore blips shorter than this
const PRE_ROLL: usize = 3; // keep 300 ms of pre-speech context
const POST_PAD: usize = 2; // keep 200 ms after speech ends

impl Recorder {
    pub fn start(
        label: &'static str,
        node_id: Option<u32>,
        tx: Sender<Chunk>,
        max_chunk_s: f64,
        threshold: i64,
    ) -> Result<Recorder, String> {
        let mut cmd = Command::new("pw-record");
        cmd.args([
            "--rate",
            &RATE.to_string(),
            "--channels",
            "1",
            "--format",
            "s16",
            "--raw",
            "--media-category",
            "Capture",
            "--media-role",
            "Communication",
            "-",
        ]);
        if let Some(id) = node_id {
            cmd.args(["--target", &id.to_string()]);
        }
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn pw-record: {e}"))?;

        let stdout = child.stdout.take().expect("piped stdout");
        let child = Arc::new(Mutex::new(child));
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));

        let thread = {
            let stop = stop.clone();
            let level = level.clone();
            std::thread::spawn(move || run(label, stdout, tx, stop, level, max_chunk_s, threshold))
        };

        Ok(Recorder {
            stop,
            thread: Some(thread),
            child,
            level,
        })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    pub fn is_dead(&self) -> bool {
        self.child
            .lock()
            .ok()
            .and_then(|mut c| c.try_wait().ok().flatten())
            .is_some()
    }
}

fn run(
    label: &'static str,
    mut stdout: impl Read,
    tx: Sender<Chunk>,
    stop: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
    max_chunk_s: f64,
    threshold: i64,
) {
    let frame_dur = FRAME_SAMPLES as f64 / RATE as f64;
    let mut pre_roll: Vec<Vec<u8>> = Vec::new();
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut chunk_start_sample: usize = 0; // absolute sample index of frames[0]
    let mut sample_pos: usize = 0; // absolute sample index of next frame
    let mut silence_run: usize = 0;
    let mut voiced: f64 = 0.0;
    let mut in_speech = false;
    let mut smoothed: f32 = 0.0;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let mut buf = vec![0u8; FRAME_BYTES];
        if stdout.read_exact(&mut buf).is_err() {
            break;
        }
        let rms = rms(&buf);
        smoothed = 0.7 * smoothed + 0.3 * (rms as f32 / 3500.0).min(1.0);
        level.store(smoothed.to_bits(), Ordering::Relaxed);

        let is_speech = rms > threshold as f64;
        if in_speech {
            frames.push(buf);
            if is_speech {
                voiced += frame_dur;
                silence_run = 0;
            } else {
                silence_run += 1;
            }
            let chunk_len = (sample_pos - chunk_start_sample) as f64 / RATE as f64 + frame_dur;
            if silence_run >= SILENCE_GAP || chunk_len >= max_chunk_s {
                emit(label, &frames, chunk_start_sample, voiced, &tx);
                frames.clear();
                pre_roll.clear();
                in_speech = false;
                voiced = 0.0;
            }
        } else {
            pre_roll.push(buf);
            if pre_roll.len() > PRE_ROLL {
                pre_roll.remove(0);
            }
            if is_speech {
                // pre_roll already includes the current frame
                in_speech = true;
                frames = std::mem::take(&mut pre_roll);
                chunk_start_sample = sample_pos - (frames.len() - 1) * FRAME_SAMPLES;
                voiced = frame_dur;
                silence_run = 0;
            }
        }
        sample_pos += FRAME_SAMPLES;
    }

    if !frames.is_empty() {
        emit(label, &frames, chunk_start_sample, voiced, &tx);
    }
}

fn emit(label: &'static str, frames: &[Vec<u8>], start_sample: usize, voiced: f64, tx: &Sender<Chunk>) {
    // trim trailing silence down to POST_PAD frames
    let keep = frames.len().saturating_sub(SILENCE_GAP - POST_PAD).max(1);
    let payload: Vec<u8> = frames.iter().take(keep).flatten().cloned().collect();
    let duration = payload.len() as f64 / 2.0 / RATE as f64;
    if voiced < MIN_UTTERANCE || duration < 0.35 {
        return;
    }
    let _ = tx.send(Chunk {
        label,
        start: start_sample as f64 / RATE as f64,
        duration,
        wav: wav_bytes(&payload),
    });
}

fn wav_bytes(samples: &[u8]) -> Vec<u8> {
    let data_len = samples.len() as u32;
    let mut out = Vec::with_capacity(44 + samples.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(samples);
    out
}

fn rms(buf: &[u8]) -> f64 {
    let mut acc: i64 = 0;
    let mut n: i64 = 0;
    for b in buf.chunks_exact(2) {
        let s = i16::from_le_bytes([b[0], b[1]]) as i64;
        acc += s * s;
        n += 1;
    }
    if n == 0 {
        0.0
    } else {
        ((acc / n) as f64).sqrt()
    }
}
