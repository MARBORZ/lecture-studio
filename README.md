<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner/banner-dark-en.gif">
    <source media="(prefers-color-scheme: light)" srcset="assets/banner/banner-light-en.gif">
    <img alt="Lecture Studio — hours of lectures, minutes to study" src="assets/banner/banner-light-en.gif" width="100%">
  </picture>
</p>

<p align="center">
  Turn hours of recorded lectures into something you can study in minutes.<br>
  Local and private, for macOS and Windows.<br>
  <sub>Alpha: it works, but expect rough edges. Report bugs with the Feedback button in the app.</sub>
</p>

<p align="center">
  <b>English</b> · <a href="README.no.md">Norsk</a>
</p>

---

Takes a recorded lecture or screencast, cuts the silence, transcribes it and writes short notes with clickable timecodes. Then you can ask questions across lessons and jump to the moment in the video where the answer is. Runs on your computer, video stays there.

Built for my own programming courses. Shared as is – no roadmap, no support promise.

## What it does

- **Cuts silence** – sound and video cut at the same frames, so they stay in sync
- **Transcribes** – Whisper on your GPU/CPU, or Gemini in the cloud (only sound)
- **Writes notes** – DeepSeek, Gemini, ChatGPT, Claude or a local model (Ollama, LM Studio). Notes have `[MM:SS]` timecodes you can click
- **Answers with links** – ask one lesson or whole course, answer points to the exact moment ("Lesson 2 · 04:15")
- **MCP server** – Claude Desktop / Claude Code can read the lessons and write notes through MCP
- **YouTube** – search, watch and download lectures (yt-dlp, up to 1080p)
- **Workspace** – player with marks, synced transcript, notebooks, Markdown diary, export to Obsidian
- **Updates** – new versions come inside the app, if one fails the previous comes back

## Install

1. Download ZIP (**Code → Download ZIP**) or `git clone https://github.com/MARBORZ/lecture-studio.git`
2. Open `setups` → `macos` or `windows`
3. Run **Setup** (`Setup.cmd` on Windows). On Mac first time: right-click → Open, app is not notarized

Setup installs what is missing (uv, FFmpeg, Node.js, Homebrew on Mac), takes 5–15 min and puts **Lecture Studio** on the Desktop. On Mac you can also take **Lecture-Studio-Setup.zip** from [Releases](https://github.com/MARBORZ/lecture-studio/releases) – interface is already built there.

AI is set up in **Settings → AI**: an API key, Claude through MCP, or fully local with [Ollama](https://ollama.com) (`ollama pull qwen3:8b`). Cutting and Whisper work without any AI.

To delete: **Settings → Interface → Delete Lecture Studio**, or `setups` → **Uninstall**. Lessons stay unless you tick "Delete lessons too".

## Privacy

- Video is processed locally. Cloud models get only sound (Gemini transcription) or text
- Only exception is opt-in "audit from video" – Gemini gets a 480p copy to read code on screen
- API keys are stored only on your computer
- With Whisper + local model nothing leaves the machine

## Requirements

| | macOS | Windows |
|---|---|---|
| System | Apple Silicon recommended | Windows 10 / 11 |
| Fast transcription | Apple GPU (MLX) | NVIDIA GPU (CUDA) |
| Settings, logs | `~/Library/Application Support/Lecture Studio` | `%APPDATA%\Lecture Studio` |

Tested on Windows 11 with RTX 3080. No Linux installer.

## Development

```bash
uv sync && uv run uvicorn backend.main:app --port 3000 --reload
npm --prefix frontend run dev
uv run pytest && uv run ruff check . && npm --prefix frontend run lint
```

FastAPI, Faster-Whisper, Silero VAD, FFmpeg, React 19, Vite, Tailwind 4. Architecture and release notes in [docs/](docs/README.md).

## License

[MIT](LICENSE)
