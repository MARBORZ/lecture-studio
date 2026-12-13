//! /api/settings: the view the UI reads (keys only as hints), patches, hotkey checks, the data folder.

use axum::extract::Json;
use axum::extract::Path;
use axum::routing::{get, post, put};
use ls_core::ai;
use axum::Router;
use ls_core::claude;
use ls_core::config;
use ls_core::hotkeys;
use ls_core::settings::{self, AppSettings, Provider, SettingsPatch, store};
use ls_core::tr;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult, blocking};

pub fn router() -> Router {
    Router::new()
        .route("/api/settings", get(get_settings).patch(patch_settings))
        .route("/api/settings/hotkeys/check", post(check_hotkey))
        .route("/api/settings/check-path", post(check_path))
        .route("/api/settings/data-dir", post(change_data_dir))
        .route("/api/settings/compute", get(compute))
        .route("/api/settings/providers", get(providers))
        .route("/api/settings/prompts", get(prompts))
        .route("/api/settings/prompts/{key}", put(save_prompt).delete(reset_prompt))
        .route("/api/settings/test-key", post(test_key))
        .route("/api/settings/local/check", post(check_local))
        .route("/api/settings/claude-code/login", post(claude_code_login))
}

fn key_status(s: &AppSettings, p: Provider) -> Value {
    let stored = s.ai.key(p).to_string();
    let env = settings::env_name(p).and_then(|n| std::env::var(n).ok()).unwrap_or_default();
    let (key, source) = if !stored.is_empty() { (stored, "settings") } else if !env.is_empty() { (env, "env") } else { (String::new(), "none") };
    let chars: Vec<char> = key.chars().collect();
    let hint = if chars.len() > 10 {
        format!("{}…{}", chars[..3].iter().collect::<String>(), chars[chars.len() - 4..].iter().collect::<String>())
    } else {
        String::new()
    };
    json!({ "source": source, "hint": hint })
}

/// What the UI reads: never a full key.
pub fn view() -> Value {
    let s = store::get();
    let p = s.paths();
    let effective: std::collections::BTreeMap<String, String> = hotkeys::effective(&s.hotkeys).into_iter().collect();
    let hotkeys: Vec<Value> = hotkeys::ACTIONS
        .iter()
        .map(|(id, scope, default)| json!({ "id": id, "scope": scope, "default": default, "combo": effective[*id] }))
        .collect();
    let a = &s.ai;
    json!({
        "ui_language": s.ui_language, "onboarding_done": s.onboarding_done, "theme": s.theme, "text_scale": s.text_scale,
        "boot_animation": s.boot_animation, "video_terms_accepted": s.video_terms_accepted, "beta_updates": s.beta_updates,
        "queue_limit": s.queue_limit, "compute": s.compute,
        "paths": {
            "data_dir": p.data_dir, "export_dir": s.export_dir, "app_home": config::app_home(), "db_file": p.db(),
            "output_dir": p.output(), "temp_dir": p.temp(), "logs_dir": config::logs_dir(),
        },
        "ai": {
            "deepseek_key": key_status(&s, Provider::Deepseek), "gemini_key": key_status(&s, Provider::Gemini),
            "openai_key": key_status(&s, Provider::Openai), "anthropic_key": key_status(&s, Provider::Anthropic),
            "deepseek_model": a.deepseek_model, "gemini_model": a.gemini_model, "openai_model": a.openai_model,
            "anthropic_model": a.anthropic_model, "claude_code_model": a.claude_code_model,
            "claude_code": { "installed": claude::claude_bin().is_some(), "signed_in": claude::signed_in() },
            "whisper_model": a.whisper_model, "local_base_url": a.local_base_url, "local_model": a.local_model,
            "local_thinking": a.local_thinking, "assistant_provider": a.assistant_provider, "context_tokens": a.context_tokens,
        },
        "pipeline": s.pipeline,
        "hotkeys": hotkeys,
    })
}

async fn get_settings() -> ApiResult<Json<Value>> {
    blocking(|| Ok(Json(view()))).await
}

fn hotkey_detail(p: &hotkeys::Problem) -> Value {
    let code = serde_json::to_value(p.code).unwrap();
    json!({ "message": tr!(&format!("hotkey.{}", code.as_str().unwrap())), "code": code, "action": p.action, "other": p.other })
}

async fn patch_settings(Json(patch): Json<SettingsPatch>) -> ApiResult<Json<Value>> {
    blocking(move || {
        patch.validate().map_err(ApiError::unprocessable)?;
        if let Some(tokens) = patch.ai.as_ref().and_then(|a| a.context_tokens.as_ref()) {
            let values = serde_json::to_value(tokens).unwrap();
            ai::check_context_tokens(values.as_object().unwrap()).map_err(ApiError::unprocessable)?;
        }
        let next = patch.apply(store::get()).map_err(|p| ApiError::unprocessable(hotkey_detail(&p)))?;
        store::save(next)?;
        Ok(Json(view()))
    })
    .await
}

#[derive(Deserialize)]
struct HotkeyCheckRequest {
    action: String,
    combo: String,
}

async fn check_hotkey(Json(req): Json<HotkeyCheckRequest>) -> Json<Value> {
    let s = store::get();
    let norm = hotkeys::normalize(&req.combo).unwrap_or(req.combo.clone());
    match hotkeys::check(&req.action, &req.combo, &s.hotkeys, hotkeys::IS_MAC) {
        None => Json(json!({ "ok": true, "combo": norm, "problem": null, "other": "" })),
        Some(p) => Json(json!({ "ok": false, "combo": p.combo, "problem": p.code, "other": p.other })),
    }
}

#[derive(Deserialize)]
struct PathRequest {
    path: String,
}

fn path_check(path: &str) -> Value {
    let p = std::path::PathBuf::from(settings::expand(path));
    let (exists, is_dir) = (p.exists(), p.is_dir());
    let mut out = json!({ "path": p, "exists": exists, "is_dir": is_dir, "writable": false, "has_library": false, "lesson_count": 0, "error": "" });
    if exists && !is_dir {
        out["error"] = json!(tr!("path.is_file"));
        return out;
    }
    let probe = if exists { Some(p.clone()) } else { p.ancestors().find(|a| a.exists()).map(|a| a.to_path_buf()) };
    let writable = probe.is_some_and(|d| {
        let test = d.join(format!(".ls-write-{}", std::process::id()));
        let ok = std::fs::write(&test, b"").is_ok();
        let _ = std::fs::remove_file(test);
        ok
    });
    out["writable"] = json!(writable);
    if !writable {
        out["error"] = json!(tr!("path.no_write"));
    }
    if let Some(db) = is_dir.then(|| ls_core::fs::read_json::<Value>(&p.join(settings::DB_FILENAME))).flatten().filter(Value::is_object) {
        out["has_library"] = json!(true);
        out["lesson_count"] = json!(db.get("lessons").map_or(0, |l| l.as_array().map_or_else(|| l.as_object().map_or(0, |o| o.len()), |a| a.len())));
    }
    out
}

async fn check_path(Json(req): Json<PathRequest>) -> Json<Value> {
    Json(path_check(&req.path))
}

#[derive(Deserialize)]
struct DataDirChange {
    path: String,
    #[serde(default)]
    mode: String,
}

/// Switch the data folder; "move" carries the library there (refused while jobs run — checked once jobs exist).
async fn change_data_dir(Json(req): Json<DataDirChange>) -> ApiResult<Json<Value>> {
    blocking(move || {
        let check = path_check(&req.path);
        if let Some(e) = check["error"].as_str().filter(|e| !e.is_empty()) {
            return Err(ApiError::bad(e));
        }
        let target = std::path::PathBuf::from(check["path"].as_str().unwrap());
        let source = store::paths();
        if target == source.data_dir {
            return Ok(Json(view()));
        }
        if req.mode == "move" {
            if check["has_library"].as_bool() == Some(true) {
                return Err(ApiError::bad(tr!("path.library_exists")));
            }
            std::fs::create_dir_all(&target)?;
            for src in source.movable().into_iter().filter(|p| p.exists()) {
                let dest = target.join(src.file_name().unwrap());
                if std::fs::rename(&src, &dest).is_err() {
                    copy_tree(&src, &dest)?; // another disk: copy, then remove
                    if src.is_dir() { std::fs::remove_dir_all(&src)? } else { std::fs::remove_file(&src)? }
                }
            }
            let _ = std::fs::remove_dir_all(source.temp());
        }
        let next = store::update(|s| s.data_dir = target.to_string_lossy().into_owned())?;
        next.paths().ensure()?;
        Ok(Json(view()))
    })
    .await
}

fn copy_tree(src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dest)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dest.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dest).map(|_| ())
    }
}

/// What local transcription runs on now and why.
async fn compute() -> Json<Value> {
    let c = store::get().compute;
    let plan = ls_core::compute::plan(c.device, c.cpu_threads, c.quiet);
    let gpu = ls_core::compute::gpu();
    Json(json!({
        "preference": c.device, "backend": plan.backend, "gpu_name": gpu.as_ref().map(|g| g.1.clone()).unwrap_or_default(),
        "gpu_available": gpu.is_some(), "reason": plan.reason, "failure": ls_core::compute::failure(), "threads": plan.threads,
        "cores": ls_core::compute::cores(), "logical_cores": ls_core::compute::logical_cores(),
    }))
}

async fn providers() -> ApiResult<Json<Value>> {
    blocking(|| Ok(Json(ai::providers_view()))).await
}

async fn prompts() -> Json<Value> {
    Json(ai::prompts::view())
}

#[derive(Deserialize)]
struct PromptUpdate {
    value: String,
}

async fn save_prompt(Path(key): Path<String>, Json(req): Json<PromptUpdate>) -> ApiResult<Json<Value>> {
    if !ai::prompts::is_block(&key) {
        return Err(ApiError::not_found(tr!("settings.unknown_prompt")));
    }
    let same = req.value.trim() == ai::prompts::default_of(&key).trim();
    ai::prompts::set(&key, if same { None } else { Some(req.value) })?;
    Ok(Json(ai::prompts::view()))
}

async fn reset_prompt(Path(key): Path<String>) -> ApiResult<Json<Value>> {
    if !ai::prompts::is_block(&key) {
        return Err(ApiError::not_found(tr!("settings.unknown_prompt")));
    }
    ai::prompts::set(&key, None)?;
    Ok(Json(ai::prompts::view()))
}

#[derive(Deserialize)]
struct KeyTest {
    provider: String,
}

/// One tiny completion to prove the key and model work.
async fn test_key(Json(req): Json<KeyTest>) -> ApiResult<Json<Value>> {
    blocking(move || {
        let p = ai::parse_provider(&req.provider).map_err(ApiError::bad)?;
        let model = store::get().ai.model(p).to_string();
        let result = ai::get(p, None).and_then(|c| c.generate_text("Reply with one word: ok", "").map(|_| c.model().to_string()).map_err(|e| e.to_string()));
        Ok(Json(match result {
            Ok(model) => json!({ "ok": true, "model": model, "error": null }),
            Err(e) => json!({ "ok": false, "model": model, "error": e.chars().take(300).collect::<String>() }),
        }))
    })
    .await
}

#[derive(Deserialize)]
struct LocalCheck {
    #[serde(default)]
    base_url: String,
}

/// Is a local model server (Ollama, LM Studio) answering at this address, and which models does it have.
async fn check_local(Json(req): Json<LocalCheck>) -> ApiResult<Json<Value>> {
    blocking(move || {
        let url = if req.base_url.trim().is_empty() { store::get().ai.local_base_url } else { req.base_url };
        Ok(Json(ai::providers::local::inspect(&url)))
    })
    .await
}

/// A terminal with the user's own `claude` and its sign-in (Anthropic's flow; the app reads nothing of it).
async fn claude_code_login() -> ApiResult<Json<Value>> {
    blocking(|| ls_core::claude::open_sign_in().map(|_| Json(json!({ "ok": true }))).map_err(ApiError::bad)).await
}
