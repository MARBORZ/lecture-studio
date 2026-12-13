//! Download the speech models (Silero VAD and a Whisper size) into <app home>/models.
fn main() -> anyhow::Result<()> {
    let size = std::env::args().nth(1).unwrap_or_else(|| "large-v3-turbo".into());
    let last = std::sync::Mutex::new(0u64);
    let progress = |done: u64, total: u64| {
        let mut l = last.lock().unwrap();
        if done.saturating_sub(*l) > 100 << 20 || done < *l || done == total {
            *l = done;
            println!("{:.0} / {:.0} MB", done as f64 / 1048576.0, total as f64 / 1048576.0);
        }
    };
    println!("silero: {}", ls_core::models_store::ensure_silero(&progress, &|| false)?.display());
    println!("whisper: {}", ls_core::models_store::ensure_whisper(&size, &progress, &|| false)?.display());
    Ok(())
}
