//! Isolate whisper: `whisper_min <wav> <gpu 0|1> <callbacks 0|1>`
use std::sync::Arc;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let gpu = a[2] == "1";
    let callbacks = a[3] == "1";
    let model = dirs::home_dir().unwrap().join("Library/Application Support/Lecture Studio/models").join(std::env::var("LS_MODEL").unwrap_or_else(|_| "ggml-large-v3-turbo.bin".into()));
    let plan = ls_core::compute::Plan { backend: if gpu { ls_core::compute::Backend::Apple } else { ls_core::compute::Backend::Cpu }, threads: 8, gpu_name: String::new(), reason: String::new(), quiet: false };
    let wav = std::path::PathBuf::from(&a[1]);
    let req = ls_core::whisper::Request { wav: &wav, model: &model, language: "ru", vocabulary: "" };
    if a.get(4).is_some_and(|m| m.contains("vad")) {
        let silero = dirs::home_dir().unwrap().join("Library/Application Support/Lecture Studio/models/ggml-silero-v5.1.2.bin");
        let spans = ls_core::vad::detect_speech(std::path::Path::new(&a[1]), &silero, &ls_core::vad::VadOptions { threshold: 0.5, min_silence_ms: 800, speech_pad_ms: 250, threads: 4 }).unwrap();
        println!("VAD {} spans", spans.len());
    }
    let t = std::time::Instant::now();
    let cancelled: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| false);
    let progress: Arc<dyn Fn(f64) + Send + Sync> = Arc::new(move |f| if callbacks { eprintln!("progress {f}") });
    let run = move || match ls_core::whisper::transcribe(&req, &plan, cancelled, progress) {
        Ok(p) => {
            if let Ok(f) = std::env::var("LS_DUMP") {
                std::fs::write(f, p.iter().map(|x| x.text.as_str()).collect::<Vec<_>>().join(" ")).unwrap();
            }
            println!("OK {} phrases in {:.1}s; first: {:?}", p.len(), t.elapsed().as_secs_f64(), p.first().map(|x| &x.text))
        }
        Err(e) => println!("ERR {e:?}"),
    };
    if a.get(4).is_some_and(|m| m.contains("thread")) {
        std::thread::scope(|s| { std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(s, run).unwrap().join().unwrap(); });
    } else {
        run();
    }
    ls_core::whisper::unload();
}
