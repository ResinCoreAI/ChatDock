//! The chat services (and Spotify) ChatDock can host. Each one gets its own WebView2 profile (its own login).
//!   domains       pages that stay inside the panel (anything else opens in the normal browser)
//!   auth_domains  sign-in pages of other sites: as a small window ("Sign in with Google" on X) or
//!                 in the panel itself (Spotify's "Continue with Google" goes there and comes back)
//!   media         sites that may use the mic and camera (calls, voice messages): the app's own
//!                 pages, never its CDNs or sandboxes (fbsbx.com runs other people's code)
//!   plain_title   the site's normal tab title, so other titles can be read as "someone messaged you"
//!   colors        gradient for the unread glow on the screen edge
//!   width         starting panel width for sites that need more room (Discord's sidebars)
//! LINE has no web version, so it can't be added here.

use serde_json::Value;
use tauri::Url;

pub struct App {
    pub id: &'static str,
    pub name: &'static str,
    pub icon: &'static str,
    pub home: &'static str,
    pub home_path: &'static str,
    pub colors: &'static [&'static str],
    pub domains: &'static [&'static str],
    pub auth_domains: &'static [&'static str],
    pub media: &'static [&'static str],
    pub width: Option<u32>,
    pub enabled_by_default: bool,
}

pub const CATALOG: &[App] = &[
    App {
        id: "instagram",
        name: "Instagram",
        icon: "instagram",
        home: "https://www.instagram.com/direct/inbox/",
        home_path: "/direct/",
        colors: &["#feda75", "#fa7e1e", "#d62976", "#962fbf"],
        domains: &["instagram.com", "cdninstagram.com", "facebook.com", "fb.com", "fbcdn.net", "facebook.net", "fbsbx.com", "meta.com"],
        auth_domains: &[],
        media: &["instagram.com"],
        width: None,
        enabled_by_default: true,
    },
    App {
        id: "facebook",
        name: "Facebook",
        icon: "facebook",
        // messenger.com was retired in April 2026; Facebook chats now live here.
        home: "https://www.facebook.com/messages/",
        home_path: "/messages",
        colors: &["#4d9bff", "#0866ff"],
        domains: &["facebook.com", "messenger.com", "fb.com", "fbcdn.net", "facebook.net", "fbsbx.com", "meta.com"],
        auth_domains: &[],
        media: &["facebook.com", "messenger.com"],
        width: None,
        enabled_by_default: true,
    },
    App {
        id: "x",
        name: "X",
        icon: "x",
        home: "https://x.com/messages",
        home_path: "/messages",
        colors: &["#ffffff", "#a1a1aa"],
        domains: &["x.com", "twitter.com", "twimg.com"],
        auth_domains: &["accounts.google.com", "appleid.apple.com"],
        media: &["x.com", "twitter.com"],
        width: None,
        enabled_by_default: true,
    },
    App {
        id: "discord",
        name: "Discord",
        icon: "discord",
        home: "https://discord.com/channels/@me",
        home_path: "/channels",
        colors: &["#8b93ff", "#5865f2"],
        domains: &["discord.com", "discordapp.com", "discordapp.net", "discord.gg", "discord.media"],
        auth_domains: &[],
        media: &["discord.com"],
        width: Some(800), // server list + channel list + chat don't fit in less
        enabled_by_default: true,
    },
    App {
        id: "telegram",
        name: "Telegram",
        icon: "telegram",
        home: "https://web.telegram.org/k/",
        home_path: "/k/",
        colors: &["#6fcbf7", "#2aabee"],
        domains: &["web.telegram.org", "telegram.org", "t.me"],
        auth_domains: &[],
        media: &["web.telegram.org"],
        width: None,
        enabled_by_default: false,
    },
    App {
        id: "whatsapp",
        name: "WhatsApp",
        icon: "whatsapp",
        home: "https://web.whatsapp.com/",
        home_path: "/",
        colors: &["#6ee89b", "#25d366"],
        domains: &["web.whatsapp.com", "whatsapp.com", "whatsapp.net"],
        auth_domains: &[],
        media: &["web.whatsapp.com"],
        width: Some(700), // chat list + conversation side by side
        enabled_by_default: false,
    },
    App {
        id: "spotify",
        name: "Spotify",
        icon: "spotify",
        home: "https://open.spotify.com/",
        home_path: "/",
        colors: &["#5ee38a", "#1db954"],
        domains: &["spotify.com", "scdn.co", "spotifycdn.com", "spotify.link"],
        auth_domains: &["accounts.google.com", "appleid.apple.com", "facebook.com"],
        media: &[],       // no calls or voice messages
        width: Some(760), // the library on the side, and the player's controls
        enabled_by_default: false,
    },
];

/// What kind of app an id is: a built-in's own id ("discord"), the built-in an account copy is of
/// ("facebook~2" -> "facebook"), or "web" for an app the user added ("web-3"). Code that treats one
/// app specially compares its kind, so copies get the same treatment.
pub fn kind(id: &str) -> &str {
    if id.starts_with("web-") {
        return "web";
    }
    id.split_once('~').map_or(id, |(base, _)| base)
}

pub fn get(id: &str) -> Option<&'static App> {
    CATALOG.iter().find(|a| a.id == id).or_else(|| EXTRA.read().ok()?.iter().find(|a| a.id == id).copied())
}

/// Every app: the built-ins, then the ones the user added (sites and second accounts).
pub fn all() -> Vec<&'static App> {
    CATALOG.iter().chain(EXTRA.read().map(|e| e.clone()).unwrap_or_default()).collect()
}

pub fn ids() -> std::vec::IntoIter<&'static str> {
    all().into_iter().map(|a| a.id).collect::<Vec<_>>().into_iter()
}

/// The built-in apps only (a new install's defaults).
pub fn builtin_ids() -> impl Iterator<Item = &'static str> {
    CATALOG.iter().map(|a| a.id)
}

// ---- 1.9: apps the user adds — any chat site ("web-<n>") and second accounts ("facebook~2") ----

/// One added app as settings.json keeps it ("extraApps"). `url` only for a site; `name` may be
/// empty for a second account ("Facebook 2").
#[derive(Clone, Debug, PartialEq)]
pub struct Extra {
    pub id: String,
    pub name: String,
    pub url: String,
}

pub const MAX_EXTRA: usize = 10;

/// Sign-in pages an added site may open (in a small window or in the panel), like the built-ins'
/// auth_domains.
const WEB_SIGN_IN: &[&str] = &["accounts.google.com", "login.microsoftonline.com", "login.live.com", "appleid.apple.com"];

static EXTRA: std::sync::RwLock<Vec<&'static App>> = std::sync::RwLock::new(Vec::new());

/// "web-12" / "facebook~2": what the id says, or None if it isn't one ChatDock makes.
fn extra_kind(id: &str) -> Option<&'static App> {
    let digits = |s: &str| !s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(n) = id.strip_prefix("web-") {
        return digits(n).then_some(&WEB_KIND);
    }
    let (base, n) = id.split_once('~')?;
    CATALOG.iter().find(|a| a.id == base).filter(|_| digits(n) && n != "1")
}

/// The pattern an added site is built from (its own fields come from the user's entry).
const WEB_KIND: App = App {
    id: "web",
    name: "",
    icon: "web",
    home: "",
    home_path: "/",
    colors: &["#64748b", "#94a3b8"],
    domains: &[],
    auth_domains: WEB_SIGN_IN,
    media: &[], // no mic or camera for a site the user typed in
    width: None,
    enabled_by_default: false,
};

/// The entries in settings.json (or a backup) that are sound: known id patterns, each id once, a
/// site only over https, a short name with no control characters, at most MAX_EXTRA.
pub fn parse_extras(v: &Value) -> Vec<Extra> {
    let mut out: Vec<Extra> = Vec::new();
    for e in v.as_array().map(Vec::as_slice).unwrap_or_default() {
        let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let (id, name, url) = (s("id"), s("name").trim().to_string(), s("url"));
        let Some(kind) = extra_kind(&id) else { continue };
        let name_ok = name.chars().count() <= 40 && !name.chars().any(char::is_control);
        let url_ok = if kind.id == "web" {
            !name.is_empty() && url.len() <= 300 && https_host(&url).is_some_and(|h| h.contains('.'))
        } else {
            url.is_empty()
        };
        if name_ok && url_ok && !out.iter().any(|x| x.id == id) && out.len() < MAX_EXTRA {
            out.push(Extra { id, name, url });
        }
    }
    out
}

pub fn extras_json(list: &[Extra]) -> Value {
    Value::Array(list.iter().map(|e| serde_json::json!({ "id": e.id, "name": e.name, "url": e.url })).collect())
}

/// A site's own domain: its last two parts ("app.slack.com" -> "slack.com"), or three for a
/// country's second level ("chat.example.co.th" -> "example.co.th").
pub fn registrable(host: &str) -> String {
    let parts: Vec<&str> = host.split('.').collect();
    let n = parts.len();
    let take = if n >= 3 && parts[n - 1].len() == 2 && parts[n - 2].len() <= 3 { 3 } else { 2 };
    parts[n.saturating_sub(take)..].join(".")
}

/// Make the added apps the ones `get` and `ids` know (at start, and when the user adds or removes
/// one). Each is built once and kept for the run (a few hundred bytes), so `get` can keep
/// handing out `&'static App`.
pub fn set_extras(list: &[Extra]) {
    static BUILT: std::sync::Mutex<Vec<(Extra, &'static App)>> = std::sync::Mutex::new(Vec::new());
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    let apps: Vec<&'static App> = list
        .iter()
        .filter_map(|e| {
            if let Some((_, a)) = built.iter().find(|(x, _)| x == e) {
                return Some(*a);
            }
            let kind = extra_kind(&e.id)?;
            let app: &'static App = if kind.id == "web" {
                let domain = registrable(&https_host(&e.url)?);
                Box::leak(Box::new(App {
                    id: leak(e.id.clone()),
                    name: leak(e.name.clone()),
                    home: leak(e.url.clone()),
                    domains: Box::leak(vec![leak(domain)].into_boxed_slice()),
                    ..WEB_KIND
                }))
            } else {
                let n = e.id.split_once('~').map_or("2", |(_, n)| n);
                let name = if e.name.is_empty() { format!("{} {n}", kind.name) } else { e.name.clone() };
                Box::leak(Box::new(App { id: leak(e.id.clone()), name: leak(name), enabled_by_default: false, ..*kind }))
            };
            built.push((e.clone(), app));
            Some(app)
        })
        .collect();
    if let Ok(mut x) = EXTRA.write() {
        *x = apps;
    }
}

/// The next id for an added site or a second account: never one used before (the id is also the
/// name of its login store, so a reused one would open on the old login).
pub fn next_id(base: Option<&str>, counter: i64) -> String {
    take_id(base, counter).0
}

/// The next id and the counter to keep for the one after it (a second account starts at ~2, so the
/// counter moves past the number it took, not only one past the counter it was given).
pub fn take_id(base: Option<&str>, counter: i64) -> (String, i64) {
    let n = counter.max(if base.is_some() { 2 } else { 1 });
    let id = match base {
        None => format!("web-{n}"),
        Some(b) => format!("{b}~{n}"),
    };
    (id, n + 1)
}

fn host_matches(host: &str, list: &[&str]) -> bool {
    list.iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

fn https_host(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    if u.scheme() != "https" {
        return None;
    }
    u.host_str().map(|h| h.to_ascii_lowercase())
}

/// Does this https URL belong to the app (so it may stay inside the panel)?
pub fn owns(id: &str, url: &str) -> bool {
    match (get(id), https_host(url)) {
        (Some(a), Some(host)) => host_matches(&host, a.domains),
        _ => false,
    }
}

/// Hosts that only serve files (pictures, video, scripts) or run other people's content in a sandbox
/// (fbsbx.com: Facebook's games and shared files). They stay inside the panel like the rest of the
/// app, but never show notifications (nor use the mic and camera: see `media`).
const CONTENT_ONLY: &[&str] = &[
    "cdninstagram.com",
    "fbcdn.net",
    "facebook.net",
    "fbsbx.com",
    "twimg.com",
    "discordapp.net",
    "scdn.co",
    "spotifycdn.com",
    "whatsapp.net",
];

/// May this page of the app show notifications (its own site, not its file and sandbox hosts)?
pub fn may_notify(id: &str, url: &str) -> bool {
    owns(id, url) && https_host(url).is_some_and(|host| !host_matches(&host, CONTENT_ONLY))
}

/// May this https page use the mic and camera (the app's calls and voice messages)?
pub fn may_use_media(id: &str, url: &str) -> bool {
    match (get(id), https_host(url)) {
        (Some(a), Some(host)) => host_matches(&host, a.media),
        _ => false,
    }
}

/// The origins of `media`, for granting (and taking back) the mic and camera in the app's profile.
pub fn media_origins(id: &str) -> Vec<String> {
    get(id).map(|a| a.media.iter().flat_map(|d| [format!("https://{d}"), format!("https://www.{d}")]).collect()).unwrap_or_default()
}

pub fn is_auth_popup(id: &str, url: &str) -> bool {
    let (Some(a), Some(host)) = (get(id), https_host(url)) else { return false };
    if !host_matches(&host, a.auth_domains) {
        return false;
    }
    // facebook.com is a sign-in only on its sign-in pages (Spotify's "Continue with Facebook");
    // any other Facebook link opens in the browser
    if host_matches(&host, &["facebook.com"]) {
        let path = Url::parse(url).map(|u| u.path().to_ascii_lowercase()).unwrap_or_default();
        return path.contains("/dialog/")
            || path.starts_with("/login")
            || path.starts_with("/checkpoint")
            || path.starts_with("/two_step_verification");
    }
    true
}

/// l.facebook.com/l.php?u=<real link> and friends: Meta's "you are leaving" redirects. Only on
/// Meta's own hosts: any other site's /l.php is just a page.
pub fn is_link_shim(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else { return false };
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    let meta = ["facebook.com", "instagram.com", "messenger.com"];
    let shim_host = ["l.", "lm."].iter().any(|p| host.strip_prefix(p).is_some_and(|rest| meta.contains(&rest)));
    shim_host || (u.path() == "/l.php" && host_matches(&host, &meta))
}

/// The real link inside a link shim (read as an address and written back in its standard form, so
/// no raw quotes or spaces reach Windows), else the URL itself.
pub fn unshim(url: &str) -> String {
    if is_link_shim(url) {
        if let Ok(u) = Url::parse(url) {
            if let Some((_, inner)) = u.query_pairs().find(|(k, _)| k == "u") {
                if let Ok(real) = Url::parse(&inner) {
                    if real.scheme() == "http" || real.scheme() == "https" {
                        return real.to_string();
                    }
                }
            }
        }
    }
    url.to_string()
}

pub fn keep_inside(id: &str, url: &str) -> bool {
    (owns(id, url) || is_auth_popup(id, url)) && !is_link_shim(url)
}

/// Programs a clicked link may open: e-mail and the apps' own desktop apps. Nothing else, so a
/// link can never start one of Windows' riskier handlers (ms-msdt:, search-ms:, …).
pub const APP_SCHEMES: [&str; 5] = ["mailto", "spotify", "discord", "tg", "whatsapp"];

pub fn app_scheme(url: &str) -> bool {
    // The address goes into the program's command line as "%1": a quote would end it and add
    // arguments of its own, and without quotes a space would. (Web addresses arrive escaped.)
    if url.chars().any(|c| c == '"' || c.is_whitespace() || c.is_control()) {
        return false;
    }
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    APP_SCHEMES.contains(&scheme.as_str())
}

/// An address on this PC (localhost, *.localhost, 127.x, ::1, ::, 0.0.0.0, however it is written):
/// the chat sites have no business with programs listening here.
pub fn is_this_pc(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else { return false };
    let Some(host) = u.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return addr_is_local(ip);
    }
    host == "localhost" || host.ends_with(".localhost")
}

/// An address of this PC: loopback or unspecified, also written as IPv4 inside IPv6 (the LAN is
/// not "this PC").
pub fn addr_is_local(ip: std::net::IpAddr) -> bool {
    let v4 = match ip {
        std::net::IpAddr::V4(v4) => Some(v4),
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped(),
    };
    ip.is_loopback() || ip.is_unspecified() || v4.is_some_and(|v| v.is_loopback() || v.is_unspecified())
}

/// What a chat page's request needs before it may go.
#[derive(Debug, PartialEq)]
pub enum HttpCheck {
    /// this PC however it is written
    Block,
    Allow,
    /// plain http to a name: a name can point at this PC (127.0.0.1.nip.io), so it is looked up
    Resolve(String),
}

pub fn http_check(url: &str) -> HttpCheck {
    if is_this_pc(url) {
        return HttpCheck::Block;
    }
    let Ok(u) = Url::parse(url) else { return HttpCheck::Allow };
    let host = u.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']');
    if u.scheme() != "http" || host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
        return HttpCheck::Allow; // an address (not this PC, checked above) needs no lookup
    }
    HttpCheck::Resolve(host.trim_end_matches('.').to_ascii_lowercase())
}

type LocalCache = std::collections::HashMap<String, (bool, std::time::Instant)>;
static LOCAL_NAMES: std::sync::Mutex<Option<LocalCache>> = std::sync::Mutex::new(None);
const LOCAL_NAME_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// What a lookup of `host` said in the last 5 minutes (None: not asked lately).
pub fn cached_local(host: &str) -> Option<bool> {
    let names = LOCAL_NAMES.lock().ok()?;
    names.as_ref()?.get(host).filter(|(_, at)| at.elapsed() < LOCAL_NAME_TTL).map(|(local, _)| *local)
}

/// `host` points at this PC (looked up; blocking, so never on the UI thread). A name that
/// doesn't resolve isn't this PC. Remembered for 5 minutes.
pub fn resolves_local(host: &str) -> bool {
    use std::net::ToSocketAddrs;
    let local = (host, 80).to_socket_addrs().map(|mut a| a.any(|s| addr_is_local(s.ip()))).unwrap_or(false);
    if let Ok(mut names) = LOCAL_NAMES.lock() {
        let names = names.get_or_insert_with(Default::default);
        if names.len() > 500 {
            names.retain(|_, (_, at)| at.elapsed() < LOCAL_NAME_TTL);
        }
        names.insert(host.to_string(), (local, std::time::Instant::now()));
    }
    local
}

/// Voice / video call pages open in their own small window.
pub fn is_call_url(id: &str, url: &str) -> bool {
    if !owns(id, url) {
        return false;
    }
    let Ok(u) = Url::parse(url) else { return false };
    u.path_segments()
        .map(|mut segs| segs.any(|s| ["videocall", "groupcall", "call", "calls", "rtc"].contains(&s.to_ascii_lowercase().as_str())))
        .unwrap_or(false)
}

/// The site's normal title (not a "someone messaged you" flash).
pub fn plain_title(id: &str, title: &str) -> bool {
    let t = title.to_lowercase();
    match kind(id) {
        "instagram" => t.contains("instagram"),
        "facebook" => t.contains("facebook") || t.contains("messenger"),
        "x" => {
            let trimmed = title.trim_end();
            let ends_with_x = trimmed.ends_with('X') || trimmed.ends_with('x');
            let before = trimmed.chars().rev().nth(1);
            (ends_with_x && (trimmed.len() == 1 || matches!(before, Some(' ') | Some('/')))) || t.contains("twitter")
        }
        "discord" => t.contains("discord"),
        "telegram" => t.contains("telegram"),
        "whatsapp" => t.contains("whatsapp"),
        "spotify" => true, // the song playing
        // a site the user added: plain unless it shows a count ("(3) Slack") or a mark ("* Slack")
        "web" => {
            let s = title.trim_start();
            !(s.starts_with('(') || s.starts_with('*') || s.starts_with('\u{2022}'))
        }
        _ => false,
    }
}

/// Origins that may show notifications from the start: the app's own pages, not its file and
/// sandbox hosts. (The mic and camera: media_origins.)
pub fn notification_origins(id: &str) -> Vec<String> {
    let Some(a) = get(id) else { return Vec::new() };
    let mut out = Vec::new();
    if let Ok(u) = Url::parse(a.home) {
        out.push(u.origin().ascii_serialization());
    }
    for d in a.domains.iter().filter(|d| !CONTENT_ONLY.contains(d)) {
        for o in [format!("https://{d}"), format!("https://www.{d}")] {
            if !out.contains(&o) {
                out.push(o);
            }
        }
    }
    out
}

/// The file and sandbox hosts' origins that versions before 1.7.3 let show notifications.
pub fn content_only_origins(id: &str) -> Vec<String> {
    let Some(a) = get(id) else { return Vec::new() };
    a.domains.iter().filter(|d| CONTENT_ONLY.contains(d)).flat_map(|d| [format!("https://{d}"), format!("https://www.{d}")]).collect()
}

/// Whether an address is on the app's own site (its domains), e.g. not a blank page or a sign-in
/// at Google.
pub fn on_own_site(id: &str, url: &str) -> bool {
    let rest = url.strip_prefix("https://").unwrap_or("");
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    get(id).is_some_and(|a| a.domains.iter().any(|d| host == *d || host.ends_with(&format!(".{d}"))))
}

/// Whether an app's page is its login page (1.9: "logged out", no pop-ups until the user logs in).
/// Told by the address only (host and path; nothing in the page is read). Telegram and WhatsApp
/// keep one address signed in or not, so they are never told.
pub fn logged_out(id: &str, url: &str) -> bool {
    let rest = url.strip_prefix("https://").unwrap_or("");
    let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    let path = path.split(['?', '#']).next().unwrap_or("");
    let on = |site: &str| host == site || host.ends_with(&format!(".{site}"));
    match kind(id) {
        "instagram" => on("instagram.com") && path.starts_with("accounts/login"),
        "facebook" => on("facebook.com") && (path.starts_with("login") || path.starts_with("checkpoint")),
        // (logged out, x.com sends a page to i/jf/onboarding/web)
        "x" => {
            (on("x.com") || on("twitter.com"))
                && (path == "login" || path.starts_with("i/flow/login") || path == "i/flow/signup" || path.starts_with("i/jf/onboarding"))
        }
        "discord" => on("discord.com") && path.starts_with("login"),
        "spotify" => host == "accounts.spotify.com" && path.split('/').any(|p| p == "login"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_added_app_gets_an_id_never_used_before() {
        // a fresh install: two second accounts of Facebook, then a site
        let (a, n) = take_id(Some("facebook"), 1);
        let (b, n) = take_id(Some("facebook"), n);
        let (c, n) = take_id(None, n);
        assert_eq!((a.as_str(), b.as_str(), c.as_str()), ("facebook~2", "facebook~3", "web-4"));
        assert_eq!(n, 5);
        assert_eq!(take_id(None, 1), ("web-1".to_string(), 2));
    }

    fn extra(id: &str, name: &str, url: &str) -> Extra {
        Extra { id: id.into(), name: name.into(), url: url.into() }
    }

    #[test]
    fn an_added_sites_title_is_plain_unless_it_shows_a_count() {
        assert!(plain_title("web-1", "Slack | general"));
        assert!(!plain_title("web-1", "(3) Slack | general"));
        assert!(!plain_title("web-1", "* Slack"));
        assert!(plain_title("facebook~2", "Facebook")); // a copy reads its kind's titles
    }

    #[test]
    fn added_apps_and_account_copies_are_taken_only_when_sound() {
        let v = serde_json::json!([
            { "id": "web-1", "name": "Slack", "url": "https://app.slack.com/client" },
            { "id": "facebook~2", "name": "" },
            { "id": "web-2", "name": "Old", "url": "http://example.com/" },      // not https
            { "id": "web-x", "name": "Bad", "url": "https://example.com/" },     // id
            { "id": "line~2", "name": "" },                                       // no such app
            { "id": "web-3", "name": "a".repeat(41), "url": "https://a.com/" },  // name too long
            { "id": "web-1", "name": "Again", "url": "https://b.com/" },          // same id twice
        ]);
        let got = parse_extras(&v);
        assert_eq!(got, vec![extra("web-1", "Slack", "https://app.slack.com/client"), extra("facebook~2", "", "")]);
        let many: Vec<_> =
            (1..=15).map(|n| serde_json::json!({ "id": format!("web-{n}"), "name": "S", "url": "https://s.com/" })).collect();
        assert_eq!(parse_extras(&serde_json::json!(many)).len(), MAX_EXTRA);
    }

    #[test]
    fn a_sites_own_domain_is_its_last_two_parts_or_three_for_country_domains() {
        assert_eq!(registrable("app.slack.com"), "slack.com");
        assert_eq!(registrable("teams.microsoft.com"), "microsoft.com");
        assert_eq!(registrable("chat.example.co.th"), "example.co.th");
        assert_eq!(registrable("example.com"), "example.com");
    }

    #[test]
    fn an_added_app_and_a_copy_are_found_and_treated_like_their_kind() {
        set_extras(&[extra("web-7", "Slack", "https://app.slack.com/client"), extra("discord~3", "", "")]);
        let web = get("web-7").expect("added app");
        assert_eq!((web.name, web.home, web.icon), ("Slack", "https://app.slack.com/client", "web"));
        assert!(owns("web-7", "https://files.slack.com/x"));
        assert!(!owns("web-7", "https://example.com/"));
        assert!(keep_inside("web-7", "https://accounts.google.com/o/oauth2/auth")); // sign in with Google
        assert!(!may_use_media("web-7", "https://app.slack.com/client")); // no mic or camera for added sites
        let copy = get("discord~3").expect("copy");
        assert_eq!(copy.name, "Discord 3");
        assert_eq!(copy.home, get("discord").unwrap().home);
        assert!(ids().any(|id| id == "discord~3"));
        assert!(builtin_ids().all(|id| !id.contains('~')));
        set_extras(&[]);
        assert!(get("web-7").is_none());
    }

    #[test]
    fn an_account_copy_and_a_custom_app_say_what_kind_they_are() {
        assert_eq!(kind("discord"), "discord");
        assert_eq!(kind("facebook~2"), "facebook");
        assert_eq!(kind("web-3"), "web");
        assert_eq!(kind("x"), "x");
    }

    #[test]
    fn a_login_page_is_told_by_its_address_only() {
        assert!(logged_out("instagram", "https://www.instagram.com/accounts/login/?next=%2Fdirect%2Finbox%2F"));
        assert!(!logged_out("instagram", "https://www.instagram.com/direct/inbox/"));
        assert!(logged_out("facebook", "https://www.facebook.com/login/?next=https%3A%2F%2Fwww.facebook.com%2Fmessages%2F"));
        assert!(logged_out("facebook", "https://www.facebook.com/login.php"));
        assert!(!logged_out("facebook", "https://www.facebook.com/messages/t/123"));
        assert!(logged_out("x", "https://x.com/i/flow/login"));
        assert!(logged_out("x", "https://x.com/login"));
        assert!(logged_out("x", "https://x.com/i/jf/onboarding/web"));
        assert!(!logged_out("x", "https://x.com/messages"));
        assert!(logged_out("discord", "https://discord.com/login?redirect_to=%2Fchannels%2F%40me"));
        assert!(!logged_out("discord", "https://discord.com/channels/@me"));
        assert!(logged_out("spotify", "https://accounts.spotify.com/en/login?continue=x"));
        assert!(!logged_out("spotify", "https://open.spotify.com/"));
        // a chat about "login" isn't a login page; another site's /login isn't this app's
        assert!(!logged_out("discord", "https://discord.com/channels/1/2?q=login"));
        assert!(!logged_out("instagram", "https://evil.example/accounts/login/"));
        // Telegram and WhatsApp keep one address signed in or not: never told
        assert!(!logged_out("telegram", "https://web.telegram.org/k/"));
        assert!(on_own_site("instagram", "https://www.instagram.com/direct/inbox/"));
        assert!(!on_own_site("instagram", "about:blank"));
        assert!(!on_own_site("x", "https://accounts.google.com/o/oauth2"));
        assert!(!on_own_site("discord", "https://discord.com.evil.example/"));
    }

    #[test]
    fn this_pc_is_loopback_and_unspecified_not_the_lan() {
        for a in ["127.0.0.1", "127.9.9.9", "::1", "::ffff:127.0.0.1", "0.0.0.0", "::"] {
            assert!(addr_is_local(a.parse().unwrap()), "{a}");
        }
        for a in ["192.168.1.1", "10.0.0.1", "8.8.8.8", "2001:4860:4860::8888"] {
            assert!(!addr_is_local(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn plain_http_by_name_is_looked_up_before_it_goes() {
        assert_eq!(http_check("http://127.0.0.1:8080/"), HttpCheck::Block);
        assert_eq!(http_check("https://localhost/"), HttpCheck::Block);
        assert_eq!(http_check("http://127.0.0.1.nip.io:8080/x"), HttpCheck::Resolve("127.0.0.1.nip.io".into()));
        assert_eq!(http_check("http://Example.COM/"), HttpCheck::Resolve("example.com".into()));
        // https cannot reach a local plain service under a borrowed name (its certificate won't match)
        assert_eq!(http_check("https://127.0.0.1.nip.io/"), HttpCheck::Allow);
        // an address that isn't this PC needs no lookup
        assert_eq!(http_check("http://192.168.1.10/"), HttpCheck::Allow);
        assert_eq!(http_check("data:text/plain,x"), HttpCheck::Allow);
    }

    #[test]
    fn a_name_for_this_pc_is_found_and_remembered() {
        assert!(resolves_local("localhost"));
        assert_eq!(cached_local("localhost"), Some(true));
        assert_eq!(cached_local("never-asked.invalid"), None);
    }

    #[test]
    fn notifications_only_from_the_apps_own_pages() {
        assert!(may_notify("instagram", "https://www.instagram.com/direct/inbox/"));
        assert!(may_notify("facebook", "https://www.facebook.com/messages/"));
        assert!(may_notify("discord", "https://discord.com/channels/@me"));
        // file and sandbox hosts (Facebook runs other people's games and files on fbsbx.com)
        assert!(!may_notify("facebook", "https://apps-123.apps.fbsbx.com/game"));
        assert!(!may_notify("instagram", "https://scontent.cdninstagram.com/v/t51.jpg"));
        assert!(!may_notify("discord", "https://media.discordapp.net/attachments/1.png"));
        assert!(!may_notify("spotify", "https://i.scdn.co/image/1"));
        // not the app's at all, or not https
        assert!(!may_notify("discord", "https://discord.com.evil.example/"));
        assert!(!may_notify("instagram", "http://www.instagram.com/"));
    }

    #[test]
    fn content_hosts_get_no_standing_permissions() {
        let granted = notification_origins("facebook");
        assert!(granted.contains(&"https://www.facebook.com".to_string()));
        assert!(!granted.iter().any(|o| o.contains("fbsbx.com") || o.contains("fbcdn.net")));
        assert!(content_only_origins("facebook").contains(&"https://www.fbsbx.com".to_string()));
        assert!(content_only_origins("x").iter().all(|o| o.contains("twimg.com")));
    }

    #[test]
    fn link_shims_only_on_metas_hosts_and_in_standard_form() {
        let fb = "https://l.facebook.com/l.php?u=https%3A%2F%2Fexample.com%2Fa%20b%22c&h=x";
        assert!(is_link_shim(fb));
        assert_eq!(unshim(fb), "https://example.com/a%20b%22c");
        assert!(is_link_shim("https://www.facebook.com/l.php?u=https%3A%2F%2Fexample.com"));
        assert!(!is_link_shim("https://evil.example/l.php?u=https%3A%2F%2Fx.com")); // not Meta's
        assert_eq!(unshim("https://evil.example/l.php?u=https%3A%2F%2Fx.com"), "https://evil.example/l.php?u=https%3A%2F%2Fx.com");
        assert_eq!(
            unshim("https://l.facebook.com/l.php?u=file%3A%2F%2F%2FC%3A%2Fx"),
            "https://l.facebook.com/l.php?u=file%3A%2F%2F%2FC%3A%2Fx"
        );
    }

    #[test]
    fn addresses_on_this_pc_however_they_are_written() {
        for url in [
            "http://127.0.0.1:6463/rpc",
            "http://127.0.0.2:8080/",
            "https://localhost/",
            "http://evil.localhost:3000/",
            "http://[::1]/",
            "http://0.0.0.0:8000/",
            "http://2130706433/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost./",
            "https://127.1/",
            "http://[::]/",
        ] {
            assert!(is_this_pc(url), "{url}");
        }
        for url in [
            "https://example.com/?next=http://localhost",
            "http://192.168.1.1/",
            "https://localhost.example.com/",
            "https://127.example.com/",
            "mailto:a@b.c",
        ] {
            assert!(!is_this_pc(url), "{url}");
        }
    }

    #[test]
    fn only_email_and_the_apps_own_programs() {
        assert!(
            app_scheme("mailto:a@b.c")
                && app_scheme("spotify:track:1")
                && app_scheme("discord://-/channels/1")
                && app_scheme("TG://resolve")
        );
        assert!(
            !app_scheme("ms-msdt:/id PCWDiagnostic")
                && !app_scheme("search-ms:query=x")
                && !app_scheme("file:///C:/x")
                && !app_scheme("https://x.com")
        );
        // a quote or a space would add arguments to the program's command line
        assert!(!app_scheme("spotify:x\" --gpu-launcher=\"calc") && !app_scheme("discord://x y") && !app_scheme("tg://x\ty"));
    }

    #[test]
    fn mic_and_camera_only_on_the_apps_own_call_pages() {
        assert!(may_use_media("facebook", "https://www.facebook.com/groupcall/ROOM"));
        assert!(may_use_media("instagram", "https://www.instagram.com/direct/t/1/"));
        assert!(may_use_media("discord", "https://discord.com/channels/@me"));
        assert!(!may_use_media("facebook", "https://www.fbsbx.com/x")); // other people's code
        assert!(!may_use_media("instagram", "https://scontent.cdninstagram.com/v.mp4"));
        assert!(!may_use_media("discord", "https://cdn.discordapp.com/x"));
        assert!(!may_use_media("spotify", "https://open.spotify.com/"));
        assert!(!may_use_media("facebook", "http://www.facebook.com/")); // https only
        assert!(media_origins("spotify").is_empty());
        assert!(media_origins("facebook").contains(&"https://www.facebook.com".to_string()));
    }
}
