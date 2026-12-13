//! Read-only check: the real settings.json survives a Rust load and save unchanged (nothing is written).
fn main() {
    let path = ls_core::config::settings_file();
    let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    let s = ls_core::settings::AppSettings::from_value(&raw, std::path::Path::new("/nowhere"));
    let back = serde_json::to_value(&s).unwrap();
    let mut diffs = 0;
    for (k, v) in raw.as_object().unwrap() {
        match back.get(k) {
            None => { println!("dropped: {k}"); diffs += 1 }
            Some(b) if b != v => { println!("changed: {k}: {} -> {}", short(v), short(b)); diffs += 1 }
            _ => {}
        }
    }
    println!("{} top-level keys, {diffs} differ; data_dir = {}", raw.as_object().unwrap().len(), s.data_dir);
}
fn short(v: &serde_json::Value) -> String {
    let s = v.to_string();
    let s = if s.contains("api_key") { "<ai settings with keys>".into() } else { s };
    s.chars().take(160).collect()
}
