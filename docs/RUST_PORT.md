# Lecture Studio in Rust — port plan

The Python + Vite app becomes one native app: **Tauri 2** with a **Rust core**. The React interface stays; it talks to
the same REST API (`/api/...`), now served by an embedded **axum** server inside the app, so the frontend changes very
little and every feature moves over one to one. The Python version keeps shipping until the Rust one reaches parity.

Decisions (2026-12-13): Tauri + the current React UI; macOS and Windows; unsigned for now (signing and notarization
when there is an Apple Developer account); after parity, features borrowed from similar apps (NotebookLM and the like).

## Layout

```
Cargo.toml              workspace
crates/core/            domain: settings + paths, storage (notebook_db.json), timeline, models, diary, chats,
                        media (FFmpeg), VAD, transcription, AI providers + prompts, pipeline, jobs
crates/server/          axum: the REST API the React app already calls, SSE job stream, static UI
crates/mcp/             the MCP server (stdio), on the same core — the lecture_* tools unchanged
src-tauri/              the app: window, menu, tray, sidecars (ffmpeg, yt-dlp), updater, bundle (.app/.dmg, .msi)
frontend/               the React UI (unchanged, built into the app)
```

## Compatibility

Same files, read in place, no migration step: `settings.json` in the settings home, `notebook_db.json` and its lock
file, `output/<job_id>/` artifacts (`segments.json` canonical, derived txt/srt), `diary/<category>/*.md`, chats and
attachments, covers. The lock file stays an advisory flock, so the Python MCP server and the Rust app can share a library
during the transition.

## Engines

| Python | Rust |
|---|---|
| FastAPI + uvicorn | axum + tokio |
| faster-whisper / MLX Whisper | whisper.cpp via `whisper-rs` (Metal on Apple Silicon, CUDA on Windows, CPU) |
| Silero VAD (torch/onnx) | Silero ONNX via `ort` |
| FFmpeg via subprocess | bundled FFmpeg sidecar, same arguments |
| httpx providers | `reqwest` with streaming (SSE / NDJSON) |
| mcp (Python SDK) | `rmcp` |
| yt-dlp (pip) | bundled yt-dlp sidecar |
| uv / npm / launchers / Setup.app | the .app / .dmg / Windows installer; Tauri updater on GitHub releases |

## Phases

0. **Scaffold** — workspace, Tauri window loading the built UI from the embedded server, `/api/health`.
1. **Data** — settings (schema, defaults, old-key migration), paths, storage, projects, lessons, diary, covers, chats,
   bookmarks. The library, lesson pages and the diary work against Rust.
2. **Media and pipeline** — FFmpeg wrappers, VAD, Whisper, job registry + SSE, uploads, steps (parallel video +
   recognition), export, re-transcription.
3. **AI** — prompts (verbatim from prompts.py), six providers with streaming, audit, context window and compaction,
   assistant (streamed answers, sessions, attachments with text extraction), Gemini video audit.
4. **System** — compute status, updates (Tauri updater), feedback relay, MCP connect, videos (yt-dlp), hotkeys,
   uninstall becomes "move the app to the Trash".
5. **MCP** — the ten lecture_* tools in Rust.
6. **Packaging** — sidecars per platform, Whisper model download on first run, .dmg and Windows installer, CI builds.
7. **Parity and bugs** — the Python test suite as the spec, ported per phase; a bug pass; then the release that replaces
   the Python app. After that: features from similar apps.
