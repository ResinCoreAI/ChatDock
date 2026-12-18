//! ChatDock's own text for the Rust side (tray menu, pop-ups, update window), from the same file
//! the pages use: ui/i18n-data.js ("window.CHATDOCK_STRINGS = {...};"). A key missing in a
//! language falls back to English; {name} placeholders are filled in by t().

use std::sync::OnceLock;

use serde_json::{Map, Value};
use windows::{
    core::PWSTR,
    Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME},
};

pub const LANGS: &[(&str, &str)] = &[("en", "English"), ("th", "ไทย"), ("zh", "简体中文"), ("ja", "日本語"), ("de", "Deutsch")];

static STRINGS: OnceLock<Map<String, Value>> = OnceLock::new();

fn strings() -> &'static Map<String, Value> {
    STRINGS.get_or_init(|| {
        let src = include_str!("../../ui/i18n-data.js");
        let json = src.trim().trim_start_matches("window.CHATDOCK_STRINGS = ").trim_end_matches(';');
        serde_json::from_str(json).unwrap_or_default()
    })
}

pub fn is_lang(id: &str) -> bool {
    LANGS.iter().any(|(l, _)| *l == id)
}

pub fn t(lang: &str, key: &str, vars: &[(&str, String)]) -> String {
    let get = |l: &str| strings().get(l).and_then(|m| m.get(key)).and_then(Value::as_str);
    let mut s = get(lang).or_else(|| get("en")).unwrap_or(key).to_string();
    for (name, value) in vars {
        s = s.replace(&format!("{{{name}}}"), value);
    }
    s
}

/// The first of the user's Windows display languages that ChatDock speaks, else English.
pub fn system_lang() -> String {
    let mut count = 0u32;
    let mut len = 0u32;
    unsafe {
        let _ = GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len);
        let mut buf = vec![0u16; len.max(1) as usize];
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(PWSTR(buf.as_mut_ptr())), &mut len).is_ok() {
            for tag in String::from_utf16_lossy(&buf).split('\0').filter(|s| !s.is_empty()) {
                let base = tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
                if is_lang(&base) {
                    return base;
                }
            }
        }
    }
    "en".into()
}

/// The release number: the version without its trailing ".0" ("1.4.0" -> "1.4", "1.8.3" stays).
pub fn build(version: &str) -> Option<String> {
    let mut parts = version.split('.');
    let (a, b, c) = (parts.next()?, parts.next()?, parts.next()?);
    let c = c.split(['-', '+']).next().unwrap_or(c);
    if [a, b, c].iter().any(|p| p.is_empty() || !p.chars().all(|ch| ch.is_ascii_digit())) {
        return None;
    }
    Some(if c == "0" { format!("{a}.{b}") } else { format!("{a}.{b}.{c}") })
}

/// Releases before 1.9 were "Beta Build 1.8.3"; from 1.9 on they are "Version 1.9".
fn is_beta(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) < (1, 9)
}

pub fn build_name(lang: &str, version: &str) -> String {
    match build(version) {
        Some(n) if is_beta(version) => t(lang, "build.name", &[("n", n)]),
        Some(n) => t(lang, "build.version", &[("n", n)]),
        None => version.to_string(),
    }
}

/// The releases with a What's new text of their own ("whatsnew.1.5.2", "whatsnew.1.4" = 1.4.0):
/// (version, key) pairs, in no particular order.
pub fn news_keys() -> Vec<(String, String)> {
    let Some(en) = strings().get("en").and_then(Value::as_object) else { return Vec::new() };
    en.keys()
        .filter_map(|key| {
            let n = key.strip_prefix("whatsnew.")?;
            let parts: Vec<&str> = n.split('.').collect();
            let numeric = parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
            if !numeric || !(2..=3).contains(&parts.len()) {
                return None;
            }
            Some((if parts.len() == 2 { format!("{n}.0") } else { n.to_string() }, key.clone()))
        })
        .collect()
}

/// The page-side locale for a language (dates, numbers).
pub fn locale(lang: &str) -> &'static str {
    match lang {
        "th" => "th-TH",
        "zh" => "zh-CN",
        "ja" => "ja-JP",
        "de" => "de-DE",
        _ => "en-US",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_language_has_the_same_keys() {
        let all = super::strings();
        let en: std::collections::BTreeSet<&String> = all["en"].as_object().unwrap().keys().collect();
        assert!(en.len() > 100, "i18n-data.js didn't parse");
        for (lang, _) in super::LANGS {
            let keys: std::collections::BTreeSet<&String> = all[*lang].as_object().unwrap().keys().collect();
            let missing: Vec<_> = en.difference(&keys).collect();
            let extra: Vec<_> = keys.difference(&en).collect();
            assert!(missing.is_empty() && extra.is_empty(), "{lang}: missing {missing:?}, extra {extra:?}");
        }
    }

    #[test]
    fn releases_from_1_9_are_versions_not_beta_builds() {
        use super::build_name;
        // the old releases keep their names (What's new history, an update from 1.8.x)
        assert_eq!(build_name("en", "1.8.3"), "Beta Build 1.8.3");
        assert_eq!(build_name("en", "1.6.0"), "Beta Build 1.6");
        // 1.9 is the first one without "Beta"
        assert_eq!(build_name("en", "1.9.0"), "Version 1.9");
        assert_eq!(build_name("en", "1.9.1"), "Version 1.9.1");
        assert_eq!(build_name("en", "1.10.0"), "Version 1.10");
        assert_eq!(build_name("en", "2.0.1"), "Version 2.0.1");
        assert_eq!(build_name("th", "1.9.0"), "เวอร์ชัน 1.9");
        for (lang, _) in super::LANGS {
            assert!(!build_name(lang, "1.9.0").contains("Beta"), "{lang}");
        }
    }

    #[test]
    fn the_browser_strings_are_there() {
        for key in ["browser.name", "browser.placeholder", "set.browser", "menu.closeBrowser", "browser.downloadRefused"] {
            for (lang, _) in super::LANGS {
                assert_ne!(super::t(lang, key, &[]), key, "{lang} {key}");
            }
        }
    }
}
