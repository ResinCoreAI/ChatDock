//! Settings backup (1.9): Settings → General writes ChatDock's settings to a file in
//! Documents\ChatDock (to keep, or to copy to another PC's same folder) and restores one from
//! there. Only settings: no logins, no cookies, nothing the pages keep, and not what is only about
//! this PC (unread numbers already seen, the monitor, the Browser's tabs and searches). A restored
//! file goes through the same checks as a change in Settings.

use serde_json::{json, Map, Value};

/// What a backup file says it is.
const MARK: &str = "chatdock-settings";

/// Settings kept in a backup besides the ones Settings changes one by one (core::PREF_KEYS).
pub const EXTRA_KEYS: [&str; 10] =
    ["apps", "appPrefs", "vips", "widths", "zoom", "volumes", "discordServers", "profiles", "extraApps", "extraNext"];

/// The backup's content: `prefs` are core::PREF_KEYS.
pub fn export(settings: &Map<String, Value>, prefs: &[&str], version: &str) -> Value {
    let kept: Map<String, Value> = settings
        .iter()
        .filter(|(k, _)| prefs.contains(&k.as_str()) || EXTRA_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    json!({ MARK: 1, "version": version, "settings": kept })
}

/// The settings in a backup file, or why it can't be read as one.
pub fn read(text: &str) -> Result<Map<String, Value>, &'static str> {
    let v: Value = serde_json::from_str(text).map_err(|_| "not JSON")?;
    if v.get(MARK).and_then(Value::as_i64) != Some(1) {
        return Err("not a ChatDock settings backup");
    }
    v.get("settings").and_then(Value::as_object).cloned().ok_or("no settings in it")
}

/// The settings "Reset all settings" puts back (`prefs`: core::PREF_KEYS): not the language, and
/// not what belongs to this PC (start with Windows, the monitor).
pub fn reset_keys<'a>(prefs: &[&'a str]) -> Vec<&'a str> {
    prefs.iter().copied().filter(|k| !["lang", "autostart", "displayId"].contains(k)).collect()
}

/// "settings 2026-12-18 1930.json"
pub fn file_name(y: u16, mo: u16, d: u16, h: u16, mi: u16) -> String {
    format!("settings {y:04}-{mo:02}-{d:02} {h:02}{mi:02}.json")
}

/// A name the restore list may open: one of ours, plain (no folders in it).
pub fn name_ok(name: &str) -> bool {
    name.starts_with("settings ") && name.ends_with(".json") && name.len() < 80 && !name.contains(['/', '\\', ':']) && !name.contains("..")
}

/// An object of numbers (widths, zoom, volumes) or of switches (discordServers) for these keys.
pub fn shape_ok(key: &str, v: &Value) -> bool {
    let Some(m) = v.as_object() else { return false };
    if m.len() > 100 {
        return false;
    }
    match key {
        "widths" | "zoom" | "volumes" => m.values().all(Value::is_number),
        "discordServers" => m.values().all(Value::is_boolean) && m.keys().all(|k| k.chars().count() <= 100),
        // what each focus profile keeps (profiles::snapshot)
        "profiles" => m.iter().all(|(k, v)| {
            crate::profiles::PROFILES.contains(&k.as_str())
                && v.as_object().is_some_and(|p| {
                    p.iter().all(|(pk, pv)| {
                        if pk == "appPopups" {
                            pv.as_object().is_some_and(|a| a.len() <= 100 && a.values().all(Value::is_boolean))
                        } else {
                            crate::profiles::KEYS.contains(&pk.as_str())
                        }
                    })
                })
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_profiles_are_taken_only_in_their_own_shape() {
        let good = json!({ "gaming": { "popups": true, "dndUntil": 0, "appPopups": { "discord": false } } });
        assert!(shape_ok("profiles", &good));
        assert!(!shape_ok("profiles", &json!({ "party": {} }))); // not a profile
        assert!(!shape_ok("profiles", &json!({ "gaming": { "hotkey": "x" } }))); // not a profile setting
        assert!(!shape_ok("profiles", &json!({ "gaming": 3 })));
    }

    fn sample() -> Map<String, Value> {
        json!({
            "theme": "dark",
            "popups": false,
            "apps": { "instagram": true },
            "vips": [{ "app": "facebook", "name": "Nok" }],
            "seenCounts": { "instagram": 3 },
            "displayId": "\\\\?\\DISPLAY#1",
            "browser": { "tabs": [{ "url": "https://example.com/private" }] },
            "lastVersion": "1.8.3",
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    #[test]
    fn a_backup_keeps_settings_and_nothing_about_this_pc() {
        let out = export(&sample(), &["theme", "popups"], "1.9.0");
        let s = out["settings"].as_object().unwrap();
        assert_eq!(s["theme"], "dark");
        assert_eq!(s["popups"], false);
        assert!(s.contains_key("apps") && s.contains_key("vips"));
        for gone in ["seenCounts", "displayId", "browser", "lastVersion"] {
            assert!(!s.contains_key(gone), "{gone}");
        }
        assert_eq!(out["version"], "1.9.0");
    }

    #[test]
    fn reset_keeps_the_language_and_this_pcs_own_settings() {
        let keys = reset_keys(&["theme", "lang", "autostart", "displayId", "accent"]);
        assert_eq!(keys, ["theme", "accent"]);
    }

    #[test]
    fn only_a_chatdock_backup_is_restored() {
        let out = export(&sample(), &["theme"], "1.9.0");
        assert_eq!(read(&out.to_string()).unwrap()["theme"], "dark");
        assert!(read("{\"theme\":\"dark\"}").is_err()); // a settings.json, not a backup
        assert!(read("not json").is_err());
        assert!(read(&json!({ MARK: 1 }).to_string()).is_err());
    }

    #[test]
    fn the_restore_list_opens_only_its_own_files() {
        assert!(name_ok(&file_name(2026, 12, 18, 19, 5)));
        assert_eq!(file_name(2026, 12, 18, 19, 5), "settings 2026-12-18 1905.json");
        assert!(!name_ok("..\\settings x.json"));
        assert!(!name_ok("settings ../x.json"));
        assert!(!name_ok("C:settings x.json"));
        assert!(!name_ok("other.json"));
    }

    #[test]
    fn restored_sizes_and_switches_must_have_the_right_shape() {
        assert!(shape_ok("widths", &json!({ "discord": 800 })));
        assert!(!shape_ok("widths", &json!({ "discord": "wide" })));
        assert!(shape_ok("discordServers", &json!({ "My server": false })));
        assert!(!shape_ok("discordServers", &json!({ "x": 1 })));
        assert!(!shape_ok("apps", &json!({})));
    }
}
