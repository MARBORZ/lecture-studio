//! User settings, persisted to `<app home>/settings.json` — the same file and shape the Python app reads and writes.
//! Unknown fields are dropped on save (as pydantic does); out-of-range numbers are clamped instead of refused, so a
//! settings file edited by hand never stops the app from starting.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TEXT_SCALE: (i64, i64) = (80, 150);
pub const QUEUE_LIMIT: (i64, i64, i64) = (1, 10, 100); // min, default, max: jobs waiting + running

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuditMode {
    #[default]
    SrtTimecodes,
    CleanSummary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VideoResolution {
    #[default]
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "original")]
    Original,
}

/// openai = ChatGPT, anthropic = Claude by API key, claude_code = Claude on the user's plan through their own
/// `claude`, local = Ollama / LM Studio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Deepseek,
    Gemini,
    Openai,
    Anthropic,
    ClaudeCode,
    Local,
}

impl Provider {
    pub const ALL: [Provider; 6] = [Self::Deepseek, Self::Gemini, Self::Openai, Self::Anthropic, Self::ClaudeCode, Self::Local];
    pub const KEYED: [Provider; 4] = [Self::Deepseek, Self::Gemini, Self::Openai, Self::Anthropic];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deepseek => "deepseek",
            Self::Gemini => "gemini",
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::ClaudeCode => "claude_code",
            Self::Local => "local",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UiLanguage {
    #[default]
    Ru,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

/// The audit's language: the interface's, the recording's, or a fixed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OutputLanguage {
    #[default]
    Interface,
    Recording,
    Ru,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Transcriber {
    #[default]
    Whisper,
    Gemini,
    None,
}

/// A provider, or no audit at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuditProvider {
    #[default]
    Deepseek,
    Gemini,
    Openai,
    Anthropic,
    ClaudeCode,
    Local,
    None,
}

impl AuditProvider {
    pub fn provider(self) -> Option<Provider> {
        Some(match self {
            Self::Deepseek => Provider::Deepseek,
            Self::Gemini => Provider::Gemini,
            Self::Openai => Provider::Openai,
            Self::Anthropic => Provider::Anthropic,
            Self::ClaudeCode => Provider::ClaudeCode,
            Self::Local => Provider::Local,
            Self::None => return None,
        })
    }
}

/// video = Gemini watches an optimized copy (costs more, sees the screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AuditSource {
    #[default]
    Transcript,
    Video,
}

/// clean — jump-cut video (pauses cut like the audio); without cut_silence it is "compressed".
/// compressed — the whole video re-encoded smaller (H.264), nothing cut.
/// original — the file itself, untouched (Eco: a path on disk stays where it is; an upload moves into the lesson);
///            implies cut_silence = false and no separate audio file.
/// none — sound only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VideoOutput {
    #[default]
    Clean,
    Compressed,
    Original,
    None,
}

/// Processing options, one field per step. Every job starts from these and may override any field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineDefaults {
    pub cut_silence: bool,
    pub min_silence_ms: i64,
    pub speech_pad_ms: i64,
    pub vad_threshold: f64,
    pub enhance_audio: bool,
    pub video: VideoOutput,
    pub video_resolution: VideoResolution,
    pub video_crf: i64,
    pub transcriber: Transcriber,
    pub language: String,
    pub custom_vocabulary: String,
    pub audit: AuditProvider,
    pub audit_source: AuditSource,
    pub audit_mode: AuditMode,
    pub output_language: OutputLanguage,
}

impl Default for PipelineDefaults {
    fn default() -> Self {
        Self {
            cut_silence: true,
            min_silence_ms: 800,
            speech_pad_ms: 250,
            vad_threshold: 0.5,
            enhance_audio: false,
            video: VideoOutput::Clean,
            video_resolution: VideoResolution::P1080,
            video_crf: 26,
            transcriber: Transcriber::Whisper,
            language: "auto".into(),
            custom_vocabulary: String::new(),
            audit: AuditProvider::Deepseek,
            audit_source: AuditSource::Transcript,
            audit_mode: AuditMode::SrtTimecodes,
            output_language: OutputLanguage::Interface,
        }
    }
}

impl PipelineDefaults {
    /// From JSON that may be a settings file of 1.x before 1.4 (one "mode" for transcription and audit, video on/off).
    pub fn from_value(mut v: Value) -> Self {
        if let Value::Object(map) = &mut v {
            if map.contains_key("mode") || map.contains_key("clean_video") || map.contains_key("generate_audit") {
                let mode = map.remove("mode").and_then(|m| m.as_str().map(String::from)).unwrap_or_else(|| "deepseek".into());
                let generate = map.remove("generate_audit").and_then(|g| g.as_bool()).unwrap_or(true);
                let clean = map.remove("clean_video").and_then(|c| c.as_bool()).unwrap_or(true);
                let transcriber = match mode.as_str() {
                    "gemini" => "gemini",
                    "audio_only" => "none",
                    _ => "whisper",
                };
                let audit = if mode == "audio_only" || !generate { "none" } else if mode == "gemini" { "gemini" } else { "deepseek" };
                map.entry("transcriber").or_insert(transcriber.into());
                map.entry("audit").or_insert(audit.into());
                map.entry("video").or_insert(if clean { "clean" } else { "none" }.into());
            }
        }
        let mut p: Self = serde_json::from_value(v).unwrap_or_default();
        p.normalize();
        p
    }

    /// Ranges, then combinations that cannot work made to: the result is what will actually run.
    pub fn normalize(&mut self) {
        self.min_silence_ms = self.min_silence_ms.clamp(100, 5000);
        self.speech_pad_ms = self.speech_pad_ms.clamp(0, 1000);
        self.vad_threshold = self.vad_threshold.clamp(0.1, 0.95);
        self.video_crf = self.video_crf.clamp(18, 36);
        if self.video == VideoOutput::Original {
            self.cut_silence = false; // the file's own timeline
        }
        if self.video == VideoOutput::Clean && !self.cut_silence {
            self.video = VideoOutput::Compressed;
        }
        let video_audit_impossible =
            self.audit_source == AuditSource::Video && (self.audit != AuditProvider::Gemini || self.video == VideoOutput::None);
        if self.audit == AuditProvider::None || video_audit_impossible {
            self.audit_source = AuditSource::Transcript; // video analysis needs Gemini and a video
        }
        if self.transcriber == Transcriber::None && self.audit_source == AuditSource::Transcript {
            self.audit = AuditProvider::None; // nothing to write an audit from
        }
    }

    pub fn keeps_audio_file(&self) -> bool {
        self.video != VideoOutput::Original
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub deepseek_api_key: String,
    pub gemini_api_key: String,
    pub openai_api_key: String,
    pub anthropic_api_key: String,
    pub deepseek_model: String,
    pub gemini_model: String,
    pub openai_model: String,
    pub anthropic_model: String,
    pub claude_code_model: String,
    pub whisper_model: String,
    pub local_base_url: String,
    pub local_model: String,
    pub local_thinking: bool,
    pub assistant_provider: Provider,
    /// The assistant's window per provider, in tokens; a missing provider uses its default.
    pub context_tokens: BTreeMap<Provider, i64>,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            deepseek_api_key: String::new(),
            gemini_api_key: String::new(),
            openai_api_key: String::new(),
            anthropic_api_key: String::new(),
            deepseek_model: "deepseek-chat".into(),
            gemini_model: "gemini-3.5-flash".into(),
            openai_model: "gpt-5-mini".into(),
            anthropic_model: "claude-sonnet-5-5".into(),
            claude_code_model: "sonnet".into(),
            whisper_model: "large-v3-turbo".into(),
            local_base_url: "http://127.0.0.1:11434/v1".into(),
            local_model: String::new(),
            local_thinking: false,
            assistant_provider: Provider::Deepseek,
            context_tokens: BTreeMap::new(),
        }
    }
}

impl AiSettings {
    pub fn key(&self, p: Provider) -> &str {
        match p {
            Provider::Deepseek => &self.deepseek_api_key,
            Provider::Gemini => &self.gemini_api_key,
            Provider::Openai => &self.openai_api_key,
            Provider::Anthropic => &self.anthropic_api_key,
            Provider::ClaudeCode | Provider::Local => "",
        }
    }

    pub fn model(&self, p: Provider) -> &str {
        match p {
            Provider::Deepseek => &self.deepseek_model,
            Provider::Gemini => &self.gemini_model,
            Provider::Openai => &self.openai_model,
            Provider::Anthropic => &self.anthropic_model,
            Provider::ClaudeCode => &self.claude_code_model,
            Provider::Local => &self.local_model,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ComputePreference {
    #[default]
    Auto,
    Gpu,
    Cpu,
}

/// Where local models (Whisper) run. auto = the GPU when there is a usable one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ComputeSettings {
    pub device: ComputePreference,
    /// 0 = every physical core (half of them when quiet).
    pub cpu_threads: i64,
    /// Less noise and heat: half the cores, FFmpeg at low priority, video and recognition one by one.
    pub quiet: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    pub data_dir: String,
    pub export_dir: String,
    pub ui_language: UiLanguage,
    /// First-run tutorial passed (false: the UI shows it before anything else).
    pub onboarding_done: bool,
    pub theme: Theme,
    /// % of the base size of reading text.
    pub text_scale: i64,
    /// The boot mark loops at least once on every start; off = the app opens when ready.
    pub boot_animation: bool,
    /// The one-time "download only what you have rights to" (Videos tab).
    pub video_terms_accepted: bool,
    /// Offer pre-releases too, not only releases.
    pub beta_updates: bool,
    pub queue_limit: i64,
    pub compute: ComputeSettings,
    pub ai: AiSettings,
    pub pipeline: PipelineDefaults,
    /// Overrides of the editable prompt blocks only.
    pub prompts: BTreeMap<String, String>,
    /// Hotkey overrides only; "" = off.
    pub hotkeys: BTreeMap<String, String>,
}

impl AppSettings {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_string_lossy().into_owned(),
            export_dir: String::new(),
            ui_language: UiLanguage::Ru,
            onboarding_done: false,
            theme: Theme::System,
            text_scale: 100,
            boot_animation: true,
            video_terms_accepted: false,
            beta_updates: false,
            queue_limit: QUEUE_LIMIT.1,
            compute: ComputeSettings::default(),
            ai: AiSettings::default(),
            pipeline: PipelineDefaults::default(),
            prompts: BTreeMap::new(),
            hotkeys: BTreeMap::new(),
        }
    }

    /// Whatever the file holds, made valid: missing fields take their defaults, a broken value its default too.
    pub fn from_value(v: &Value, default_data_dir: &Path) -> Self {
        let mut s = Self::new(default_data_dir);
        let Value::Object(map) = v else { return s };
        macro_rules! take {
            ($field:ident) => {
                if let Some(x) = map.get(stringify!($field)).and_then(|x| serde_json::from_value(x.clone()).ok()) {
                    s.$field = x;
                }
            };
        }
        take!(data_dir);
        take!(export_dir);
        take!(ui_language);
        take!(onboarding_done);
        take!(theme);
        take!(text_scale);
        take!(boot_animation);
        take!(video_terms_accepted);
        take!(beta_updates);
        take!(queue_limit);
        take!(compute);
        take!(ai);
        take!(prompts);
        take!(hotkeys);
        if let Some(p) = map.get("pipeline") {
            s.pipeline = PipelineDefaults::from_value(p.clone());
        }
        s.normalize();
        s
    }

    pub fn normalize(&mut self) {
        self.text_scale = self.text_scale.clamp(TEXT_SCALE.0, TEXT_SCALE.1);
        self.queue_limit = self.queue_limit.clamp(QUEUE_LIMIT.0, QUEUE_LIMIT.2);
        self.compute.cpu_threads = self.compute.cpu_threads.clamp(0, 256);
        self.pipeline.normalize();
    }

    pub fn paths(&self) -> Paths {
        Paths::new(PathBuf::from(&self.data_dir))
    }
}

pub const DB_FILENAME: &str = "notebook_db.json";

/// Every data location, derived from one data_dir. Nothing else builds paths under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub data_dir: PathBuf,
}

impl Paths {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }
    pub fn db(&self) -> PathBuf {
        self.data_dir.join(DB_FILENAME)
    }
    /// Held while notebook_db.json is rewritten, by the app and the MCP server alike.
    pub fn db_lock(&self) -> PathBuf {
        self.data_dir.join(format!("{DB_FILENAME}.lock"))
    }
    /// Rewritten by the MCP server after it changes the library; the running app reloads what is open.
    pub fn library_signal(&self) -> PathBuf {
        self.data_dir.join("library_changed")
    }
    pub fn output(&self) -> PathBuf {
        self.data_dir.join("output")
    }
    pub fn temp(&self) -> PathBuf {
        self.data_dir.join("temp")
    }
    pub fn diary(&self) -> PathBuf {
        self.data_dir.join("diary")
    }
    pub fn attachments(&self) -> PathBuf {
        self.data_dir.join("attachments")
    }
    pub fn covers(&self) -> PathBuf {
        self.data_dir.join("covers")
    }
    /// Assistant sessions: <id>/context/session.json and <id>/local_session_src/ (its files).
    pub fn sessions(&self) -> PathBuf {
        self.data_dir.join("sessions")
    }
    /// Videos downloaded in the Videos tab, before the Studio makes lessons of them.
    pub fn downloads(&self) -> PathBuf {
        self.data_dir.join("downloads")
    }
    /// Finished jobs: the Studio's history survives restarts.
    pub fn job_history(&self) -> PathBuf {
        self.data_dir.join("job_history.json")
    }
    pub fn lesson_dir(&self, job_id: &str) -> PathBuf {
        self.output().join(job_id)
    }
    /// What "move the library" carries to a new data folder (temp is dropped).
    pub fn movable(&self) -> Vec<PathBuf> {
        vec![self.db(), self.output(), self.diary(), self.attachments(), self.covers(), self.sessions(), self.downloads(), self.job_history()]
    }
    pub fn ensure(&self) -> std::io::Result<&Self> {
        for d in [self.data_dir.clone(), self.output(), self.temp()] {
            std::fs::create_dir_all(d)?;
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn old_settings_are_translated() {
        let p = PipelineDefaults::from_value(json!({"mode": "audio_only", "clean_video": false}));
        assert_eq!((p.transcriber, p.audit, p.video), (Transcriber::None, AuditProvider::None, VideoOutput::None));
        let p = PipelineDefaults::from_value(json!({"mode": "gemini"}));
        assert_eq!((p.transcriber, p.audit, p.video), (Transcriber::Gemini, AuditProvider::Gemini, VideoOutput::Clean));
        let p = PipelineDefaults::from_value(json!({"mode": "whisper", "generate_audit": false}));
        assert_eq!(p.audit, AuditProvider::None);
    }

    #[test]
    fn impossible_combinations_become_what_runs() {
        let p = PipelineDefaults::from_value(json!({"video": "original", "cut_silence": true}));
        assert!(!p.cut_silence);
        let p = PipelineDefaults::from_value(json!({"video": "clean", "cut_silence": false}));
        assert_eq!(p.video, VideoOutput::Compressed);
        let p = PipelineDefaults::from_value(json!({"audit": "deepseek", "audit_source": "video"}));
        assert_eq!(p.audit_source, AuditSource::Transcript);
        let p = PipelineDefaults::from_value(json!({"transcriber": "none", "audit": "deepseek"}));
        assert_eq!(p.audit, AuditProvider::None);
    }

    #[test]
    fn a_broken_file_still_loads() {
        let s = AppSettings::from_value(&json!({"text_scale": 999, "queue_limit": "x", "theme": "neon", "data_dir": "/d"}), Path::new("/x"));
        assert_eq!((s.text_scale, s.queue_limit, s.theme, s.data_dir.as_str()), (150, 10, Theme::System, "/d"));
    }

    #[test]
    fn a_real_python_settings_file_round_trips() {
        let raw = json!({"data_dir": "/Users/x/Lecture Studio", "ai": {"deepseek_api_key": "sk-1", "context_tokens": {"gemini": 400000}},
                         "hotkeys": {"lesson.focus": "KeyG"}, "pipeline": {"language": "ru"}});
        let s = AppSettings::from_value(&raw, Path::new("/x"));
        assert_eq!(s.ai.context_tokens.get(&Provider::Gemini), Some(&400_000));
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(back["ai"]["deepseek_api_key"], "sk-1");
        assert_eq!(back["hotkeys"]["lesson.focus"], "KeyG");
        assert_eq!(back["pipeline"]["video_resolution"], "1080p");
    }
}

/// Settings on disk, read through an mtime cache on every access, so the app and the MCP server see the same values.
pub mod store {
    use std::sync::Mutex;
    use std::time::SystemTime;

    use super::AppSettings;
    use crate::config;
    use crate::fs::{read_json, write_json};

    struct Cache {
        mtime: Option<SystemTime>,
        settings: AppSettings,
    }

    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

    /// Where a fresh install keeps its library (existing installs keep whatever settings.json says).
    pub fn default_data_dir() -> std::path::PathBuf {
        dirs::home_dir().unwrap_or_default().join("Lecture Studio")
    }

    fn mtime() -> Option<SystemTime> {
        std::fs::metadata(config::settings_file()).and_then(|m| m.modified()).ok()
    }

    pub fn get() -> AppSettings {
        let mut cache = CACHE.lock().unwrap();
        let now = mtime();
        if let Some(c) = cache.as_ref().filter(|c| c.mtime == now && now.is_some()) {
            return c.settings.clone();
        }
        let raw: Option<serde_json::Value> = read_json(&config::settings_file());
        let settings = match raw {
            Some(v) => AppSettings::from_value(&v, &default_data_dir()),
            None => {
                let s = AppSettings::new(&default_data_dir());
                let _ = write_json(&config::settings_file(), &s); // first run: the file the next start reads
                s
            }
        };
        *cache = Some(Cache { mtime: mtime(), settings: settings.clone() });
        settings
    }

    pub fn save(mut settings: AppSettings) -> std::io::Result<AppSettings> {
        settings.normalize();
        let mut cache = CACHE.lock().unwrap();
        write_json(&config::settings_file(), &settings)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt; // it holds API keys
            let _ = std::fs::set_permissions(config::settings_file(), std::fs::Permissions::from_mode(0o600));
        }
        *cache = Some(Cache { mtime: mtime(), settings: settings.clone() });
        Ok(settings)
    }

    /// Read-modify-write under the cache lock.
    pub fn update(f: impl FnOnce(&mut AppSettings)) -> std::io::Result<AppSettings> {
        let mut s = get();
        f(&mut s);
        save(s)
    }

    pub fn paths() -> super::Paths {
        get().paths()
    }
}

/// A change from Settings: None = unchanged. Keys: "" clears the stored key (falls back to the environment).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AiPatch {
    pub deepseek_api_key: Option<String>,
    pub gemini_api_key: Option<String>,
    pub openai_api_key: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub deepseek_model: Option<String>,
    pub gemini_model: Option<String>,
    pub openai_model: Option<String>,
    pub anthropic_model: Option<String>,
    pub claude_code_model: Option<String>,
    pub whisper_model: Option<String>,
    pub local_base_url: Option<String>,
    pub local_model: Option<String>,
    pub local_thinking: Option<bool>,
    pub assistant_provider: Option<Provider>,
    /// Merged; a null value = back to the default.
    pub context_tokens: Option<BTreeMap<Provider, Option<i64>>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SettingsPatch {
    pub export_dir: Option<String>,
    pub ui_language: Option<UiLanguage>,
    pub onboarding_done: Option<bool>,
    pub theme: Option<Theme>,
    pub text_scale: Option<i64>,
    pub boot_animation: Option<bool>,
    pub video_terms_accepted: Option<bool>,
    pub beta_updates: Option<bool>,
    pub queue_limit: Option<i64>,
    pub compute: Option<ComputeSettings>,
    pub ai: Option<AiPatch>,
    pub pipeline: Option<Value>,
    /// Merged; null = back to the default, "" = off.
    pub hotkeys: Option<BTreeMap<String, Option<String>>>,
}

impl SettingsPatch {
    /// Ranges the API refuses (as the Python app did) instead of clamping.
    pub fn validate(&self) -> Result<(), String> {
        if self.text_scale.is_some_and(|v| !(TEXT_SCALE.0..=TEXT_SCALE.1).contains(&v)) {
            return Err(format!("text_scale: {}..{}", TEXT_SCALE.0, TEXT_SCALE.1));
        }
        if self.queue_limit.is_some_and(|v| !(QUEUE_LIMIT.0..=QUEUE_LIMIT.2).contains(&v)) {
            return Err(format!("queue_limit: {}..{}", QUEUE_LIMIT.0, QUEUE_LIMIT.2));
        }
        Ok(())
    }

    /// The settings after this change. A hotkey problem refuses the whole patch (nothing is saved).
    pub fn apply(self, mut s: AppSettings) -> Result<AppSettings, crate::hotkeys::Problem> {
        if let Some(v) = self.export_dir {
            s.export_dir = if v.trim().is_empty() { String::new() } else { expand(&v) };
        }
        macro_rules! set {
            ($($f:ident),*) => { $( if let Some(v) = self.$f { s.$f = v; } )* };
        }
        set!(ui_language, onboarding_done, theme, text_scale, boot_animation, video_terms_accepted, beta_updates, queue_limit, compute);
        if let Some(p) = self.pipeline {
            s.pipeline = PipelineDefaults::from_value(p);
        }
        if let Some(h) = self.hotkeys.filter(|h| !h.is_empty()) {
            s.hotkeys = crate::hotkeys::apply(&s.hotkeys, &h, crate::hotkeys::IS_MAC)?;
        }
        if let Some(ai) = self.ai {
            macro_rules! text {
                ($($f:ident),*) => { $( if let Some(v) = ai.$f { s.ai.$f = v.trim().to_string(); } )* };
            }
            text!(deepseek_api_key, gemini_api_key, openai_api_key, anthropic_api_key, deepseek_model, gemini_model, openai_model,
                  anthropic_model, claude_code_model, whisper_model, local_base_url, local_model);
            if let Some(v) = ai.local_thinking {
                s.ai.local_thinking = v;
            }
            if let Some(v) = ai.assistant_provider {
                s.ai.assistant_provider = v;
            }
            for (provider, tokens) in ai.context_tokens.unwrap_or_default() {
                match tokens {
                    Some(t) => s.ai.context_tokens.insert(provider, t),
                    None => s.ai.context_tokens.remove(&provider),
                };
            }
        }
        s.normalize();
        Ok(s)
    }
}

/// "~/x" -> the home folder; other paths as given.
pub fn expand(path: &str) -> String {
    let p = path.trim();
    match p.strip_prefix("~") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest.trim_start_matches(['/', '\\'])).to_string_lossy().into_owned(),
        None => p.to_string(),
    }
}

/// An API key: the stored one, else the environment (DEEPSEEK_API_KEY …).
pub fn api_key(s: &AppSettings, p: Provider) -> String {
    let stored = s.ai.key(p);
    if !stored.is_empty() {
        return stored.to_string();
    }
    env_name(p).and_then(|n| std::env::var(n).ok()).unwrap_or_default()
}

pub fn env_name(p: Provider) -> Option<&'static str> {
    Some(match p {
        Provider::Deepseek => "DEEPSEEK_API_KEY",
        Provider::Gemini => "GEMINI_API_KEY",
        Provider::Openai => "OPENAI_API_KEY",
        Provider::Anthropic => "ANTHROPIC_API_KEY",
        _ => return None,
    })
}
