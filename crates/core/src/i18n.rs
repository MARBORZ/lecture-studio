//! Server texts the user reads, in the interface language (logs stay as they are). The catalog is the Python app's
//! backend/i18n.py, exported to i18n.json: the same keys and wording.

use std::collections::HashMap;
use std::sync::LazyLock;

type Catalog = HashMap<String, HashMap<String, String>>;

static MESSAGES: LazyLock<Catalog> = LazyLock::new(|| serde_json::from_str(include_str!("i18n.json")).expect("i18n.json"));

/// LECTURE_STUDIO_LANG (ru / en) first, otherwise the interface language from the settings.
pub fn lang() -> String {
    match std::env::var("LECTURE_STUDIO_LANG") {
        Ok(l) if MESSAGES.contains_key(&l) => l,
        _ => serde_json::to_value(crate::settings::store::get().ui_language).unwrap().as_str().unwrap_or("ru").to_string(),
    }
}

/// The text for `key` with {name} placeholders filled from `params`.
pub fn tr(key: &str, params: &[(&str, &dyn std::fmt::Display)]) -> String {
    let lang = lang();
    let text = MESSAGES.get(&lang).and_then(|m| m.get(key)).or_else(|| MESSAGES["ru"].get(key)).cloned().unwrap_or_else(|| key.to_string());
    // "{name}" or "{name:+.2f}": the caller formats numbers itself, a format spec is dropped
    params.iter().fold(text, |t, (name, value)| {
        let re = regex::Regex::new(&format!(r"\{{{}(:[^}}]*)?\}}", regex::escape(name))).unwrap();
        re.replace_all(&t, regex::NoExpand(&value.to_string())).into_owned()
    })
}

/// tr!("key") or tr!("key", name = value, ...)
#[macro_export]
macro_rules! tr {
    ($key:expr) => { $crate::i18n::tr($key, &[]) };
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::tr($key, &[$((stringify!($name), &$value as &dyn std::fmt::Display)),+])
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_has_both_languages_with_the_same_keys() {
        let ru: std::collections::BTreeSet<_> = super::MESSAGES["ru"].keys().collect();
        let en: std::collections::BTreeSet<_> = super::MESSAGES["en"].keys().collect();
        assert_eq!(ru, en);
        assert!(ru.len() > 150);
    }

    #[test]
    fn placeholders_and_format_specs() {
        unsafe { std::env::set_var("LECTURE_STUDIO_LANG", "en") };
        let text = crate::tr!("step.av_drift", drift = "+0.61");
        assert!(text.contains("+0.61") && !text.contains('{'), "{text}");
    }
}
