//! Tiny JSON settings store: <data>/settings.json, the same file (and the same keys) the Electron
//! builds used, so an update keeps everything. Unknown keys are kept as they are.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::{apps, core::version_less, log};

/// Per-app switches (Settings → Notifications → Per app, and Apps). Missing = these defaults.
pub const APP_PREF_KEYS: [&str; 6] = [
    "popups",  // pop-ups from this app
    "preview", // show the message text in them
    "chime",   // ChatDock's chime with them
    "badge",   // unread count on the tab/header/tray and the edge glow
    "sound",   // the site's own sounds
    "sleep",   // unload the app after a while unused, to save RAM
];

pub fn app_pref_default(key: &str) -> bool {
    key != "sleep"
}

/// The Browser tab's saved state (settings.json `browser`): engine, the two switches, recent
/// searches, shortcuts, and its open tabs. Recent searches and shortcuts have room for this many.
pub const BROWSER_RECENT_MAX: usize = 8;
pub const BROWSER_SHORTCUTS_MAX: usize = 12;

fn browser_shortcuts_default() -> Value {
    json!([
        { "n": "YouTube", "u": "https://www.youtube.com/" },
        { "n": "Gmail", "u": "https://mail.google.com/" },
        { "n": "GitHub", "u": "https://github.com/" },
        { "n": "Twitch", "u": "https://www.twitch.tv/" },
        { "n": "Reddit", "u": "https://www.reddit.com/" },
        { "n": "Netflix", "u": "https://www.netflix.com/" }
    ])
}

/// One recent search as kept: `{q, e}` with the words trimmed (1-200 characters) and a known engine.
pub fn recent_ok(v: &Value) -> Option<Value> {
    let q = v.get("q")?.as_str()?.trim();
    if q.is_empty() || q.chars().count() > 200 {
        return None;
    }
    let e = v.get("e").and_then(Value::as_str).filter(|e| crate::search::is_engine(e)).unwrap_or("google");
    Some(json!({ "q": q, "e": e }))
}

/// One shortcut as kept: `{n, u}`, a name of 1-24 characters and a web address.
pub fn shortcut_ok(v: &Value) -> Option<Value> {
    let n = v.get("n")?.as_str()?.trim();
    let u = v.get("u")?.as_str()?.trim();
    if n.is_empty() || n.chars().count() > 24 || u.len() > crate::search::URL_MAX || !crate::search::web_url(u) {
        return None;
    }
    Some(json!({ "n": n, "u": u }))
}

/// The saved Browser state with anything missing or broken put right (a file edited by hand, or
/// written by an older ChatDock, can't break the Browser).
pub fn clean_browser(saved: Option<&Value>) -> Value {
    let s = saved.and_then(Value::as_object);
    let get = |k: &str| s.and_then(|m| m.get(k));
    let engine = get("engine").and_then(Value::as_str).filter(|e| crate::search::is_engine(e)).unwrap_or("google");
    let flag = |k: &str| get(k).and_then(Value::as_bool).unwrap_or(true);
    let list = |k: &str, ok: fn(&Value) -> Option<Value>, max: usize| -> Option<Vec<Value>> {
        get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(ok).take(max).collect())
    };
    let recent = list("recent", recent_ok, BROWSER_RECENT_MAX).unwrap_or_default();
    let shortcuts = list("shortcuts", shortcut_ok, BROWSER_SHORTCUTS_MAX).map(Value::Array).unwrap_or_else(browser_shortcuts_default);
    let tabs = get("tabs").filter(|t| t.is_array()).cloned().unwrap_or_else(|| json!([])); // Tabs::restore checks each one
    let open = get("open").and_then(Value::as_u64).unwrap_or(0).min(crate::browser_tabs::MAX_TABS as u64 - 1);
    json!({
        "engine": engine,
        "suggest": flag("suggest"),
        "remember": flag("remember"),
        "recent": recent,
        "shortcuts": shortcuts,
        "tabs": tabs,
        "open": open,
    })
}

/// A setting's value as a new install has it (Settings → General → reset).
pub fn default_of(key: &str) -> Option<Value> {
    defaults().get(key).cloned()
}

fn defaults() -> Map<String, Value> {
    let apps: Map<String, Value> = apps::CATALOG.iter().map(|a| (a.id.to_string(), json!(a.enabled_by_default))).collect();
    let v = json!({
        "lang": "auto",             // 'auto' (Windows language) | 'en' | 'th' | 'zh' | 'ja' | 'de'
        "apps": apps,               // which chat services are switched on
        "width": 460,               // panel width (DIP) for apps without their own
        "widths": {},               // per-app panel width the user dragged to
        "active": "instagram",      // last app shown in the panel
        "pinned": false,            // keep the panel open when clicking elsewhere
        "hotkey": "Control+Alt+C",  // global toggle
        "side": "right",            // which screen edge the dock lives on: 'right' | 'left'
        "edgeMode": "always",       // 'always' | 'no-fullscreen' | 'off'
        "edgeHold": 0.5,            // seconds the cursor is held on the edge before the tab comes out (0 = right away)
        "edgeWheel": true,          // the mouse wheel turning on the edge = scrolling a page there: no tab
        "displayId": null,          // null = automatic, else the monitor the chat opens on (its device path)
        "displayLabel": "",         // that monitor's name, for Settings while it isn't connected
        "popupDisplay": "chat",     // pop-ups show on 'chat' (the chat's monitor) | 'mouse' | 'main'
        "glow": true,               // light strip on the screen edge when there are unread chats
        "popups": true,             // ChatDock's own always-on-top pop-up when someone messages you
        "popupText": true,          // show the message text in the pop-up (off = only who wrote)
        "popupAvatar": true,        // show the sender's profile picture
        "popupSound": false,        // soft chime with each pop-up
        "chimeSound": "soft",       // which chime (toasts::SOUNDS)
        "vipSound": "same",         // the important people's chime ('same' = as anyone's)
        "appSounds": {},            // per app: its own chime
        "keywords": {},             // per app: pop up only for these words (toasts::mentions)
        "extraApps": [],            // apps the user added: sites and second accounts (apps::Extra)
        "extraNext": 1,             // the number the next added app's id gets (never reused)
        "profile": "normal",        // focus profile (profiles.rs)
        "profileAuto": false,       // Gaming during full-screen games
        "profileBack": null,        // the profile auto-Gaming goes back to (core::came_from)
        "profiles": {},             // what each profile keeps
        "loggedIn": {},             // apps seen logged in (core::check_login: a notice when they log out)
        "popupPosition": "top-right",
        "popupDuration": 8,         // seconds on screen; 0 = until clicked / closed
        "popupMax": 3,              // cards shown at once (the rest are summed up as "+N more")
        "appPrefs": {},
        "popupQuietFullscreen": false, // game mode: pop-ups wait while a game / video fills the screen, then one card
        "introOnStart": true,       // the intro card when ChatDock is started by hand (intro.rs)
        "gameModeIntro": true,      // switching game mode on explains it (until "don't show this again")
        "dndUntil": 0,              // do-not-disturb: 0 = off, -1 = until switched off, else epoch ms
        "quietOn": false,           // quiet hours: do-not-disturb every day from quietFrom to quietTo
        "quietFrom": 1380,          //   minutes after midnight (23:00)
        "quietTo": 480,             //   (08:00)
        "updateAutoCheck": true,    // look for new versions on GitHub
        "updateAutoDownload": true, // fetch them in the background (installing always waits for a click)
        "muted": false,             // mute sounds coming from the chat pages
        "ramSaver": "off",          // 'off' | 'saver' | 'max': which apps sleep when unused (core::sleep_rule)
        "opacity": 1,               // panel opacity (1 = solid)
        "theme": "system",          // 'system' | 'dark' | 'light'
        "accent": "blue",           // the panel's accent colour (core::ACCENTS)
        "reduceMotion": false,      // ChatDock's own pages move less (core::apply_motion)
        "hideFromCapture": false,   // exclude ChatDock's own windows from screenshots / OBS / Discord streams
        "zoom": {},                 // per-app zoom factor (missing = 100%)
        "seenCounts": {},           // per app: how much of the site's unread count the user has already seen
        "volumes": {},              // per app: its volume in ChatDock, 0-100 (100 when not set)
        "discordServers": {},       // Discord servers seen in notifications: name -> pop-ups on (this PC only)
        "discordDms": true,         // pop-ups for Discord direct and group messages
        "discordMuteKey": "",       // global hotkey that mutes / unmutes in Discord ("" = none)
        "discordDeafenKey": "",     // global hotkey that deafens / undeafens in Discord
        "quickReplies": [],         // one-click replies on pop-ups; empty = the language's three (Core::quick_replies)
        "replyKey": "",             // hotkey that opens the reply box of the newest pop-up ("" = none)
        "vips": [],                 // important people: [{ app, name }]; their pop-ups come through game mode
        "pttOn": false,             // Discord push-to-talk
        "pttKey": "",               // its key: "KeyV", "F13", "Mouse4", "Mouse5" ... ("" = not chosen yet)
        "onboarded": false
    });
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// What settings.json holds; nothing for a new install. A file that isn't settings (cut short,
/// edited by hand) is kept as settings.json.bad and the defaults take its place; a BOM from an
/// editor is fine. A file that can't be read at all (locked for a moment at sign-in) is tried
/// again, and if it still can't be: None, and this run leaves it alone (Settings::keep_file).
/// settings.json was there but damaged at start: ChatDock started from the defaults (the user is
/// told once the pop-ups can show it).
pub static STARTED_FROM_BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn read_saved(file: &Path) -> Option<Map<String, Value>> {
    let not_settings = |why: &str| {
        STARTED_FROM_BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
        let kept = std::fs::copy(file, file.with_extension("json.bad")).is_ok();
        log!("settings.json {why}: starting from the defaults (the old file kept as settings.json.bad: {kept})");
        Some(Map::new())
    };
    for attempt in 1..=3 {
        match std::fs::read_to_string(file) {
            Ok(text) => {
                return match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
                    Ok(Value::Object(m)) => Some(m),
                    _ => not_settings("isn't settings"),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Map::new()),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return not_settings("isn't text"),
            Err(e) if attempt < 3 => {
                log!("settings.json not readable ({e}): trying again");
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            Err(e) => log!("settings.json not readable ({e}): the defaults for now, the file is left as it is"),
        }
    }
    None
}

/// A name as compared: composed (NFC), invisible characters dropped, trimmed, spaces squeezed,
/// lower case, and Thai written the way most keyboards type it: SARA AM as one letter (not
/// NIKHAHIT + SARA AA) after its tone mark, SARA AE as one letter (not SARA E twice).
fn name_key(name: &str) -> String {
    let visible: String =
        nfc(name).chars().filter(|c| !matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}')).collect();
    let mut s = visible.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    s = s.replace("\u{0E40}\u{0E40}", "\u{0E41}").replace("\u{0E4D}\u{0E32}", "\u{0E33}");
    for tone in ['\u{0E48}', '\u{0E49}', '\u{0E4A}', '\u{0E4B}'] {
        s = s
            .replace(&format!("\u{0E4D}{tone}\u{0E32}"), &format!("{tone}\u{0E33}"))
            .replace(&format!("\u{0E33}{tone}"), &format!("{tone}\u{0E33}"));
    }
    s
}

/// Unicode NFC (Windows' own NormalizeString); the text as it is if Windows can't.
fn nfc(text: &str) -> String {
    use windows::Win32::Globalization::{NormalizationC, NormalizeString};
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return String::new();
    }
    unsafe {
        let need = NormalizeString(NormalizationC, &wide, None);
        if need <= 0 {
            return text.to_string();
        }
        let mut out = vec![0u16; need as usize];
        let got = NormalizeString(NormalizationC, &wide, Some(&mut out));
        if got <= 0 {
            return text.to_string();
        }
        String::from_utf16_lossy(&out[..got as usize])
    }
}

/// One of the important people as kept: the name trimmed and at most 80 characters (what the
/// setting takes; pop-up titles can be longer).
pub fn vip_entry(app: &str, name: &str) -> Value {
    serde_json::json!({ "app": app, "name": name.trim().chars().take(80).collect::<String>() })
}

/// The pop-up's sender is one of the important people of that app.
pub fn vip_match(vips: &Value, app: &str, name: &str) -> bool {
    let key = name_key(name);
    !key.is_empty()
        && vips.as_array().is_some_and(|list| {
            list.iter().any(|v| {
                v.get("app").and_then(Value::as_str) == Some(app)
                    && v.get("name").and_then(Value::as_str).map(name_key).as_deref() == Some(key.as_str())
            })
        })
}

/// A settings file from before 1.7.5 with the hold time at the edge still at 3 s, the default until then.
fn old_hold_default(saved: &Map<String, Value>) -> bool {
    let last = saved.get("lastVersion").and_then(Value::as_str).unwrap_or("");
    saved.get("edgeHold").and_then(Value::as_f64) == Some(3.0) && version_less(last, "1.7.5")
}

pub struct Settings {
    data: Map<String, Value>,
    file: PathBuf,
    pub dirty: bool,
    /// settings.json couldn't be read: this run goes on the defaults and never writes over it
    keep_file: bool,
}

/// An added app is removed (1.9): every setting kept under its id goes too (its id is never used
/// again, so nothing would ever read them).
pub fn forget_app(m: &mut Map<String, Value>, id: &str) {
    for key in ["apps", "appPrefs", "keywords", "appSounds", "widths", "zoom", "volumes", "loggedIn", "seenCounts"] {
        if let Some(Value::Object(o)) = m.get_mut(key) {
            o.remove(id);
        }
    }
    if let Some(Value::Array(v)) = m.get_mut("vips") {
        v.retain(|p| p.get("app").and_then(Value::as_str) != Some(id));
    }
    if let Some(Value::Object(kept)) = m.get_mut("profiles") {
        for p in kept.values_mut() {
            if let Some(Value::Object(a)) = p.get_mut("appPopups") {
                a.remove(id);
            }
        }
    }
    if m.get("active").and_then(Value::as_str) == Some(id) {
        m.remove("active");
    }
}

impl Settings {
    pub fn load(dir: &Path) -> Self {
        let file = dir.join("settings.json");
        let (saved, keep_file) = match read_saved(&file) {
            Some(m) => (m, false),
            None => (Map::new(), true),
        };
        let mut data = defaults();
        for (k, v) in &saved {
            data.insert(k.clone(), v.clone());
        }
        // 1.9: the apps the user added, known before their own settings are read below
        let extras = apps::parse_extras(saved.get("extraApps").unwrap_or(&Value::Null));
        apps::set_extras(&extras);
        data.insert("extraApps".into(), apps::extras_json(&extras));
        // nested objects: defaults plus what was saved
        let mut apps_on = defaults().remove("apps").and_then(|v| v.as_object().cloned()).unwrap_or_default();
        if let Some(Value::Object(m)) = saved.get("apps") {
            for (k, v) in m {
                apps_on.insert(k.clone(), v.clone());
            }
        }
        browser_with_sites(&mut apps_on);
        data.insert("apps".into(), Value::Object(apps_on));
        let saved_prefs = saved.get("appPrefs").and_then(Value::as_object).cloned().unwrap_or_default();
        let popup_apps = saved.get("popupApps").and_then(Value::as_object).cloned().unwrap_or_default();
        let mut prefs = Map::new();
        for id in apps::ids() {
            let mut p = Map::new();
            for k in APP_PREF_KEYS {
                p.insert(k.into(), json!(app_pref_default(k)));
            }
            if let Some(Value::Object(own)) = saved_prefs.get(id) {
                for (k, v) in own {
                    if v.is_boolean() {
                        p.insert(k.clone(), v.clone());
                    }
                }
            } else if popup_apps.get(id) == Some(&json!(false)) {
                p.insert("popups".into(), json!(false)); // 1.1 only had a per-app pop-up switch
            }
            prefs.insert(id.to_string(), Value::Object(p));
        }
        data.insert("appPrefs".into(), Value::Object(prefs));
        data.insert("browser".into(), clean_browser(saved.get("browser")));
        // 1.0 and 1.1 spoke Thai only: people updating from them keep Thai; new installs follow Windows.
        if !saved.contains_key("lang") && saved.get("onboarded") == Some(&json!(true)) {
            data.insert("lang".into(), json!("th"));
        }
        // Electron builds stored a numeric display id (only ever for a monitor that isn't the main
        // one); monitors are now named by their device. It stays until it can be matched (see
        // Core::resolve_legacy_display); until then the main monitor is used.
        if !matches!(data.get("displayId"), Some(Value::String(_)) | Some(Value::Null) | Some(Value::Number(_))) {
            data.insert("displayId".into(), Value::Null);
        }
        for gone in ["notifications", "popupApps", "cookiesMigrated"] {
            data.remove(gone);
        }
        // 1.7.5: the hold time at the edge became 0.5 s. From 1.4 to 1.7.4 it was 3 s, so a 3 in a
        // file those versions wrote is almost surely that default, never picked: it moves along,
        // once (this start records the new version in lastVersion).
        let old_hold = old_hold_default(&saved);
        if old_hold {
            data.insert("edgeHold".into(), json!(0.5));
        }
        Settings { data, file, dirty: old_hold, keep_file }
    }

    pub fn get(&self, key: &str) -> &Value {
        self.data.get(key).unwrap_or(&Value::Null)
    }

    pub fn bool(&self, key: &str) -> bool {
        self.get(key).as_bool().unwrap_or(false)
    }

    pub fn str(&self, key: &str) -> &str {
        self.get(key).as_str().unwrap_or("")
    }

    pub fn f64(&self, key: &str) -> f64 {
        self.get(key).as_f64().unwrap_or(0.0)
    }

    pub fn i64(&self, key: &str) -> i64 {
        self.get(key).as_i64().or_else(|| self.get(key).as_f64().map(|f| f as i64)).unwrap_or(0)
    }

    pub fn obj(&self, key: &str) -> Map<String, Value> {
        self.get(key).as_object().cloned().unwrap_or_default()
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.data.insert(key.to_string(), value);
        self.dirty = true;
    }

    /// An added app was removed: its settings go (forget_app).
    pub fn forget(&mut self, id: &str) {
        forget_app(&mut self.data, id);
        self.dirty = true;
    }

    /// Set one entry of an object setting (apps, widths, zoom, ...)
    pub fn set_in(&mut self, key: &str, sub: &str, value: Value) {
        let mut m = self.obj(key);
        m.insert(sub.to_string(), value);
        self.set(key, Value::Object(m));
    }

    pub fn app_pref(&self, id: &str, key: &str) -> bool {
        self.get("appPrefs").get(id).and_then(|p| p.get(key)).and_then(Value::as_bool).unwrap_or_else(|| app_pref_default(key))
    }

    pub fn app_prefs(&self, id: &str) -> Value {
        let mut p = Map::new();
        for k in APP_PREF_KEYS {
            p.insert(k.into(), json!(self.app_pref(id, k)));
        }
        Value::Object(p)
    }

    pub fn set_app_pref(&mut self, id: &str, key: &str, value: bool) {
        let mut all = self.obj("appPrefs");
        let mut own = all.get(id).and_then(Value::as_object).cloned().unwrap_or_default();
        own.insert(key.into(), json!(value));
        all.insert(id.into(), Value::Object(own));
        self.set("appPrefs", Value::Object(all));
    }

    pub fn app_on(&self, id: &str) -> bool {
        self.get("apps").get(id).and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        if self.keep_file {
            return; // (keep_file: the file is still the user's real settings)
        }
        let text = serde_json::to_string_pretty(&Value::Object(self.data.clone())).unwrap_or_default();
        let tmp = self.file.with_extension("json.tmp");
        let result = std::fs::create_dir_all(self.file.parent().unwrap_or(Path::new(".")))
            .and_then(|_| std::fs::write(&tmp, text))
            .and_then(|_| std::fs::rename(&tmp, &self.file));
        if let Err(err) = result {
            log!("settings save failed: {err}");
            self.dirty = true; // tried again with the next change, and at quit
        }
    }
}

/// 1.9: sites the user added live in the Browser's tab, so the Browser is on while any is.
fn browser_with_sites(apps_on: &mut Map<String, Value>) {
    let site_on = apps_on.iter().any(|(k, v)| apps::kind(k) == "web" && v.as_bool() == Some(true));
    if site_on {
        apps_on.insert(crate::browser::ID.into(), json!(true));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_site_brings_the_browser() {
        use serde_json::{json, Map, Value};
        let mut m: Map<String, Value> = serde_json::from_value(json!({ "instagram": true, "web-2": true, "browser": false })).unwrap();
        super::browser_with_sites(&mut m);
        assert_eq!(m["browser"], json!(true));
        let mut off: Map<String, Value> = serde_json::from_value(json!({ "web-2": false, "browser": false })).unwrap();
        super::browser_with_sites(&mut off);
        assert_eq!(off["browser"], json!(false));
    }

    use serde_json::{json, Value};

    #[test]
    fn a_removed_app_leaves_nothing_of_its_own_in_the_settings() {
        let mut m = json!({
            "apps": { "web-1": true, "discord": true },
            "appPrefs": { "web-1": { "popups": true } },
            "keywords": { "web-1": "raid", "discord": "x" },
            "appSounds": { "web-1": "pop" },
            "widths": { "web-1": 600 }, "zoom": { "web-1": 1.1 }, "volumes": { "web-1": 50 },
            "loggedIn": { "web-1": true }, "seenCounts": { "web-1": 3 },
            "vips": [{ "app": "web-1", "name": "Nok" }, { "app": "discord", "name": "Mint" }],
            "profiles": { "gaming": { "appPopups": { "web-1": false, "discord": true } } },
            "active": "web-1",
        })
        .as_object()
        .cloned()
        .unwrap();
        super::forget_app(&mut m, "web-1");
        let s = Value::Object(m).to_string();
        assert!(!s.contains("web-1"), "{s}");
        assert!(s.contains("Mint") && s.contains("\"discord\":true"));
    }

    use super::Settings;

    /// A scratch folder of the test's own under target/ (the system temp folder may be closed to
    /// new folders, as in sandboxed runs).
    fn test_dir(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("settings-{name}-{}", std::process::id()))
    }

    #[test]
    fn the_old_three_second_hold_moves_to_half_a_second_once() {
        let dir = test_dir("hold");
        std::fs::create_dir_all(&dir).unwrap();
        let load = |saved: Value| {
            std::fs::write(dir.join("settings.json"), saved.to_string()).unwrap();
            let s = Settings::load(&dir);
            (s.f64("edgeHold"), s.dirty)
        };
        // a new install
        let _ = std::fs::remove_file(dir.join("settings.json"));
        assert_eq!(Settings::load(&dir).f64("edgeHold"), 0.5);
        // never changed on 1.4 - 1.7.4 (or a file without a version): 0.5 s, written back
        assert_eq!(load(json!({ "edgeHold": 3, "lastVersion": "1.7.4", "onboarded": true })), (0.5, true));
        assert_eq!(load(json!({ "edgeHold": 3.0, "lastVersion": "1.4.0" })), (0.5, true));
        assert_eq!(load(json!({ "edgeHold": 3 })), (0.5, true));
        // picked by the user: kept
        assert_eq!(load(json!({ "edgeHold": 1, "lastVersion": "1.7.4" })), (1.0, false));
        assert_eq!(load(json!({ "edgeHold": 0, "lastVersion": "1.7.4" })), (0.0, false));
        assert_eq!(load(json!({ "edgeHold": 3, "lastVersion": "1.7.5" })), (3.0, false));
        assert_eq!(load(json!({ "edgeHold": 3, "lastVersion": "1.8.0" })), (3.0, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_isnt_settings_is_kept_aside_not_lost() {
        let dir = test_dir("bad");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        // saved by an editor with a BOM: still read
        std::fs::write(&file, "\u{feff}{\"hotkey\": \"Control+Alt+Z\", \"onboarded\": true}").unwrap();
        let s = Settings::load(&dir);
        assert_eq!((s.str("hotkey"), s.bool("onboarded")), ("Control+Alt+Z", true));
        // cut short: the defaults, and the old file kept beside them
        std::fs::write(&file, "{\"hotkey\": \"Control+Alt+Z\", \"onbo").unwrap();
        let s = Settings::load(&dir);
        assert_eq!((s.str("hotkey"), s.bool("onboarded")), ("Control+Alt+C", false));
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(), "{\"hotkey\": \"Control+Alt+Z\", \"onbo");
        // locked by another program the whole time: the defaults for now, and the file never written over
        let good = "{\"hotkey\": \"Control+Alt+Z\", \"onboarded\": true}";
        std::fs::write(&file, good).unwrap();
        let lock = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap()
        };
        let mut s = Settings::load(&dir);
        assert_eq!(s.str("hotkey"), "Control+Alt+C");
        s.set("hotkey", serde_json::json!("Control+Alt+X"));
        drop(lock);
        s.flush();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), good);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn important_people_match_however_the_name_is_written() {
        let vips = json!([{ "app": "facebook", "name": "แม่" }, { "app": "instagram", "name": "Nok Jaidee" }]);
        assert!(super::vip_match(&vips, "facebook", "แม่"));
        assert!(super::vip_match(&vips, "facebook", " แม่ "));
        assert!(super::vip_match(&vips, "instagram", "nok  jaidee"));
        assert!(!super::vip_match(&vips, "facebook", "Nok Jaidee")); // another app
        assert!(!super::vip_match(&vips, "instagram", "Nok"));
        assert!(!super::vip_match(&vips, "facebook", ""));
        // Thai with the tone mark and SARA AM typed in the other order is the same name
        assert!(super::vip_match(&json!([{ "app": "x", "name": "น\u{0E49}\u{0E33}" }]), "x", "น\u{0E33}\u{0E49}"));
        // SARA AM typed as NIKHAHIT + SARA AA (with the tone mark between, or not)
        assert!(super::vip_match(&json!([{ "app": "x", "name": "น\u{0E49}\u{0E33}" }]), "x", "น\u{0E4D}\u{0E49}\u{0E32}"));
        assert!(super::vip_match(&json!([{ "app": "x", "name": "ก\u{0E33}" }]), "x", "ก\u{0E4D}\u{0E32}"));
        // SARA E twice for SARA AE
        assert!(super::vip_match(&json!([{ "app": "x", "name": "\u{0E41}ม่" }]), "x", "\u{0E40}\u{0E40}ม่"));
        // invisible characters, and Latin letters written as a letter plus its mark
        assert!(super::vip_match(&json!([{ "app": "x", "name": "Nok" }]), "x", "N\u{200B}ok\u{200D}"));
        assert!(super::vip_match(&json!([{ "app": "x", "name": "Jos\u{00E9}" }]), "x", "Jose\u{0301}"));
    }

    #[test]
    fn a_long_name_can_be_starred() {
        let long = "ก".repeat(90);
        let v = super::vip_entry("instagram", &format!("  {long} "));
        assert_eq!(v["name"].as_str().map(|n| n.chars().count()), Some(80));
        assert!(super::vip_match(&serde_json::json!([v]), "instagram", &"ก".repeat(80)));
    }

    #[test]
    fn the_new_settings_have_defaults() {
        let dir = test_dir("defaults18");
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join("settings.json"));
        let s = Settings::load(&dir);
        assert_eq!(s.get("quickReplies").as_array().map(|a| a.len()), Some(0)); // empty = the language's three
        assert_eq!((s.str("replyKey"), s.bool("pttOn"), s.str("pttKey")), ("", false, ""));
        assert_eq!(s.get("vips").as_array().map(|a| a.len()), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn a_new_install_gets_the_browser_defaults() {
        let dir = test_dir("browser-new");
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join("settings.json"));
        let s = Settings::load(&dir);
        let b = s.get("browser");
        assert_eq!(b["engine"], "google");
        assert_eq!((b["suggest"].as_bool(), b["remember"].as_bool()), (Some(true), Some(true)));
        let names: Vec<_> = b["shortcuts"].as_array().unwrap().iter().map(|s| s["n"].as_str().unwrap()).collect();
        assert_eq!(names, ["YouTube", "Gmail", "GitHub", "Twitch", "Reddit", "Netflix"]);
        assert_eq!(b["tabs"], json!([]));
        assert!(!s.app_on("browser")); // added from "+", off after install
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_browser_settings_are_put_right() {
        let saved = json!({
            "engine": "yahoo",
            "suggest": "yes",
            "remember": false,
            "recent": [{ "q": " cats ", "e": "ddg" }, { "q": "" }, { "q": "x".repeat(300) }, 7, { "q": "ok", "e": "nope" }],
            "shortcuts": [{ "n": "Good", "u": "https://good.com/" }, { "n": "Bad", "u": "javascript:x" }, { "n": "", "u": "https://x.com/" }],
            "tabs": "not a list",
            "open": 42
        });
        let b = super::clean_browser(Some(&saved));
        assert_eq!(b["engine"], "google");
        assert_eq!(b["suggest"], true); // not a bool: the default
        assert_eq!(b["remember"], false);
        assert_eq!(b["recent"], json!([{ "q": "cats", "e": "ddg" }, { "q": "ok", "e": "google" }]));
        assert_eq!(b["shortcuts"], json!([{ "n": "Good", "u": "https://good.com/" }]));
        assert_eq!(b["tabs"], json!([]));
        assert_eq!(b["open"], 9);
        // nothing saved at all, or not an object
        assert_eq!(super::clean_browser(None)["engine"], "google");
        assert_eq!(super::clean_browser(Some(&json!(5)))["shortcuts"].as_array().unwrap().len(), 6);
        // an emptied shortcut list stays empty (the user deleted them all)
        assert_eq!(super::clean_browser(Some(&json!({ "shortcuts": [] })))["shortcuts"], json!([]));
        // limits
        let many_recent: Vec<_> = (0..20).map(|i| json!({ "q": format!("q{i}"), "e": "google" })).collect();
        let many_tiles: Vec<_> = (0..20).map(|i| json!({ "n": format!("t{i}"), "u": "https://t.com/" })).collect();
        let b = super::clean_browser(Some(&json!({ "recent": many_recent, "shortcuts": many_tiles })));
        assert_eq!(b["recent"].as_array().unwrap().len(), super::BROWSER_RECENT_MAX);
        assert_eq!(b["shortcuts"].as_array().unwrap().len(), super::BROWSER_SHORTCUTS_MAX);
    }

    #[test]
    fn the_browser_settings_load_cleaned() {
        let dir = test_dir("browser-load");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            json!({ "browser": { "engine": "bing", "open": "x" }, "apps": { "browser": true } }).to_string(),
        )
        .unwrap();
        let s = Settings::load(&dir);
        assert_eq!((s.get("browser")["engine"].as_str(), s.get("browser")["open"].as_u64()), (Some("bing"), Some(0)));
        assert!(s.app_on("browser"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
