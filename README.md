# Transcriber

Meeting transcription & notes for Linux. Records **your microphone** and
**whatever your computer is playing** at the same time (via PipeWire),
transcribes everything with any **OpenAI-compatible API**, and keeps a
**live draft of the notes** on screen while the meeting runs.

## How it works

- Devices are auto-detected, no pickers: the microphone is your desktop
  default input, and the computer audio is the built-in *monitor* of your
  default output sink (PipeWire exposes one on every sink — no loopback
  device to configure). Both are resolved fresh from WirePlumber each time
  you press record, so headset swaps "just work" between meetings.
- A lightweight voice-activity chunker cuts the audio at silences
  (max chunk length configurable) and each chunk is transcribed in
  parallel as it arrives. Identical sentences picked up by both the mic
  and the speaker monitor are deduplicated.
- While recording, the app shows **draft notes** — the summarizer merges
  new transcript lines into the notes every ~20 s, so the document grows
  as the meeting proceeds. The raw transcript is not shown.
- When you stop, a final write-up is generated from the full transcript
  (title, summary, key points, decisions, action items and open
  questions, in the language of the meeting). If that call fails, the
  live draft is kept instead of nothing.
- Notes + transcript are stored as Markdown under
  `~/.local/share/transcriber/sessions/<timestamp>/` (folder configurable)
  and browsable in-app.
- Desktop notifications: "Recording started" when you begin, an in-place
  timer update every minute (`12:00 elapsed`), and "Recording stopped —
  <duration> — notes saved: <title>" when the write-up is done. Works on
  the host and inside the Flatpak (notification portal).
- GNOME top-bar indicator (KStatusNotifierItem / AppIndicator extension):
  start or stop a meeting from the system menu and watch the elapsed time
  in the bar while recording — no need to keep the window focused.
- After the meeting, the notes stay **editable**: fix a typo by hand, or
  ask the model to rewrite the document with an instruction ("merge the
  action items", "shorten the summary"…). Edits are saved straight back
  to the Markdown file.
- **Export as PDF** — the notes render to a clean A4 document through
  Pango, paginated automatically.
- **Adaptive UI** for phones and small windows (GNOME Mobile friendly):
  the meeting list becomes a drawer, the header actions stay reachable,
  and the editor has a thumb-sized Save bar at the bottom.

## Requirements

- Linux with PipeWire (Fedora, recent Ubuntu/Debian, …)
- An OpenAI-compatible endpoint for:
  - `/v1/audio/transcriptions` (e.g. `gpt-4o-transcribe`, `whisper-1`,
    Groq `whisper-large-v3-turbo`, or a local `llama.cpp` /
    `whisper.cpp` / `faster-whisper` server)
  - `/v1/chat/completions` for the summary (any capable chat model)

## Run from source

```sh
cargo run --release
```

First start → ☰ menu → **Preferences** → set Base URL, API key and models.
The API key is also read from `TRANSCRIBER_API_KEY`, `OPENAI_API_KEY` or
`GROQ_API_KEY` if the config file is empty.

Diagnostics:

```sh
cargo run --release -- --capture-test   # verify mic + monitor capture, no API needed
```

## RPM (Fedora)

```sh
sudo dnf install rpm-build   # one-time
./build-rpm.sh
sudo dnf install ~/rpmbuild/RPMS/x86_64/transcriber-*.rpm
```

Installs `/usr/bin/transcriber` plus the desktop entry, icon and metainfo,
so the app appears in your application grid. Uses the system PipeWire
client tools (`pw-record`, `pw-dump`) directly.

## Flatpak

Build and install locally:

```sh
./build-flatpak.sh
flatpak run io.github.denzilferreira.Transcriber
```

The bundle includes `pw-record`/`pw-dump` (PipeWire client tools), and the
sandbox is granted `--filesystem=xdg-run/pipewire-0` so they can reach the
host PipeWire daemon (same mechanism Chromium/VS Code flatpaks use). You can
sanity-check sandbox audio with:

```sh
flatpak run --command=transcriber io.github.denzilferreira.Transcriber --capture-test
```

## Configuration

Stored in `~/.config/transcriber/config.json`:

| Key | Meaning | Default |
|---|---|---|
| `stt_base_url` | transcription API root, ends in `/v1` | `https://api.openai.com/v1` |
| `stt_api_key` | transcription bearer token | – (env fallback) |
| `stt_model` | transcription model | `gpt-4o-transcribe` |
| `chat_base_url` | summarization API root (can be a different service) | `https://api.openai.com/v1` |
| `chat_api_key` | summarization bearer token | – (env fallback) |
| `chat_model` | summarization model | `gpt-4o-mini` |
| `system_prompt` | full system prompt for the notes model | built-in prompt |
| `notes_dir` | where meeting folders are stored | `~/.local/share/transcriber/sessions` |
| `language` | force STT language code (`pt`, `en`, …) | auto |
| `mic_source` / `sys_source` | PipeWire node names, empty = default | auto |
| `chunk_seconds` | max utterance chunk length | 20 |
| `silence_threshold` | VAD threshold (int16 RMS) | 450 |
| `base_url` / `api_key` | legacy shared endpoint (applies when the per-service value is empty) | – |

`system_prompt` and `notes_dir` have no UI beyond Preferences: the system
prompt editor lives in Preferences → Summarization and the notes folder in
Preferences → Notes. API keys also fall back to `TRANSCRIBER_API_KEY`,
`OPENAI_API_KEY` or `GROQ_API_KEY` in the environment.

## Privacy note

Audio chunks are sent to whatever API you configure. For fully-local
processing, point `stt_base_url` at a local `whisper.cpp`/`llama.cpp`
server and `chat_base_url` at a local chat model.
