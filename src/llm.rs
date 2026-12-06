//! Minimal OpenAI-compatible HTTP client.
//!
//! Works with OpenAI, Groq, llama.cpp server, whisper.cpp server,
//! faster-whisper-server, LM Studio, etc.

use std::time::Duration;

pub const SUMMARY_SYSTEM: &str = concat!(
    "You are a meticulous meeting-notes assistant. You receive a timestamped ",
    "transcript of a meeting captured from the room microphone and the ",
    "computer's audio. Write well-structured meeting notes in Markdown. ",
    "Respond in the same language as the transcript.\n\n",
    "Format:\n",
    "# <short meeting title>\n",
    "Then sections as applicable: **Summary** (2-4 sentences), **Key Points**, ",
    "**Decisions**, **Action Items** (as a checklist with owners when known), ",
    "**Open Questions**. Be factual: never invent names, numbers or decisions. ",
    "If the transcript is trivial, write a one-line note saying so."
);

/// System prompt used for the live draft written while the meeting runs.
pub const DRAFT_SYSTEM: &str = concat!(
    "You are a meticulous meeting-notes assistant writing a living draft while ",
    "a meeting is still in progress. You receive the notes drafted so far and ",
    "the newest timestamped transcript lines. Merge the new information into ",
    "the notes and output the complete updated notes in Markdown, in the same ",
    "language as the transcript. Keep the structure: a `# <title>` line, then ",
    "**Summary**, **Key Points**, **Decisions**, **Action Items** and ",
    "**Open Questions** as applicable. Be factual: never invent names, numbers ",
    "or decisions. Output only the notes, nothing else."
);

/// System prompt used when the user asks the model to rewrite existing notes.
pub const AI_EDIT_SYSTEM: &str = concat!(
    "You edit meeting notes in Markdown. You receive the current notes and an ",
    "instruction. Apply the instruction as faithfully as possible and output ",
    "the complete updated notes in Markdown, in the same language as the notes. ",
    "Keep everything the instruction does not ask you to change. Be factual: ",
    "never invent names, numbers or decisions. Output only the notes, nothing ",
    "else."
);

pub struct Client {
    base_url: String,
    api_key: String,
    timeout: Duration,
}

impl Client {
    pub fn new(base_url: &str, api_key: &str) -> Client {
        Client {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            timeout: Duration::from_secs(180),
        }
    }

    pub fn transcribe(&self, wav: &[u8], model: &str, language: &str) -> Result<String, String> {
        let mut fields = vec![
            ("model", model.to_string()),
            ("response_format", "json".to_string()),
        ];
        if !language.is_empty() {
            fields.push(("language", language.to_string()));
        }
        let (body, ctype) = multipart(&fields, "chunk.wav", "audio/wav", wav);
        let data = self.post("/audio/transcriptions", &ctype, body)?;
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
            if let Some(text) = v.get("text").and_then(|t| t.as_str()) {
                return Ok(text.trim().to_string());
            }
        }
        Ok(data.trim().to_string())
    }

    pub fn chat(&self, system_prompt: &str, prompt: &str, model: &str) -> Result<String, String> {
        let payload = serde_json::json!({
            "model": model,
            "temperature": 0.2,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": prompt },
            ],
        });
        let data = self.post(
            "/chat/completions",
            "application/json",
            payload.to_string().into_bytes(),
        )?;
        let v: serde_json::Value =
            serde_json::from_str(&data).map_err(|e| format!("bad JSON from chat endpoint: {e}"))?;
        v.pointer("/choices/0/message/content")
            .and_then(|c| c.as_str())
            .map(|s| s.trim().to_string())
            .ok_or_else(|| "chat response missing choices[0].message.content".to_string())
    }

    fn post(&self, path: &str, content_type: &str, body: Vec<u8>) -> Result<String, String> {
        if self.base_url.is_empty() {
            return Err("No API base URL configured (Preferences → Transcription/Summarization).".into());
        }
        let url = format!("{}{}", self.base_url, path);
        let mut last_err = String::from("request failed");
        for attempt in 0..=1 {
            let mut req = ureq::post(&url)
                .set("Content-Type", content_type)
                .timeout(self.timeout);
            if !self.api_key.is_empty() {
                req = req.set("Authorization", &format!("Bearer {}", self.api_key));
            }
            match req.send_bytes(&body) {
                Ok(resp) => {
                    return resp
                        .into_string()
                        .map_err(|e| format!("failed to read response: {e}"))
                }
                Err(ureq::Error::Status(code, resp)) => {
                    let detail: String =
                        resp.into_string().unwrap_or_default().chars().take(300).collect();
                    if code >= 500 && attempt == 0 {
                        last_err = format!("HTTP {code}: {detail}");
                        continue;
                    }
                    return Err(format!("HTTP {code}: {detail}"));
                }
                Err(e) => {
                    last_err = format!("cannot reach {url}: {e}");
                    if attempt == 0 {
                        continue;
                    }
                }
            }
        }
        Err(last_err)
    }
}

fn multipart(fields: &[(&str, String)], filename: &str, mime: &str, file: &[u8]) -> (Vec<u8>, String) {
    let boundary = format!("----transcriber{:x}", std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0));
    let mut body = Vec::new();
    for (key, value) in fields {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{key}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}
