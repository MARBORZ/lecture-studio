//! Google Gemini over its REST API: text chat (whole and streamed), the Files API for audio and video, transcription
//! of the clean audio (JSON phrases with times), and an audit from an optimized copy of the video (rule 3: only when
//! the user picks "audit from video").

use std::path::Path;
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};

use crate::ai::output::clean_output;
use crate::ai::retry::{stream_with_retry, with_retry};
use crate::ai::{AiError, Chat, Image, Info, Msg, Result, check, http, lines, prompts};
use crate::settings::Provider;
use crate::timeline::parse_tc;
use crate::tr;
use crate::whisper::Phrase;

const API: &str = "https://generativelanguage.googleapis.com";
const VIDEO_PART_SEC: f64 = 45.0 * 60.0; // one request per part of a long video (offsets inside one uploaded file)
const CHUNK_THRESHOLD_SEC: f64 = 1500.0; // longer audio goes in ~20 minute chunks
const CHUNK_SEC: u32 = 1200;

pub static INFO: Info = Info {
    category: "gemini",
    default_model: "gemini-3.5-flash",
    supported_models: &["gemini-3.5-flash", "gemini-3.8-flash", "gemini-3.1-pro-preview", "gemini-3.1-flash-lite"],
    can_transcribe_audio: true,
    can_see_images: true,
    can_watch_video: true,
    max_context_tokens: 1_000_000,
    default_context_tokens: 400_000,
};

#[derive(Clone)]
pub struct Gemini {
    pub key: String,
    pub model: String,
}

/// A file uploaded to the Files API.
#[derive(Clone)]
pub struct Uploaded {
    pub name: String,
    pub uri: String,
    pub mime: String,
}

fn text_of(body: &Value) -> String {
    body.pointer("/candidates/0/content/parts").and_then(|p| p.as_array()).into_iter().flatten().filter_map(|p| p["text"].as_str()).collect()
}

impl Gemini {
    fn contents(messages: &[Msg], images: &[Image]) -> Vec<Value> {
        let mut contents: Vec<Value> = messages
            .iter()
            .map(|m| json!({ "role": if m.role == "assistant" { "model" } else { "user" }, "parts": [{ "text": m.content }] }))
            .collect();
        if let Some(last) = contents.last_mut() {
            for i in images {
                last["parts"].as_array_mut().unwrap().push(json!({ "inline_data": { "mime_type": i.mime, "data": base64::engine::general_purpose::STANDARD.encode(&i.data) } }));
            }
        }
        contents
    }

    /// Gemini 3 thinks at length by default: "low" answers about twice as fast, and transcripts, audits and chat
    /// answers need no long hidden reasoning (an audit even lost material in the default mode).
    fn body(&self, contents: Vec<Value>, system: &str, mut config: Value) -> Value {
        if self.model.starts_with("gemini-3") {
            config["thinkingConfig"] = json!({ "thinkingLevel": "low" });
        }
        let mut b = json!({ "contents": contents, "generationConfig": config });
        if !system.is_empty() {
            b["systemInstruction"] = json!({ "parts": [{ "text": system }] });
        }
        b
    }

    fn generate(&self, body: &Value, cancelled: &dyn Fn() -> bool) -> Result<String> {
        let url = format!("{API}/v1beta/models/{}:generateContent", self.model);
        with_retry("Gemini", cancelled, || {
            let resp = check(http(900).post(&url).header("x-goog-api-key", &self.key).json(body).send()?, "Gemini")?;
            Ok(text_of(&resp.json()?))
        })
    }

    /// Upload to the Files API and wait until it is ready (video takes a while to process).
    pub fn upload(&self, path: &Path, mime: &str, cancelled: &dyn Fn() -> bool) -> Result<Uploaded> {
        let size = std::fs::metadata(path)?.len();
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let file: Value = with_retry("Gemini", cancelled, || {
            let start = check(
                http(60)
                    .post(format!("{API}/upload/v1beta/files"))
                    .header("x-goog-api-key", &self.key)
                    .header("X-Goog-Upload-Protocol", "resumable")
                    .header("X-Goog-Upload-Command", "start")
                    .header("X-Goog-Upload-Header-Content-Length", size.to_string())
                    .header("X-Goog-Upload-Header-Content-Type", mime)
                    .json(&json!({ "file": { "display_name": name } }))
                    .send()?,
                "Gemini",
            )?;
            let upload_url = start.headers().get("x-goog-upload-url").and_then(|v| v.to_str().ok()).ok_or_else(|| AiError::Other("Gemini: no upload address".into()))?.to_string();
            let data = std::fs::File::open(path)?;
            let resp = check(
                http(3600)
                    .post(upload_url)
                    .header("X-Goog-Upload-Offset", "0")
                    .header("X-Goog-Upload-Command", "upload, finalize")
                    .header("Content-Length", size.to_string())
                    .body(reqwest::blocking::Body::sized(data, size))
                    .send()?,
                "Gemini",
            )?;
            Ok(resp.json::<Value>()?["file"].clone())
        })?;
        let uploaded = Uploaded {
            name: file["name"].as_str().unwrap_or_default().into(),
            uri: file["uri"].as_str().unwrap_or_default().into(),
            mime: file["mimeType"].as_str().unwrap_or(mime).into(),
        };
        for _ in 0..300 {
            // up to ~10 minutes for a long video
            let state = http(30).get(format!("{API}/v1beta/{}", uploaded.name)).header("x-goog-api-key", &self.key).send().ok().and_then(|r| r.json::<Value>().ok()).and_then(|v| v["state"].as_str().map(String::from)).unwrap_or_default();
            match state.as_str() {
                "ACTIVE" => return Ok(uploaded),
                "FAILED" => return Err(AiError::Other(tr!("ai.file_rejected", provider = "Gemini", name = name))),
                _ => {}
            }
            if cancelled() {
                self.delete(&uploaded);
                return Err(AiError::Cancelled);
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        self.delete(&uploaded);
        Err(AiError::Other(tr!("ai.file_timeout", provider = "Gemini", name = name)))
    }

    /// Cloud cleanup is best-effort.
    pub fn delete(&self, f: &Uploaded) {
        if let Err(e) = http(30).delete(format!("{API}/v1beta/{}", f.name)).header("x-goog-api-key", &self.key).send() {
            tracing::warn!("Gemini file cleanup failed: {e}");
        }
    }

    /// Phrases of the clean audio with times on the clean timeline. Long audio goes in chunks whose offsets are
    /// measured (not assumed).
    pub fn transcribe(
        &self,
        audio: &Path,
        duration: f64,
        work_dir: &Path,
        language: &str,
        vocabulary: &str,
        cancelled: &dyn Fn() -> bool,
        progress: &dyn Fn(f64),
    ) -> Result<Vec<Phrase>> {
        let chunks: Vec<(std::path::PathBuf, f64)> = if duration <= CHUNK_THRESHOLD_SEC {
            vec![(audio.to_path_buf(), 0.0)]
        } else {
            std::fs::create_dir_all(work_dir)?;
            let pattern = work_dir.join("chunk_%03d.mp3");
            let args: Vec<String> = ["-y", "-i", &audio.to_string_lossy(), "-f", "segment", "-segment_time", &CHUNK_SEC.to_string(), "-c", "copy", &pattern.to_string_lossy()]
                .iter()
                .map(|s| s.to_string())
                .collect();
            crate::media::run_ffmpeg(&args, "audio chunking").map_err(|e| AiError::Other(e.to_string()))?;
            let mut files: Vec<_> = std::fs::read_dir(work_dir)?.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("chunk_"))).collect();
            files.sort();
            let mut offset = 0.0;
            files
                .into_iter()
                .map(|f| {
                    let at = offset;
                    offset += crate::media::probe_duration(&f).unwrap_or(CHUNK_SEC as f64);
                    (f, at)
                })
                .collect()
        };
        let schema = json!({
            "type": "OBJECT",
            "properties": { "segments": { "type": "ARRAY", "items": { "type": "OBJECT", "properties": {
                "start_time_mm_ss": { "type": "STRING" }, "end_time_mm_ss": { "type": "STRING" }, "text": { "type": "STRING" } },
                "required": ["start_time_mm_ss", "end_time_mm_ss", "text"] } } },
            "required": ["segments"],
        });
        let system = prompts::gemini_transcription_instruction(language, vocabulary);
        let n = chunks.len();
        // the pieces at once: each is uploaded, transcribed and removed on a thread of its own
        let (me, list) = (self.clone(), chunks.clone());
        let parts = super::super::parallel(n, 4, cancelled, &mut |done| progress(done as f64 / n as f64), move |i, stopped| {
            let (chunk, offset) = &list[i];
            let f = me.upload(chunk, "audio/mpeg", stopped)?;
            let contents = vec![json!({ "role": "user", "parts": [
                { "file_data": { "file_uri": f.uri, "mime_type": f.mime } },
                { "text": "Transcribe this audio verbatim with timestamps." } ] })];
            let body = me.body(contents, &system, json!({ "responseMimeType": "application/json", "responseSchema": schema }));
            let answer = me.generate(&body, stopped);
            me.delete(&f);
            let parsed: Value = serde_json::from_str(&answer?).unwrap_or(Value::Null);
            Ok(parsed["segments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| {
                    let start = parse_tc(s["start_time_mm_ss"].as_str().unwrap_or("0")) + offset;
                    let end = parse_tc(s["end_time_mm_ss"].as_str().unwrap_or("0")) + offset;
                    Phrase { clean_start: start, clean_end: end.max(start + 1.0), text: s["text"].as_str().unwrap_or("").to_string() }
                })
                .collect::<Vec<_>>())
        });
        let out: Vec<Phrase> = match parts {
            Ok(p) => p.into_iter().flatten().collect(),
            Err(e) => {
                if n > 1 {
                    for (f, _) in &chunks {
                        let _ = std::fs::remove_file(f);
                    }
                }
                return Err(e);
            }
        };
        if n > 1 {
            for (f, _) in &chunks {
                let _ = std::fs::remove_file(f);
            }
        }
        Ok(out)
    }

    /// Audit from an optimized video copy (+ the transcript of each part when there is one). Long videos go part by
    /// part over one uploaded file, then the part notes are merged.
    #[allow(clippy::too_many_arguments)]
    pub fn audit_from_video(
        &self,
        video: &Path,
        duration: f64,
        timed: bool,
        transcript_between: &dyn Fn(f64, f64) -> String,
        progress: &dyn Fn(f64, &str),
        cancelled: &dyn Fn() -> bool,
        language: &str,
    ) -> Result<String> {
        progress(0.02, &tr!("audit.video_upload"));
        let f = self.upload(video, "video/mp4", cancelled)?;
        let result = (|| {
            let n = ((duration / VIDEO_PART_SEC).ceil() as usize).max(1);
            let has_transcript = !transcript_between(0.0, duration).trim().is_empty();
            let system = prompts::video_audit_system(timed, has_transcript, n > 1, language);
            let texts: Vec<String> = (0..n).map(|i| transcript_between(i as f64 * VIDEO_PART_SEC, ((i + 1) as f64 * VIDEO_PART_SEC).min(duration))).collect();
            progress(1.0 / (n + 1) as f64, &if n > 1 { tr!("audit.video_part", i = 1, n = n) } else { tr!("audit.video") });
            // the parts of one uploaded file at once
            let (me, file) = (self.clone(), f.clone());
            let mut notes = super::super::parallel(
                n,
                4,
                cancelled,
                &mut |done| progress((done + 1) as f64 / (n + 1) as f64, &if n > 1 { tr!("audit.video_part", i = (done + 1).min(n), n = n) } else { tr!("audit.video") }),
                move |i, stopped| {
                    let (a, b) = (i as f64 * VIDEO_PART_SEC, ((i + 1) as f64 * VIDEO_PART_SEC).min(duration));
                    let mut part = json!({ "file_data": { "file_uri": file.uri, "mime_type": file.mime } });
                    if n > 1 {
                        part["video_metadata"] = json!({ "start_offset": format!("{a:.0}s"), "end_offset": format!("{b:.0}s") });
                    }
                    let contents = vec![json!({ "role": "user", "parts": [part, { "text": prompts::video_audit_prompt(&texts[i], i + 1, n) }] })];
                    let body = me.body(contents, &system, json!({ "temperature": 0.2, "mediaResolution": "MEDIA_RESOLUTION_LOW" }));
                    me.generate(&body, stopped)
                },
            )?;
            let raw = if n == 1 {
                notes.remove(0)
            } else {
                progress(n as f64 / (n + 1) as f64, &tr!("audit.video_merge"));
                let (me, joined, merge) = (self.clone(), notes.join("\n\n---\n\n"), prompts::merge_system(timed, language));
                super::super::cancellable(cancelled, move || me.generate_text(&joined, &merge))?
            };
            Ok(clean_output(&raw, Some(duration), timed))
        })();
        self.delete(&f);
        result
    }
}

impl Chat for Gemini {
    fn provider(&self) -> Provider {
        Provider::Gemini
    }
    fn model(&self) -> &str {
        &self.model
    }

    fn chat(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image]) -> Result<String> {
        self.generate(&self.body(Self::contents(messages, images), system, json!({ "temperature": temperature })), &|| false)
    }

    fn stream_chat(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image], on_piece: &mut dyn FnMut(&str)) -> Result<()> {
        let body = self.body(Self::contents(messages, images), system, json!({ "temperature": temperature }));
        let url = format!("{API}/v1beta/models/{}:streamGenerateContent?alt=sse", self.model);
        stream_with_retry(
            "Gemini",
            |emit| {
                let resp = check(http(900).post(&url).header("x-goog-api-key", &self.key).json(&body).send()?, "Gemini")?;
                for line in lines(resp) {
                    let line = line?;
                    let Some(data) = line.strip_prefix("data:") else { continue };
                    let Ok(event) = serde_json::from_str::<Value>(data.trim()) else { continue };
                    let t = text_of(&event);
                    if !t.is_empty() {
                        emit(&t);
                    }
                }
                Ok(())
            },
            on_piece,
        )
    }
}
