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
  <a href="README.md">English</a> · <b>Norsk</b>
</p>

---

Tar et opptak av en forelesning eller screencast, kutter stillhet, transkriberer og skriver korte notater med klikkbare tidskoder. Etterpå kan du stille spørsmål på tvers av leksjoner og hoppe rett til stedet i videoen der svaret er. Kjører på din egen maskin, videoen blir der.

Laget for mine egne programmeringskurs. Delt som det er – ingen roadmap, ingen løfter om support.

## Hva den gjør

- **Kutter stillhet** – lyd og video kuttes på samme bilder, så de holder seg synkronisert
- **Transkriberer** – Whisper på din GPU/CPU, eller Gemini i skyen (bare lyd)
- **Skriver notater** – DeepSeek, Gemini, ChatGPT, Claude eller en lokal modell (Ollama, LM Studio). Notatene har `[MM:SS]`-tidskoder du kan klikke på
- **Svarer med lenker** – spør én leksjon eller hele kurset, svaret peker til riktig øyeblikk ("Leksjon 2 · 04:15")
- **MCP-server** – Claude Desktop / Claude Code kan lese leksjonene og skrive notater via MCP
- **YouTube** – søk, se og last ned forelesninger (yt-dlp, opptil 1080p)
- **Arbeidsflate** – spiller med markører, synkronisert transkripsjon, notatbøker, Markdown-dagbok, eksport til Obsidian
- **Oppdateringer** – nye versjoner kommer inne i appen, feiler en, kommer den forrige tilbake

## Installer

1. Last ned ZIP (**Code → Download ZIP**) eller `git clone https://github.com/MARBORZ/lecture-studio.git`
2. Åpne `setups` → `macos` eller `windows`
3. Kjør **Setup** (`Setup.cmd` på Windows). På Mac første gang: høyreklikk → Åpne, appen er ikke notarisert

Setup installerer det som mangler (uv, FFmpeg, Node.js, Homebrew på Mac), tar 5–15 min og legger **Lecture Studio** på skrivebordet. På Mac kan du også ta **Lecture-Studio-Setup.zip** fra [Releases](https://github.com/MARBORZ/lecture-studio/releases) – grensesnittet er ferdig bygget der.

AI settes opp i **Settings → AI**: en API-nøkkel, Claude via MCP, eller helt lokalt med [Ollama](https://ollama.com) (`ollama pull qwen3:8b`). Kutting og Whisper fungerer uten AI.

Slette: **Settings → Interface → Delete Lecture Studio**, eller `setups` → **Uninstall**. Leksjonene blir værende hvis du ikke huker av "Delete lessons too".

## Personvern

- Video behandles lokalt. Skymodeller får bare lyd (Gemini-transkripsjon) eller tekst
- Eneste unntak er valgfri "audit from video" – Gemini får en 480p-kopi for å lese kode på skjermen
- API-nøkler lagres bare på din maskin
- Med Whisper + lokal modell forlater ingenting maskinen

## Krav

| | macOS | Windows |
|---|---|---|
| System | Apple Silicon anbefales | Windows 10 / 11 |
| Rask transkripsjon | Apple GPU (MLX) | NVIDIA GPU (CUDA) |
| Innstillinger, logger | `~/Library/Application Support/Lecture Studio` | `%APPDATA%\Lecture Studio` |

Testet på Windows 11 med RTX 3080. Ingen installer for Linux.

## Utvikling

```bash
uv sync && uv run uvicorn backend.main:app --port 3000 --reload
npm --prefix frontend run dev
uv run pytest && uv run ruff check . && npm --prefix frontend run lint
```

FastAPI, Faster-Whisper, Silero VAD, FFmpeg, React 19, Vite, Tailwind 4. Arkitektur og release-notater i [docs/](docs/README.md).

## Lisens

[MIT](LICENSE)
