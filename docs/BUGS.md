# Bugs found during the Rust port

Each entry: what goes wrong, how it was found or measured, and where it is fixed. "Python" = the shipping app
(1.0.0-alpha.21), "Rust" = the port.

## B1. The jump-cut video takes hours on long lectures (high)

`core/media/video.py` cuts the video with one `trim` branch per speech span on the single decoded stream, joined by
`concat`. Every frame goes through every branch and the filtergraph runs on one thread.

Measured on a real 1 h lecture (MacBook M5), 600 spans: after 12 minutes 5% of the output was done (~3.7 h projected),
one core at 100% — the fans. The same cut with one `select` expression: **62 s**, the same output duration.
Real lessons in the library have 57–504 spans (504 for a 77-minute lecture).

Fix: Rust `media::VideoJob` — `fps` (constant frame rate, so a phone's variable-rate video stays in sync), then
`select` / `aselect` with half-open intervals `gte(t,a)*lt(t,b)` combined as a balanced tree (FFmpeg's expression
parser fails on a flat chain of hundreds of terms), `setpts=N/FRAME_RATE/TB`, `asetpts=N/SR/TB`.

## B2. The jump-cut fails on Windows for lectures over ~30 minutes (high)

The Python app passes the whole filtergraph on the command line. Windows limits a command line to 32 767 characters;
the graph takes ~200 characters per span. In the current library 4 of 9 lessons exceed it (177, 261, 261, 504 spans:
35, 45, 45, 77 minutes) — on Windows their video step fails ("filename or extension too long").

Fix: Rust passes the graph in a file (`-/filter_complex <file>`, FFmpeg 7+; `-filter_complex_script` is gone in
FFmpeg 9).

## B3. The clean audio sounds like a phone line (medium)

`clean_speech.mp3` — what the player plays — is encoded from the 16 kHz mono WAV made for speech detection: everything
above 8 kHz is cut.

Fix: Rust cuts the clean MP3 from a 48 kHz copy with the same spans; 16 kHz stays for VAD and Whisper.

## B4. Random crashes mid-recognition in whisper-rs callbacks (high, Rust-only, upstream)

whisper-rs 0.16 `set_abort_callback_safe` / `set_progress_callback_safe` box the closure as `Box<Box<dyn FnMut>>` but
the trampoline reads the pointer as the closure's own type: every call from whisper.cpp ran garbage. Seen as SIGSEGV /
SIGBUS / SIGTRAP in about half of the runs on Metal; 5/5 clean once the callbacks were off.

Fix: `whisper.rs` sets its own `extern "C"` trampolines through the raw setters, with a struct that lives until
`full()` returns and `catch_unwind` at the FFI edge (6/6 clean with both callbacks, on a worker thread). To report
upstream.

## B5. A crash report on every quit after recognition on Metal (medium, Rust-only)

A Whisper model still loaded at process exit makes ggml's Metal device teardown assert
(`[rsets->data count] == 0`). Fix: `whisper::unload()` before quitting.

## Speed notes (measured, M5)

- Whisper large-v3-turbo on Metal: 5 min of speech in 22 s (f16), 20 s with flash attention, 18 s quantized q5_0 —
  96% the same words. The app uses q5_0 + flash attention; MLX in the Python app was ~19x realtime, whisper.cpp q5_0
  is ~17x.
- The full pipeline on a 19-minute lesson: 113 s, A/V drift 0.012 s (Python: 115 s on the same file; the jump-cut
  fix matters on lectures with many pauses, where Python took hours).
