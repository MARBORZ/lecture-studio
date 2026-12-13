//! Run the full pipeline on one file in an isolated home: `process <file> [video: clean|none] [--quiet]`.
use std::time::{Duration, Instant};

fn main() {
    let file = std::env::args().nth(1).expect("file");
    let video = std::env::args().nth(2).unwrap_or_else(|| "clean".into());
    let quiet = std::env::args().any(|a| a == "--quiet");
    let root = std::env::temp_dir().join(format!("ls-process-{}", std::process::id()));
    unsafe { std::env::set_var("LECTURE_STUDIO_HOME", root.join("home")) };
    // the downloaded models are shared with the real home
    let models = dirs::home_dir().unwrap().join("Library/Application Support/Lecture Studio/models");
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::os::unix::fs::symlink(&models, root.join("home/models")).unwrap();
    ls_core::settings::store::update(|s| {
        s.data_dir = root.join("data").to_string_lossy().into_owned();
        s.compute.quiet = quiet;
    })
    .unwrap();
    let options = ls_core::pipeline::JobOptions::from_value(serde_json::json!({
        "video": video, "transcriber": "whisper", "audit": "none", "language": "ru", "lesson_title": "test"
    }));
    let t = Instant::now();
    let job = ls_core::pipeline::start_processing(options, file.into(), false).unwrap();
    let mut last = String::new();
    loop {
        let j = ls_core::jobs::get(&job.id).unwrap();
        let line = format!("{:>3}% {:?} {}", j.progress, j.stage, j.message);
        if line != last {
            println!("{:6.1}s {line}", t.elapsed().as_secs_f64());
            last = line;
        }
        if !j.status.active() {
            println!("{:?} in {:.1}s; warning: {:?}; error: {:?}", j.status, t.elapsed().as_secs_f64(), j.warning, j.error);
            println!("stats: {}", serde_json::to_string(&j.stats).unwrap());
            let d = root.join("data/output").join(&job.id);
            for f in ["clean_speech.mp3", "clean_video.mp4", "segments.json", "time_map.json"] {
                println!("  {f}: {} bytes", std::fs::metadata(d.join(f)).map(|m| m.len()).unwrap_or(0));
            }
            let segs: Vec<serde_json::Value> = ls_core::fs::read_json(&d.join("segments.json")).unwrap_or_default();
            for s in segs.iter().take(4) {
                println!("  [{:.1}] {}", s["clean_start"].as_f64().unwrap(), s["text"].as_str().unwrap());
            }
            println!("  segments: {}; output dir: {}", segs.len(), d.display());
            ls_core::whisper::unload();
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
