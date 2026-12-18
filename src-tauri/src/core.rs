//! The app state and the rules that decide what happens. It lives on the main thread only;
//! everything else reaches it through later() / timer() (see rt.rs).
//!
//!   hidden --(cursor held on the dock edge)--> white tab --(click)--> panel slides in
//!   hidden --(global hotkey / tray click)-------------------------> panel slides in
//!   panel  --(click elsewhere / hotkey / Esc Esc / hide button)----> slides out, focus back to the game

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use serde_json::{json, Map, Value};
use tauri::{Emitter, WebviewWindow};

use crate::{apps, autostart, chats, edge, i18n, identify, inbox, log, rt, settings::Settings, site_log, toasts, tray, updater, win32};

pub const REPO_URL: &str = "https://github.com/ResinCoreAI/ChatDock";
/// A throw-away copy of ChatDock for testing installs and updates ("ChatDockUpdTest.exe"): its own
/// data folder, "start with Windows" entry and single-instance lock, so it never touches the real one.
pub const TEST_PRODUCT: &str = "ChatDockUpdTest";

pub fn test_product() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().eq_ignore_ascii_case(TEST_PRODUCT)))
        .unwrap_or(false)
}
pub const HOTKEYS: [(&str, &str); 4] = [
    ("Control+Alt+C", "Ctrl + Alt + C"),
    ("Control+Alt+Space", "Ctrl + Alt + Space"),
    ("Control+Shift+Space", "Ctrl + Shift + Space"),
    ("Control+Alt+Z", "Ctrl + Alt + Z"),
];
pub const ZOOM_STEPS: [f64; 8] = [0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5];
const SLEEP_AFTER_MS: i64 = 10 * 60 * 1000;
/// How often an open call window is looked at (still open? sharing the screen?).
const CALL_WATCH_MS: u64 = 1000;
const COUNT_POPUP_GRACE_MS: i64 = 20_000;
pub const AUTO_RETRY_MS: u64 = 15_000;
/// How soon after its zero was trusted (3 s without a number) a site's number has to be back to
/// count as a blink (Facebook's: 0.8 s on 10-05). Later, it may be a reply after reading elsewhere.
const BLINK_MS: i64 = 15_000;
/// How long a page that has loaded has to go without a number in its title for that to be its
/// real count, nothing unread (its number comes a few seconds after the page, if it has one).
const SETTLED_MS: u64 = 60_000;

/// A site's number fell to nothing while ChatDock was watching: what it was, for a while.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CountDrop {
    pub site: u32,
    pub seen: u32,
    pub unread: u32,
    pub at: i64,
}

/// The number is back, `n`: as high as before the drop and soon enough to be the site's title
/// blinking (Facebook's loses its number for seconds at a time), not the user reading elsewhere —
/// reading lowers it, and what comes after that starts from the bottom again. (Only for sites whose
/// number counts more than chats: for the others "back as high" may well be a reply.)
fn count_blink(drop: &CountDrop, n: u32, now: i64) -> bool {
    n >= drop.site && now - drop.at < BLINK_MS
}

// ---------------------------------------------------------------------------------------------
// Command line
// ---------------------------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub struct Args {
    pub data_dir: PathBuf,
    pub profile: bool, // --profile=<dir>: a separate data folder (tests); never touches "start with Windows" (see test_folder)
    pub selftest: bool,
    pub selftest_only: Option<String>,
    pub shots: Option<PathBuf>,
    pub hidden: bool, // launched by "start with Windows"
    pub debug: bool,
    pub no_occlusion: bool,
    /// --extra-browser-args=<switches>: development builds on a test profile only (A/B of Chromium
    /// switches on a hidden desktop)
    pub extra_browser_args: Option<String>,
    /// --silent (with --profile): a test run that must not reach the user — no chime is ever
    /// played and the self-test never moves the real mouse pointer (scripts/quiet-test.ps1)
    pub silent: bool,
    /// pages drawn on the power-saving graphics card (LOW_POWER_GPU): on unless settings.json has
    /// "lowPowerGpu": false or ChatDock was started with --no-low-power-gpu (a PC where it draws badly)
    pub low_power_gpu: bool,
}

/// "lowPowerGpu" in the settings file (read before the settings themselves: the WebView2 switches
/// are fixed when the first page starts).
fn low_power_gpu_setting(data_dir: &std::path::Path) -> bool {
    std::fs::read_to_string(data_dir.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("lowPowerGpu").and_then(Value::as_bool))
        .unwrap_or(true)
}

impl Args {
    pub fn parse() -> Self {
        let argv: Vec<String> = std::env::args().skip(1).collect();
        let value = |name: &str| {
            let prefix = format!("--{name}=");
            argv.iter().find_map(|a| a.strip_prefix(&prefix).map(str::to_string))
        };
        let has = |name: &str| argv.iter().any(|a| a == &format!("--{name}"));
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        let own_dirs = ["ChatDock", "ChatDock-dev", TEST_PRODUCT].map(|n| base.join(n));
        let profile = test_folder(value("profile").map(PathBuf::from), &own_dirs);
        let selftest = has("selftest");
        let data_dir = profile.clone().unwrap_or_else(|| {
            // development builds and the test copy never touch a real install's data
            base.join(if test_product() {
                TEST_PRODUCT
            } else if cfg!(debug_assertions) {
                "ChatDock-dev"
            } else {
                "ChatDock"
            })
        });
        let low_power_gpu = !has("no-low-power-gpu") && low_power_gpu_setting(&data_dir);
        Args {
            low_power_gpu,
            data_dir,
            profile: profile.is_some(),
            selftest,
            selftest_only: value("selftest-only"),
            shots: value("shots").map(PathBuf::from),
            hidden: has("hidden"),
            debug: selftest || has("debug") || cfg!(debug_assertions),
            no_occlusion: has("no-occlusion"),
            extra_browser_args: value("extra-browser-args").filter(|_| cfg!(debug_assertions) && profile.is_some()),
            silent: has("silent") && profile.is_some(),
        }
    }

    pub fn webview_dir(&self) -> PathBuf {
        self.data_dir.join("WebView2")
    }

    /// Developer tools, browser keys and context menus in the pages: development builds only. In a
    /// released ChatDock --debug (or --selftest) only echoes the log, so no switch puts DevTools on
    /// the logged-in chats.
    pub fn dev_tools(&self) -> bool {
        self.debug && cfg!(debug_assertions)
    }

    /// Chromium switches for every WebView2 in ChatDock (they must be the same for all of them):
    /// no Windows passkey dialog, no WebRTC mDNS (it trips a firewall prompt) and local addresses
    /// never offered to WebRTC, less RAM (one process per site, no spare renderer, no back/forward
    /// cache), sound without a click first, and Edge's own extra UI and SmartScreen lookups off.
    pub fn browser_args(&self) -> String {
        chat_switches(self.no_occlusion, self.low_power_gpu, self.extra_browser_args.as_deref())
    }
}

/// Quiet hours: `from`–`to` in minutes after midnight; a `to` earlier than `from` runs past midnight
/// (23:00–08:00). From is inside, to is not; from = to is never.
pub fn in_quiet_hours(now: i64, from: i64, to: i64) -> bool {
    match from.cmp(&to) {
        std::cmp::Ordering::Less => now >= from && now < to,
        std::cmp::Ordering::Greater => now >= from || now < to,
        std::cmp::Ordering::Equal => false,
    }
}

/// Which apps sleep when unused (1.9's RAM saver). "off": the apps the user set to sleep, and those
/// that couldn't alert anyway (pop-ups and unread number both off); "saver": also the apps with
/// pop-ups off (their unread number waits until they're opened); "max": every app. A sleeping app
/// shows no pop-ups and no unread number until it's opened; the open app, music and calls never
/// sleep (sleep_check).
pub fn sleep_rule(level: &str, pref_sleep: bool, popups: bool, badge: bool) -> bool {
    match level {
        "max" => true,
        "saver" => pref_sleep || !popups,
        _ => pref_sleep || (!popups && !badge),
    }
}

/// How long unused before an app sleeps: 5 minutes on "max", else 10.
pub fn sleep_after_ms(level: &str) -> i64 {
    if level == "max" {
        5 * 60 * 1000
    } else {
        SLEEP_AFTER_MS
    }
}

/// Pages are drawn on the power-saving graphics card: on a laptop with a gaming one too, WebView2
/// took that one (125 MB of the game's video memory, 273 MB more RAM, and it kept the card awake).
/// A PC with one card is unchanged.
pub const LOW_POWER_GPU: &str = "--force_low_power_gpu";

fn chat_switches(no_occlusion: bool, low_power_gpu: bool, extra: Option<&str>) -> String {
    let mut off = vec![
        "WebAuthenticationUseNativeWinApi",
        "WebRtcHideLocalIpsWithMdns",
        "SpareRendererForSitePerProcess",
        "BackForwardCache",
        "msWebOOUI",
        "msPdfOOUI",
        "msSmartScreenProtection",
    ];
    if no_occlusion {
        off.push("CalculateNativeWinOcclusion");
    }
    let mut args = format!(
        "--disable-features={} --process-per-site --force-webrtc-ip-handling-policy=default_public_interface_only --autoplay-policy=no-user-gesture-required",
        off.join(",")
    );
    if low_power_gpu {
        args.push(' ');
        args.push_str(LOW_POWER_GPU);
    }
    if let Some(extra) = extra {
        args.push(' ');
        args.push_str(extra);
    }
    args
}

/// --profile=<dir> as a test folder of its own. ChatDock's own data folders (and an empty value)
/// don't count: that is the real app, which keeps its one-instance lock, and never a place for the
/// self-test (it switches settings around and logs out of apps).
fn test_folder(profile: Option<PathBuf>, own_dirs: &[PathBuf]) -> Option<PathBuf> {
    profile.filter(|p| !p.as_os_str().is_empty() && !own_dirs.iter().any(|d| same_folder(p, d)))
}

/// The same folder, however it is written ("C:/x/", "c:\X", a relative path).
fn same_folder(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let full = std::fs::canonicalize(p).or_else(|_| std::path::absolute(p)).unwrap_or_else(|_| p.to_path_buf());
        let s = full.to_string_lossy().replace('/', "\\").to_lowercase();
        s.strip_prefix(r"\\?\").unwrap_or(&s).trim_end_matches('\\').to_string()
    };
    norm(a) == norm(b)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PanelState {
    Hidden,
    Opening,
    Open,
    Closing,
}

impl PanelState {
    pub fn as_str(self) -> &'static str {
        match self {
            PanelState::Hidden => "hidden",
            PanelState::Opening => "opening",
            PanelState::Open => "open",
            PanelState::Closing => "closing",
        }
    }
    pub fn showing(self) -> bool {
        matches!(self, PanelState::Open | PanelState::Opening)
    }
}

#[derive(Clone)]
pub struct Win {
    pub w: WebviewWindow,
    pub hwnd: isize,
}

pub struct Core {
    pub args: Args,
    pub settings: Settings,
    pub lang: String,
    pub panel: Win,
    pub tab: Win,
    pub glow: Win,
    pub edgewin: Win,
    pub toastwin: Win,
    pub update_win: Option<Win>,
    /// "What's new" after an update
    pub whatsnew: updater::WhatsNew,
    pub intro: crate::intro::Intro,
    pub menu: crate::menu::Menu,
    /// the Browser tab (browser.rs)
    pub browser: crate::browser::Browser,
    /// "Show numbers on the screens" (Settings → Monitors)
    pub identify: identify::Identify,
    pub ready: HashSet<String>,
    pub own_hwnds: Vec<isize>,
    /// what each page's volume script said when asked (self-test)
    pub volume_states: HashMap<String, String>,
    /// the chat's hotkey another program holds, already said
    pub hotkey_warned: String,
    /// Call windows the chats opened (Messenger, Instagram): (window, app)
    pub call_windows: Vec<(isize, String)>,
    /// Looking for the call window a chat just asked for: the app, the windows there were, until when
    pub call_window_search: Option<(String, Vec<isize>, i64)>,
    /// Apps sharing the screen from a call window (the "… is sharing your screen" bar says so)
    pub bar_shares: HashSet<String>,
    /// self-test: whose windows count as the chats' browser's
    pub test_browser_pid: Option<u32>,
    /// the panel page's own child windows (Tauri's WebView): kept under the chat views
    pub panel_page_hwnds: Vec<isize>,
    /// chat views with a reload coming after their renderer crashed
    pub reload_pending: HashSet<String>,
    /// ChatDock is starting itself again (WebView2 stopped)
    pub recovering: bool,
    /// "Automatic" monitor: the one the dock is on right now (where the edge was used last, or where
    /// the mouse was when the hotkey was pressed); "" = the outermost monitor on the dock side
    pub dock_display: String,
    /// monitor scale and page scale the layout was last made for (to notice a Text size change)
    pub applied_scale: (f64, f64),
    /// ChatDock's own pages are being loaded again after their renderer crashed
    pub ui_reload_pending: bool,
    pub ui_crashes: Vec<i64>,
    /// the panel's current see-through level (255 = solid)
    pub panel_alpha: u8,
    /// while the resize grip is dragged: cursor x minus the panel's inner edge, physical px
    pub resize_grab: Option<i32>,
    pub chats: chats::Chats,
    // per app
    /// unread counts ChatDock shows: what the site counts minus what the user has already seen
    pub counts: HashMap<String, u32>,
    /// what each site counts right now (its page title, e.g. "(3) Instagram")
    pub site_counts: HashMap<String, u32>,
    /// apps whose current page has shown a number in its title. Until then what the site counts
    /// isn't known (a page that is still loading shows none), so "seen" isn't checked against it.
    pub counted_pages: HashSet<String>,
    pub load_state: HashMap<String, &'static str>,
    pub first_shown: HashMap<String, bool>,
    pub asleep: HashMap<String, bool>,
    /// 1.9: apps whose page is their login page (apps::logged_out), and those already told about
    pub logged_out: HashSet<String>,
    pub told_logged_out: HashSet<String>,
    /// logged out while a game or "do not disturb" held the notice: told when that ends
    pub login_notice_due: HashSet<String>,
    /// 1.9: Gaming was switched on by a full-screen game; the profile to go back to after it
    pub profile_watching: bool,
    /// checks in a row without the game, while auto-Gaming is on (profiles::game_seen)
    pub profile_gone: u32,
    pub last_used: HashMap<String, i64>,
    /// ChatDock's whole RAM in MB, read once a minute (the tray tooltip shows it)
    pub ram_mb: u64,
    pub zero_timers: HashMap<String, u64>,
    /// a page that finished loading: when it may count as having nothing unread (page_settled)
    pub settle_timers: HashMap<String, u64>,
    pub retry_timers: HashMap<String, u64>,
    pub fallback_timers: HashMap<String, u64>,
    pub last_flash: HashMap<String, (String, i64)>,
    /// a site's number that fell to nothing while ChatDock was watching, kept a while (count_blink)
    pub count_drops: HashMap<String, CountDrop>,
    /// numbers back after a blink: how many of them were shown before it (they don't pop up again)
    pub quiet_rises: HashMap<String, u32>,
    pub last_content_at: HashMap<String, i64>,
    /// 1.9: the song each Spotify tab shows in its title (for the edge's music buttons)
    pub now_playing: HashMap<String, String>,
    /// 1.9: one chat in a small window of its own (mini.rs)
    pub mini: crate::mini::Mini,
    pub load_started_at: HashMap<String, i64>,
    // panel
    pub panel_state: PanelState,
    pub help_mode: bool,
    pub settings_mode: bool,
    pub banner_shown: bool,
    pub banner_dismissed: bool,
    pub prev_foreground: isize,
    pub last_auto_hide_at: i64,
    pub blurred_while_opening: bool,
    /// when the panel finished opening, and how often the focus was taken back since (panel.rs stray_blur)
    pub opened_at: i64,
    pub focus_taken_back: u8,
    /// A window of the chats' browser has the focus (the "… is sharing your screen" bar): watching
    /// where the focus goes next, since a click elsewhere from there never reaches the panel.
    pub focus_watch: bool,
    /// self-test: a pretend foreground window
    pub test_foreground: Option<isize>,
    pub last_esc_at: i64,
    pub anim_gen: u64,
    pub anim_frames: u32,
    pub settings_timer: u64,
    pub toast_foreground: isize,
    // edge, pop-ups, updates
    pub edge: edge::EdgeState,
    /// push-to-talk: bumped by each press or release (an older one's retries stop), and when the
    /// mic switch was last clicked (Discord may take a moment to show it)
    pub mic_gen: u32,
    pub mic_click_at: Option<(std::time::Instant, bool)>,
    pub toasts: toasts::Toasts,
    pub upd: updater::UpdState,
    pub update_announced: String,
    pub pending_update_to: String,
    pub hotkey_ok: bool,
    /// the global hotkeys registered right now: (shortcut id, what it does)
    pub hotkeys: Vec<(u32, &'static str)>,
    pub autostart_cache: bool,
    pub dnd_timer: u64,
    pub save_timer: u64,
    pub quitting: bool,
}

thread_local! {
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
}

/// Windows is signing out or shutting down (set from the panel's window messages, and cleared again
/// when that is cancelled).
pub static SESSION_ENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn install(core: Core) {
    CORE.with(|c| *c.borrow_mut() = Some(core));
}

/// Run f with the app state, right now (main thread only). None if it is already in use: code that
/// can run inside another handler queues its work with later() instead.
pub fn with<R>(f: impl FnOnce(&mut Core) -> R) -> Option<R> {
    CORE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => guard.as_mut().map(f),
        Err(_) => None,
    })
}

type Job = Box<dyn FnOnce(&mut Core) + Send>;

fn run_job(f: Job) {
    let not_now = CORE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => match guard.as_mut() {
            Some(c) => {
                f(c);
                None
            }
            None => Some(f), // a page that loaded before the app state was set up
        },
        // It arrived through a message loop running inside other work on the app state (a menu, a
        // window message sent while that work moved a window): run it as soon as that is done.
        Err(_) => Some(f),
    });
    if let Some(f) = not_now {
        rt::after(5, move || run_job(f));
    }
}

/// Queue work for the app state, from any thread and from inside any callback.
pub fn later(f: impl FnOnce(&mut Core) + Send + 'static) {
    let job: Job = Box::new(f);
    rt::post(move || run_job(job));
}

/// Run work for the app state in `ms` milliseconds (returns an id for rt::cancel).
pub fn timer(ms: u64, f: impl FnOnce(&mut Core) + Send + 'static) -> u64 {
    let job: Job = Box::new(f);
    rt::after(ms, move || run_job(job))
}

/// A page sent a message (the Electron build's ipcRenderer.send channels, unchanged).
#[tauri::command]
pub fn ui_send(webview: tauri::Webview, channel: String, args: Vec<Value>) {
    let from = webview.label().to_string();
    later(move |c| c.on_ui(&from, &channel, args));
}

fn arg_str(args: &[Value], i: usize) -> String {
    args.get(i).and_then(Value::as_str).unwrap_or("").to_string()
}

pub fn clean_text(value: &str, max: usize) -> String {
    let s: String = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > max {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        s
    }
}

impl Core {
    pub fn t(&self, key: &str) -> String {
        i18n::t(&self.lang, key, &[])
    }

    pub fn tv(&self, key: &str, vars: &[(&str, String)]) -> String {
        i18n::t(&self.lang, key, vars)
    }

    pub fn build_name(&self, version: &str) -> String {
        i18n::build_name(&self.lang, version)
    }

    pub fn ui_lang(&self) -> String {
        let chosen = self.settings.str("lang");
        if i18n::is_lang(chosen) {
            chosen.to_string()
        } else {
            i18n::system_lang()
        }
    }

    pub fn emit(&self, label: &str, channel: &str, args: Value) {
        let _ = rt::app().emit_to(label, channel, args);
    }

    /// Settings are written shortly after the last change.
    pub fn save_soon(&mut self) {
        if self.save_timer != 0 || !self.settings.dirty {
            return;
        }
        self.save_timer = timer(400, |c| {
            c.save_timer = 0;
            c.settings.flush();
        });
    }

    pub fn set_setting(&mut self, key: &str, value: Value) {
        self.settings.set(key, value);
        self.save_soon();
    }

    pub fn enabled_apps(&self) -> Vec<&'static str> {
        apps::all().into_iter().filter(|a| self.settings.app_on(a.id)).map(|a| a.id).collect()
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        apps::get(id).is_some() && self.settings.app_on(id)
    }

    /// A tab ChatDock shows: a switched-on chat app, or the Browser when it's on.
    pub fn tab_on(&self, id: &str) -> bool {
        self.is_enabled(id) || (id == crate::browser::ID && self.browser_on())
    }

    /// ChatDock's tabs in order (Ctrl+1..9, Ctrl+Tab): the chat apps, then the Browser.
    pub fn tab_ids(&self) -> Vec<&'static str> {
        crate::browser::tab_order(self.enabled_apps(), self.browser_on())
    }

    /// The header's tabs in order (Ctrl+1..9): added sites share the Browser's one tab.
    pub fn header_tab_ids(&self) -> Vec<&'static str> {
        crate::browser::header_order(self.enabled_apps(), self.browser_on())
    }

    /// Who wrote lately and isn't one of the important people yet (Settings → Important people).
    pub fn recent_not_vip(&self) -> Vec<(String, String)> {
        let vips = self.settings.get("vips").clone();
        self.toasts.recent.iter().filter(|(a, n)| !crate::settings::vip_match(&vips, a, n)).cloned().collect()
    }

    /// The quick replies on pop-ups: the user's own, or the language's three.
    pub fn quick_replies(&self) -> Vec<String> {
        quick_list(self.settings.get("quickReplies"), &[self.t("quick.later"), self.t("quick.gaming"), self.t("quick.ok")])
    }

    pub fn active(&self) -> String {
        self.settings.str("active").to_string()
    }

    pub fn is_ours(&self, hwnd: isize) -> bool {
        hwnd != 0 && (self.is_own_window(hwnd) || self.is_chat_browser_window(hwnd))
    }

    /// ChatDock's own windows and the dialogs they own (a file picker, a menu).
    pub fn is_own_window(&self, hwnd: isize) -> bool {
        self.own_hwnds.contains(&hwnd) || self.own_hwnds.contains(&win32::root_owner(hwnd))
    }

    /// The chats' own WebView2 windows, e.g. the "… is sharing your screen" bar that takes the focus
    /// when a screen share starts: the chat must not hide for it.
    pub fn is_chat_browser_window(&self, hwnd: isize) -> bool {
        let pid = win32::window_pid(hwnd);
        (chats::browser_pid() != 0 && pid == chats::browser_pid())
            || (crate::browser::browser_pid() != 0 && pid == crate::browser::browser_pid())
        // the Browser tab's own process
    }

    // -----------------------------------------------------------------------------------------
    // Messages from the pages
    // -----------------------------------------------------------------------------------------
    pub fn on_ui(&mut self, from: &str, channel: &str, args: Vec<Value>) {
        let panel = from == "panel";
        match (channel, from) {
            ("ui:ready", _) => {
                self.ready.insert(from.to_string());
                if self.settings.bool("reduceMotion") {
                    self.apply_motion(Some(from));
                }
                match from {
                    "panel" | "tab" => {
                        let mut s = self.ui_state();
                        if from == "panel" && self.settings_mode {
                            s["settings"] = self.settings_state(); // Settings already open: not blank until the next refresh
                        }
                        self.emit(from, "state", json!([s]));
                    }
                    "update" => self.update_window_ready(),
                    "whatsnew" => self.whats_new_window_ready(),
                    "intro" => self.intro_ready(),
                    "toasts" => self.toasts_ready(),
                    "mini" => self.on_mini_message("mini:ready", &[]),
                    label if label.starts_with("ident-") => self.identify_ready(label),
                    _ => {}
                }
                if from == "panel" {
                    self.panel_page_ready();
                    self.browser_emit();
                }
            }
            ("app:select", "panel") => {
                let id = arg_str(&args, 0);
                if !self.tab_on(&id) {
                    return;
                }
                if self.settings_mode {
                    // an app tab leaves the settings screen (set_active wakes a sleeping app)
                    self.set_active(&id, false);
                    self.close_settings();
                } else if self.help_mode {
                    // clicking an app on the welcome / help screen means "take me there"
                    self.set_active(&id, false);
                    self.finish_onboarding(None);
                } else if id == self.active() && self.view_showable(&id) {
                    if id != crate::browser::ID {
                        self.go_home(&id);
                    }
                } else if id == self.active() && id == crate::browser::ID {
                    // (already on screen)
                } else {
                    self.set_active(&id, true);
                }
            }
            ("panel:reload" | "panel:retry", "panel") => {
                let id = self.active();
                if id == crate::browser::ID {
                    self.browser_reload();
                } else {
                    self.reload_app(&id, false);
                }
            }
            ("panel:pin", "panel") => {
                let pinned = !self.settings.bool("pinned");
                self.set_pref("pinned", json!(pinned));
            }
            ("panel:hide", "panel") => self.close_panel(true, "hide button"),
            ("panel:settings", "panel") => {
                if self.settings_mode {
                    self.close_settings()
                } else {
                    self.open_settings("", "header")
                }
            }
            ("panel:update", "panel") => {
                if self.upd.status == "ready" {
                    self.install_update();
                } else {
                    self.open_settings("updates", "header");
                }
            }
            ("settings:set", "panel") => {
                let key = arg_str(&args, 0);
                self.set_pref(&key, args.get(1).cloned().unwrap_or(Value::Null));
            }
            ("settings:app", "panel") => {
                if let Some(on) = args.get(1).and_then(Value::as_bool) {
                    self.set_app_enabled(&arg_str(&args, 0), on);
                }
            }
            ("settings:app-pref", "panel") => {
                if let Some(v) = args.get(2).and_then(Value::as_bool) {
                    self.set_app_pref(&arg_str(&args, 0), &arg_str(&args, 1), v);
                }
            }
            ("settings:action", "panel") => {
                let name = arg_str(&args, 0);
                self.settings_action(&name, args.get(1).cloned().unwrap_or(Value::Null));
            }
            ("panel:resize-start", "panel") => self.resize_start(),
            ("panel:resize", "panel") => self.resize_to(),
            ("panel:resize-end", "panel") => {
                self.resize_to();
                self.resize_grab = None;
            }
            ("panel:volume", "panel") => {
                let id = arg_str(&args, 0);
                if let Some(level) = args.get(1).and_then(Value::as_f64) {
                    self.set_app_volume(&id, level);
                }
            }
            ("panel:sounds-on", "panel") => {
                self.set_pref("muted", json!(false));
            }
            ("panel:sound", "panel") => {
                let id = arg_str(&args, 0);
                let on = args.get(1).and_then(Value::as_bool).unwrap_or(true);
                if apps::get(&id).is_some() {
                    self.set_app_pref(&id, "sound", on);
                }
            }
            ("panel:zoom-reset", "panel") => {
                let id = self.active();
                self.zoom_step(&id, 0);
            }
            ("onboarding:done", "panel") => {
                let autostart = args.first().and_then(|o| o.get("autostart")).and_then(Value::as_bool);
                self.finish_onboarding(autostart);
            }
            ("banner:dismiss", "panel") => {
                self.banner_shown = false;
                self.banner_dismissed = true;
                self.layout_views();
                self.broadcast_state();
            }
            ("tab:log", "tab") => log!("tab renderer: {}", clean_text(&arg_str(&args, 0), 200)),
            (c, "mini") if c.starts_with("mini:") => self.on_mini_message(c, &args),
            ("panel:miniBack", "panel") => self.mini_close(),
            ("tab:control", "tab") => {
                let (app, action) = (arg_str(&args, 0), arg_str(&args, 1));
                self.on_tab_control(&app, &action);
            }
            ("tab:menu", "tab") => {
                let id = arg_str(&args, 0);
                self.open_edge_menu(&id);
            }
            ("tab:open", "tab") => {
                let id = arg_str(&args, 0);
                self.on_tab_open(&id, arg_str(&args, 1) == "call");
            }
            (c, "toasts") if c.starts_with("toast:") => self.on_toast_message(c, &args),
            ("whatsnew:size", "whatsnew") => {
                if let Some(h) = args.first().and_then(Value::as_f64) {
                    self.whats_new_size(h);
                }
            }
            ("whatsnew:close", "whatsnew") => {
                // game mode's explainer: "don't show this again" ticked or not
                if let Some(again) = args.first().and_then(|o| o.get("introAgain")).and_then(Value::as_bool) {
                    self.set_setting("gameModeIntro", json!(again));
                }
                self.close_whats_new(false);
            }
            ("whatsnew:releases", "whatsnew") => self.close_whats_new(true),
            ("intro:skip", "intro") => self.intro_finish(),
            ("menu:size", "menu") => {
                let num = |i: usize| args.get(i).and_then(Value::as_f64).unwrap_or(0.0);
                self.menu_size(num(0), num(1));
            }
            ("menu:pick", "menu") => self.menu_pick(&arg_str(&args, 0)),
            ("menu:close", "menu") => self.close_menu(true),
            ("add:menu", "panel") => {
                let num = |i: usize| args.get(i).and_then(Value::as_f64).unwrap_or(0.0);
                self.open_add_menu(num(0), num(1), num(2));
            }
            ("tab:menu", "panel") => self.open_tab_menu(&arg_str(&args, 0)),
            (c, "panel") if c.starts_with("browser:") => self.browser_ui(c, &args),
            _ => {
                if !panel {
                    log!("ignored message {channel} from {from}");
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // State for the pages
    // -----------------------------------------------------------------------------------------
    pub fn hotkey_label(&self) -> String {
        let acc = self.settings.str("hotkey");
        if acc.is_empty() {
            return String::new();
        }
        let label = HOTKEYS
            .iter()
            .find(|(a, _)| *a == acc)
            .map(|(_, l)| l.to_string())
            .unwrap_or_else(|| acc.replace("Control", "Ctrl").split('+').collect::<Vec<_>>().join(" + "));
        label.replace("Ctrl", &self.t("key.ctrl"))
    }

    pub fn shown_count(&self, id: &str) -> u32 {
        if self.settings.app_pref(id, "badge") {
            *self.counts.get(id).unwrap_or(&0)
        } else {
            0
        }
    }

    pub fn total_unread(&self) -> u32 {
        self.enabled_apps().iter().map(|id| self.shown_count(id)).sum()
    }

    pub fn preferred_app(&self) -> String {
        let with_unread: Vec<_> = self.enabled_apps().into_iter().filter(|id| self.shown_count(id) > 0).collect();
        if with_unread.len() == 1 {
            with_unread[0].to_string()
        } else {
            self.active()
        }
    }

    pub fn zoom_of(&self, id: &str) -> f64 {
        self.settings.get("zoom").get(id).and_then(Value::as_f64).unwrap_or(1.0)
    }

    pub fn ui_state(&self) -> Value {
        let active = self.active();
        let apps: Vec<Value> = self
            .enabled_apps()
            .iter()
            .map(|id| {
                let a = apps::get(id).unwrap();
                json!({ "id": a.id, "name": a.name, "icon": a.icon, "asleep": *self.asleep.get(*id).unwrap_or(&false), "loggedOut": self.logged_out.contains(*id) })
            })
            .collect();
        let counts: Map<String, Value> = apps::ids().map(|id| (id.to_string(), json!(self.shown_count(id)))).collect();
        let load: Map<String, Value> =
            apps::ids().map(|id| (id.to_string(), json!(self.load_state.get(id).copied().unwrap_or("loading")))).collect();
        let first: Map<String, Value> =
            apps::ids().map(|id| (id.to_string(), json!(*self.first_shown.get(id).unwrap_or(&false)))).collect();
        // "+" in the header: the apps that can still be switched on
        let mut more: Vec<Value> = apps::ids()
            .filter(|id| !self.is_enabled(id))
            .filter_map(apps::get)
            .map(|a| json!({ "id": a.id, "name": a.name, "icon": a.icon }))
            .collect();
        if !self.browser_on() {
            more.insert(0, json!({ "id": crate::browser::ID, "name": self.t("browser.name"), "icon": "browser" }));
        }
        json!({
            "apps": apps,
            "more": more,
            "browser": { "on": self.browser_on() },
            "accent": self.settings.str("accent"),
            "active": active,
            "counts": counts,
            "lang": self.lang,
            "langPref": self.settings.str("lang"),
            "load": load,
            "firstShown": first,
            "pinned": self.settings.bool("pinned"),
            "help": self.help_mode,
            "settingsOpen": self.settings_mode,
            "onboarded": self.settings.bool("onboarded"),
            "banner": self.banner_shown,
            "hotkey": if self.hotkey_ok { self.hotkey_label() } else { String::new() },
            "zoom": self.zoom_of(&active),
            "canAutostart": self.can_autostart(),
            "autostart": self.autostart_cache,
            "panel": self.panel_state.as_str(),
            // the panel's window is on screen: its page keeps still while it isn't (panel.css)
            "shown": win32::is_visible(self.panel.hwnd),
            "calls": self.call_chips().iter().map(|(app, kind)| json!({ "app": app, "kind": kind })).collect::<Vec<_>>(),
            "controls": self.edge_controls(),
            "mini": self.mini.app.as_deref().filter(|id| self.in_mini(id)),
            // each app's volume in ChatDock, and whether its sound is on (the header's speaker)
            "volumes": apps::ids().map(|id| (id.to_string(), json!(self.app_volume(id)))).collect::<Map<String, Value>>(),
            "soundOn": apps::ids().map(|id| (id.to_string(), json!(self.settings.app_pref(id, "sound")))).collect::<Map<String, Value>>(),
            "allMuted": self.settings.bool("muted"),
            "side": self.settings.str("side"),
            "dnd": self.dnd_active(),
            "update": {
                "status": self.upd.status,
                "version": self.upd.version,
                "percent": self.upd.percent,
                "build": i18n::build(&self.upd.version),
                "name": self.build_name(&self.upd.version),
            },
        })
    }

    /// The monitors for the map and the list in Settings, how the chat picks one ("auto", "one", or
    /// "missing": the picked one isn't connected), and a warning when the picked one's dock-side edge
    /// touches another monitor all the way (the mouse can't stop there).
    fn monitors_state(&self) -> (Vec<Value>, &'static str, Value) {
        let numbered = self.numbered_displays();
        let chat = self.target_display().id;
        let monitors = numbered
            .iter()
            .map(|(n, d)| {
                let ranges = |left: bool| self.outer_ranges(d, left).iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>();
                json!({
                    "key": d.key, "n": n, "label": self.monitor_label(d),
                    "x": d.bounds.x, "y": d.bounds.y, "w": d.bounds.w, "h": d.bounds.h, "hz": d.hz,
                    "primary": d.primary, "chat": d.id == chat,
                    "edges": { "left": ranges(true), "right": ranges(false) },
                })
            })
            .collect();
        let chosen = self.chosen_display();
        let picked = self.settings.get("displayId").as_str().is_some_and(|s| !s.is_empty());
        let mode = if chosen.is_some() {
            "one"
        } else if picked {
            "missing"
        } else {
            "auto"
        };
        let left = self.on_left();
        let seam = chosen
            .filter(|d| self.outer_share(d, left) < 0.1) // a sliver doesn't count
            .map(|d| {
                let number = |id: &str| numbered.iter().find(|(_, o)| o.id == id).map(|(n, _)| *n).unwrap_or(0);
                let beside = numbered.iter().find(|(_, o)| {
                    o.id != d.id
                        && (if left { o.bounds.right() == d.bounds.x } else { o.bounds.x == d.bounds.right() })
                        && o.bounds.y < d.bounds.bottom()
                        && o.bounds.bottom() > d.bounds.y
                });
                json!({
                    "n": number(&d.id),
                    "m": beside.map(|(n, _)| *n).unwrap_or(0),
                    "canSwitch": self.outer_share(&d, !left) >= 0.25,
                })
            })
            .unwrap_or(Value::Null);
        (monitors, mode, seam)
    }

    pub fn settings_state(&self) -> Value {
        let (monitors, mode, seam) = self.monitors_state();
        let mut prefs = Map::new();
        for key in PREF_KEYS {
            if key != "autostart" && key != "displayId" {
                prefs.insert(key.to_string(), self.settings.get(key).clone());
            }
        }
        prefs.insert("autostart".into(), json!(self.autostart_cache));
        prefs.insert("backups".into(), json!(self.backups()));
        prefs.insert("health".into(), self.health_state());
        let b = self.settings.get(crate::browser::ID);
        prefs.insert("browserSuggest".into(), json!(b["suggest"].as_bool().unwrap_or(true)));
        prefs.insert("browserRemember".into(), json!(b["remember"].as_bool().unwrap_or(true)));
        let browser = json!({ "on": self.browser_on(), "engine": crate::search::engine(b["engine"].as_str().unwrap_or("google")).name });
        // the picked monitor's key as the page knows it (a 1.5.x name that is still being matched
        // shows as that monitor), else what is saved, else "auto"
        let picked = self
            .chosen_display()
            .map(|d| d.key)
            .or_else(|| self.settings.get("displayId").as_str().filter(|s| !s.is_empty()).map(str::to_string))
            .unwrap_or_else(|| "auto".to_string());
        prefs.insert("displayId".into(), json!(picked));
        let memory = self.memory_stats();
        let extras = apps::parse_extras(self.settings.get("extraApps"));
        let catalog: Vec<Value> = apps::all()
            .into_iter()
            .map(|a| {
                json!({
                    "id": a.id, "name": a.name, "icon": a.icon, "on": self.is_enabled(a.id),
                    "kind": apps::kind(a.id), "added": extras.iter().any(|e| e.id == a.id),
                    "url": if apps::kind(a.id) == "web" { a.home } else { "" },
                    "asleep": *self.asleep.get(a.id).unwrap_or(&false),
                    "mb": memory.per_app.get(a.id).copied().unwrap_or(0),
                    "prefs": self.settings.app_prefs(a.id),
                })
            })
            .collect();
        let version = rt::version();
        json!({
            "prefs": prefs,
            "catalog": catalog,
            "browser": browser,
            "memory": memory.total,
            "langs": i18n::LANGS.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>(),
            "monitors": monitors,
            "monitorMode": mode,
            "chosenLabel": self.settings.str("displayLabel"),
            "seam": seam,
            "hotkeys": HOTKEYS.iter().map(|(acc, label)| json!({ "acc": acc, "label": label.replace("Ctrl", &self.t("key.ctrl")) })).collect::<Vec<_>>(),
            "hotkeyOk": self.hotkey_ok,
            "voiceKeys": VOICE_KEYS.iter().map(|(acc, label)| json!({ "acc": acc, "label": label.replace("Ctrl", &self.t("key.ctrl")) })).collect::<Vec<_>>(),
            "discord": self.discord_state(),
            "quickDefaults": [self.t("quick.later"), self.t("quick.gaming"), self.t("quick.ok")],
            "replyKeys": REPLY_KEYS.iter().map(|(acc, label)| json!({ "acc": acc, "label": label.replace("Ctrl", &self.t("key.ctrl")) })).collect::<Vec<_>>(),
            "pttKeys": PTT_KEYS.iter().map(|(code, label)| json!({ "code": code, "label": if label.starts_with("ptt.") { self.t(label) } else { label.to_string() } })).collect::<Vec<_>>(),
            "vips": self.settings.get("vips"),
            "recent": self.recent_not_vip().iter().map(|(app, name)| json!({ "app": app, "appName": apps::get(app).map(|a| a.name).unwrap_or(""), "name": name })).collect::<Vec<_>>(),
            "dndUntil": self.settings.get("dndUntil"),
            "quietNow": self.quiet_hours_now(),
            "update": self.update_state_json(),
            "version": version,
            "build": self.build_name(&version),
            "updateName": self.build_name(&self.upd.version),
            "whatsNew": self.whats_new_state(),
            "packaged": !cfg!(debug_assertions),
            "autostartAvailable": self.can_autostart(),
            "cookieEncryption": true,
            "cookiesMigrated": true,
            "repo": REPO_URL,
        })
    }

    pub fn broadcast_state(&mut self) {
        let s = self.ui_state();
        if self.ready.contains("panel") {
            let mut p = s.clone();
            if self.settings_mode {
                p["settings"] = self.settings_state();
            }
            self.emit("panel", "state", json!([p]));
        }
        if self.ready.contains("tab") {
            self.emit("tab", "state", json!([s]));
        }
        self.update_tray();
    }

    // -----------------------------------------------------------------------------------------
    // Settings: every value the settings screen may change, checked before it is used
    // -----------------------------------------------------------------------------------------
    fn pref_ok(&self, key: &str, v: &Value) -> bool {
        let one_of = |list: &[&str]| v.as_str().is_some_and(|s| list.contains(&s));
        let num_in = |list: &[f64]| v.as_f64().is_some_and(|n| list.iter().any(|x| (x - n).abs() < 1e-9));
        match key {
            "lang" => v.as_str().is_some_and(|s| s == "auto" || i18n::is_lang(s)),
            "side" => one_of(&["right", "left"]),
            "edgeMode" => one_of(&["always", "no-fullscreen", "off"]),
            "edgeHold" => num_in(&[0.0, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0]),
            "displayId" => v.as_str().is_some_and(|s| s == "auto" || win32::displays().iter().any(|d| d.key == s || d.id == s)),
            "popupDisplay" => one_of(&["chat", "mouse", "main"]),
            // a voice key from the list, not one of the other hotkeys
            "discordMuteKey" | "discordDeafenKey" => v.as_str().is_some_and(|s| {
                let other = if key == "discordMuteKey" { "discordDeafenKey" } else { "discordMuteKey" };
                s.is_empty()
                    || (VOICE_KEYS.iter().any(|(a, _)| *a == s) && s != self.settings.str("hotkey") && s != self.settings.str(other))
            }),
            "theme" => one_of(&["system", "dark", "light"]),
            "opacity" => v.as_f64().is_some_and(|n| (0.6..=1.0).contains(&n)),
            "hotkey" => v.as_str().is_some_and(|s| s.is_empty() || HOTKEYS.iter().any(|(a, _)| *a == s)),
            "quickReplies" => quick_replies_ok(v),
            "vips" => vips_ok(v),
            // the reply box's hotkey: from its list, not one of the other hotkeys
            "replyKey" => v.as_str().is_some_and(|s| {
                s.is_empty()
                    || (REPLY_KEYS.iter().any(|(a, _)| *a == s)
                        && ["hotkey", "discordMuteKey", "discordDeafenKey"].iter().all(|k| s != self.settings.str(k)))
            }),
            "pttOn" => v.is_boolean(),
            // a key from wheel.rs's list (keys a game moves with are refused)
            "pttKey" => v.as_str().is_some_and(|s| s.is_empty() || crate::wheel::key_ok(s)),
            "popupPosition" => one_of(&["top-right", "bottom-right", "top-left", "bottom-left"]),
            "popupDuration" => num_in(&[0.0, 5.0, 8.0, 12.0, 20.0, 30.0]),
            "popupMax" => num_in(&[1.0, 2.0, 3.0, 4.0, 5.0]),
            "ramSaver" => one_of(&["off", "saver", "max"]),
            "chimeSound" => one_of(&crate::toasts::SOUNDS),
            // per app: its words, up to 200 characters
            "keywords" => v
                .as_object()
                .is_some_and(|m| m.iter().all(|(app, w)| apps::get(app).is_some() && w.as_str().is_some_and(|w| w.chars().count() <= 200))),
            "profile" => one_of(&crate::profiles::PROFILES),
            "accent" => one_of(&ACCENTS),
            "vipSound" => v.as_str().is_some_and(|s| s == "same" || crate::toasts::SOUNDS.contains(&s)),
            // per app: its own chime
            "appSounds" => v.as_object().is_some_and(|m| {
                m.iter().all(|(app, s)| apps::get(app).is_some() && s.as_str().is_some_and(|s| crate::toasts::SOUNDS.contains(&s)))
            }),
            // half hours of the day
            "quietFrom" | "quietTo" => v.as_i64().is_some_and(|m| (0..24 * 60).contains(&m) && m % 30 == 0),
            "glow"
            | "edgeWheel"
            | "discordDms"
            | "pinned"
            | "muted"
            | "autostart"
            | "hideFromCapture"
            | "popups"
            | "popupText"
            | "popupAvatar"
            | "popupSound"
            | "popupQuietFullscreen"
            | "updateAutoCheck"
            | "updateAutoDownload"
            | "introOnStart"
            | "quietOn"
            | "reduceMotion"
            | "profileAuto"
            | "browserSuggest"
            | "browserRemember" => v.is_boolean(),
            _ => false,
        }
    }

    pub fn set_pref(&mut self, key: &str, value: Value) -> bool {
        if !self.pref_ok(key, &value) {
            log!("setting rejected {}", clean_text(key, 40));
            self.broadcast_state(); // the page shows what it really is again
            return false;
        }
        match key {
            "lang" => {
                self.set_setting("lang", value);
                self.lang = self.ui_lang();
                self.toasts_refresh();
                log!("language {} -> {}", self.settings.str("lang"), self.lang);
            }
            "side" => self.set_side(value.as_str().unwrap_or("right")),
            "edgeMode" => {
                self.set_setting("edgeMode", value);
                if self.settings.str("edgeMode") == "off" {
                    self.hide_tab(true);
                }
            }
            "edgeHold" => {
                self.set_setting("edgeHold", value);
                self.stop_hold(false);
            }
            "displayId" => {
                let id = value.as_str().unwrap_or("");
                match win32::displays().into_iter().find(|d| id != "auto" && (d.key == id || d.id == id)) {
                    Some(d) => {
                        log!("chat monitor: {} ({})", d.id, self.monitor_label(&d));
                        self.set_setting("displayId", json!(d.key));
                        self.set_setting("displayLabel", json!(self.monitor_label(&d)));
                    }
                    None => {
                        log!("chat monitor: automatic");
                        self.set_setting("displayId", Value::Null);
                    }
                }
                self.dock_display.clear();
                self.on_displays_changed();
            }
            "popupDisplay" => {
                self.set_setting(key, value);
                self.toasts.display.clear();
                self.toasts_refresh();
            }
            "glow" => {
                self.set_setting("glow", value);
                self.update_glow(false);
            }
            "theme" => {
                self.set_setting("theme", value);
                self.apply_theme();
            }
            "opacity" => {
                self.set_setting("opacity", value);
                if self.panel_state == PanelState::Open {
                    let a = self.panel_opacity();
                    self.set_panel_alpha(a);
                }
            }
            "muted" => {
                self.set_setting("muted", value);
                for id in apps::ids() {
                    self.apply_audio(id);
                }
            }
            "hotkey" | "discordMuteKey" | "discordDeafenKey" | "replyKey" => {
                self.set_setting(key, value);
                self.register_hotkey();
            }
            "pttOn" | "pttKey" => {
                self.set_setting(key, value);
                if self.edge.talking && !self.settings.bool("pttOn") {
                    self.ptt(false); // switched off while held: the mic goes off with it
                }
                self.apply_ptt();
                if self.settings.bool("pttOn") && self.chats.in_call("discord") {
                    self.discord_mic(false); // switched on during a call: quiet until the key is held
                }
            }
            "autostart" => self.set_open_at_login(value.as_bool().unwrap_or(false)),
            "hideFromCapture" => {
                self.set_setting("hideFromCapture", value);
                self.apply_capture_protection();
            }
            "popups" => {
                self.set_setting("popups", value);
                if !self.settings.bool("popups") {
                    self.toasts_dismiss_all();
                }
            }
            "popupQuietFullscreen" => {
                let was = self.settings.bool(key);
                self.set_setting(key, value);
                // switched on: how it works, in a window of its own (until "don't show this again")
                if !was && self.settings.bool(key) && self.settings.bool("gameModeIntro") {
                    self.show_game_mode_intro(self.settings_mode);
                }
            }
            "popupPosition" | "popupMax" => {
                self.set_setting(key, value);
                self.toasts_refresh();
            }
            "updateAutoCheck" => {
                self.set_setting(key, value);
                self.schedule_update_checks();
            }
            "reduceMotion" => {
                self.set_setting(key, value);
                self.apply_motion(None);
            }
            "profile" => {
                let id = value.as_str().unwrap_or("normal").to_string();
                self.set_came_from(None); // picked by the user: nothing to come back to
                self.set_profile(&id);
            }
            "profileAuto" => {
                self.set_setting(key, value);
                self.start_profile_watch();
            }
            "ramSaver" => {
                self.set_setting(key, value);
                log!("RAM saver {}", self.settings.str("ramSaver"));
                self.apply_ram_saver();
            }
            k if crate::browser::pref_field(k).is_some() => self.browser_set(crate::browser::pref_field(k).unwrap_or(""), value),
            _ => self.set_setting(key, value),
        }
        self.broadcast_state();
        true
    }

    /// The self-test's way to a settings action.
    pub fn settings_action_test(&mut self, name: &str, arg: Value) {
        self.settings_action(name, arg);
    }

    fn settings_action(&mut self, name: &str, arg: Value) {
        match name {
            "close" => self.close_settings(),
            "test-popup" => self.test_popup(),
            "game-intro" => self.show_game_mode_intro(true),
            // important people: one of who wrote lately added, one of the list taken off (by place)
            "vip-add" => {
                if let Some((app, name)) = arg.as_u64().and_then(|i| self.recent_not_vip().get(i as usize).cloned()) {
                    let mut list = self.settings.get("vips").as_array().cloned().unwrap_or_default();
                    list.push(crate::settings::vip_entry(&app, &name));
                    if self.set_pref("vips", Value::Array(list)) {
                        self.broadcast_state();
                    }
                }
            }
            "vip-remove" => {
                let mut list = self.settings.get("vips").as_array().cloned().unwrap_or_default();
                if let Some(i) = arg.as_u64().map(|i| i as usize).filter(|i| *i < list.len()) {
                    list.remove(i);
                    self.set_pref("vips", Value::Array(list));
                    self.broadcast_state();
                }
            }
            "dnd" => {
                if let Some(m) = arg.as_i64().filter(|m| [0, 30, 60, 120, 480, -1].contains(m)) {
                    self.set_dnd(m);
                }
            }
            "clear-app" => {
                if let Some(id) = arg.as_str().filter(|id| apps::get(id).is_some()) {
                    self.clear_app_data(id);
                }
            }
            // 1.9: a chat site of the user's own ({url, name}), or a second account of a built-in
            "app-add" => {
                let url = arg.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let name = arg.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let url = if url.contains("://") { url } else { format!("https://{url}") };
                let name = if name.is_empty() {
                    tauri::Url::parse(&url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()
                } else {
                    name
                };
                self.add_app(None, &name, &url);
            }
            "app-copy" => {
                if let Some(base) = arg.as_str().filter(|b| apps::builtin_ids().any(|x| x == *b)) {
                    self.add_app(Some(base), "", "");
                }
            }
            "app-remove" => {
                if let Some(id) = arg.as_str() {
                    self.remove_app(id);
                }
            }
            "browser-clear" => self.browser_clear_data(),
            "clear-all" => {
                for id in apps::ids() {
                    self.clear_app_data(id);
                }
                self.forget_electron_logins();
                self.browser_clear_data(); // the Browser's sign-ins too ("every app")
            }
            "reset-widths" => {
                self.set_setting("widths", json!({}));
                self.fit_panel_to_app();
            }
            "backup-export" => self.backup_export(),
            "backup-restore" => {
                if let Some(name) = arg.as_str().filter(|n| crate::backup::name_ok(n)) {
                    self.backup_restore(name);
                }
            }
            "backup-reset" => self.backup_reset(),
            "discord-server" => {
                // {name, on}: that server's pop-ups on this PC
                let name = arg.get("name").and_then(Value::as_str).unwrap_or("");
                if let Some(on) = arg.get("on").and_then(Value::as_bool).filter(|_| self.settings.get("discordServers").get(name).is_some())
                {
                    self.settings.set_in("discordServers", name, json!(on));
                    self.save_soon();
                    self.broadcast_state();
                }
            }
            "identify" => self.identify_all(),
            "identify-hover" => {
                let key = arg.as_str().unwrap_or("").chars().take(300).collect::<String>();
                self.identify_hover(&key);
            }
            "check-update" => self.check_update(),
            "download-update" => self.download_update(),
            "install-update" => self.install_update(),
            "open-releases" => win32::open_url(&format!("{REPO_URL}/releases")),
            "whats-new" => self.open_whats_new(),
            "discord-awake" => {
                self.set_app_pref("discord", "sleep", false);
                self.broadcast_state();
            }
            "open-repo" => win32::open_url(REPO_URL),
            "report-bug" => {
                let (build, display) = win32::windows_version();
                let body = crate::bugreport::body(
                    &self.build_name(&rt::version()),
                    &rt::version(),
                    &crate::bugreport::windows_name(build, &display),
                    &self.lang,
                    &self.enabled_apps(),
                    win32::displays().len(),
                    &crate::health::report(&self.health_lines()),
                    &win32::webview2_version(),
                );
                log!("bug report page opened");
                win32::open_url(&crate::bugreport::issue_url(REPO_URL, "[Bug] ", &body));
            }
            "open-license" => win32::open_url(&format!("{REPO_URL}/blob/main/LICENSE")),
            "open-logs" => {
                if let Some(p) = log::path() {
                    win32::show_in_folder(p);
                }
            }
            "help" => self.show_help(),
            "quit" => self.quit(),
            _ => log!("unknown settings action {}", clean_text(name, 40)),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Apps on/off, per-app switches, sleep (the RAM saver)
    // -----------------------------------------------------------------------------------------
    pub fn set_app_enabled(&mut self, id: &str, on: bool) {
        if apps::get(id).is_none() || self.is_enabled(id) == on {
            return;
        }
        if !on && self.enabled_apps().len() <= 1 {
            return; // keep at least one app
        }
        if !on && self.mini.app.as_deref() == Some(id) {
            self.mini_close(); // its chat comes back first, then goes
        }
        self.settings.set_in("apps", id, json!(on));
        self.save_soon();
        self.asleep.insert(id.to_string(), false);
        if on {
            self.create_view(id);
            if apps::kind(id) == "web" {
                self.set_browser_enabled(true); // 1.9: a site lives in the Browser's tab
            }
        } else {
            self.destroy_view(id);
            self.toasts_dismiss_app(id);
            if self.active() == id {
                let first = self.enabled_apps()[0];
                if self.settings_mode {
                    // Settings stays as it is (its width, the next app's pop-ups): the next app
                    // wakes up, and the panel fits it when Settings closes
                    self.set_setting("active", json!(first));
                    self.wake_app(first);
                } else {
                    self.set_active(first, false); // (wakes it if it sleeps, and fits the panel to it)
                }
            }
        }
        log!("app {id} {} {:?}", if on { "on" } else { "off" }, self.enabled_apps());
        if apps::kind(id) == "discord" {
            self.register_hotkey(); // its voice keys come and go with it
            self.apply_ptt(); // and so does push-to-talk
        }
        if self.edge.tab_shown {
            let cy = self.edge.tab_center_y;
            self.place_tab(cy); // the tab grows / shrinks with the number of apps
        }
        self.layout_views();
        self.broadcast_state();
        self.update_glow(false);
    }

    pub fn set_app_pref(&mut self, id: &str, key: &str, value: bool) -> bool {
        if apps::get(id).is_none() || !crate::settings::APP_PREF_KEYS.contains(&key) {
            return false;
        }
        self.settings.set_app_pref(id, key, value);
        self.save_soon();
        if key == "popups" && !value {
            self.toasts_dismiss_app(id);
        }
        if key == "sound" {
            self.apply_audio(id);
        }
        self.last_used.insert(id.to_string(), rt::epoch_ms()); // a changed setting starts the idle clock over
        if *self.asleep.get(id).unwrap_or(&false) && !self.sleep_eligible(id) {
            self.wake_app(id); // it has notifications to deliver again
        }
        log!("app setting {id} {key} {value}");
        self.broadcast_state();
        self.update_glow(false);
        true
    }

    /// An app sleeps (its page is unloaded, which frees its RAM) when the user asked for it, when
    /// it couldn't alert them anyway, or when the RAM saver says so (sleep_rule).
    pub fn sleep_eligible(&self, id: &str) -> bool {
        sleep_rule(
            self.settings.str("ramSaver"),
            self.settings.app_pref(id, "sleep"),
            self.settings.app_pref(id, "popups"),
            self.settings.app_pref(id, "badge"),
        )
    }

    /// Where settings backups go: Documents\ChatDock.
    /// (a test profile keeps its own, in its folder)
    fn backup_dir(&self) -> Option<PathBuf> {
        if self.args.profile {
            return Some(self.args.data_dir.join("backups"));
        }
        win32::documents_dir().map(|d| d.join("ChatDock"))
    }

    /// The backups there, newest first (Settings → General → Restore).
    pub fn backups(&self) -> Vec<String> {
        let Some(dir) = self.backup_dir() else { return Vec::new() };
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|r| r.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| crate::backup::name_ok(n)).collect())
            .unwrap_or_default();
        names.sort_unstable_by(|a, b| b.cmp(a));
        names.truncate(20);
        names
    }

    /// Settings → General → Back up: the settings into Documents\ChatDock, shown in Explorer.
    fn backup_export(&mut self) {
        let Some(dir) = self.backup_dir() else { return };
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let path = dir.join(crate::backup::file_name(t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute));
        // (not this PC's own: its monitor, and "start with Windows")
        let prefs: Vec<&str> = PREF_KEYS.iter().copied().filter(|k| *k != "displayId" && *k != "autostart").collect();
        let all: Map<String, Value> =
            prefs.iter().chain(crate::backup::EXTRA_KEYS.iter()).map(|k| (k.to_string(), self.settings.get(k).clone())).collect();
        let text = serde_json::to_string_pretty(&crate::backup::export(&all, &prefs, &rt::version())).unwrap_or_default();
        let ok = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, text)).is_ok();
        log!("settings backup written: {ok}");
        if ok && !self.args.selftest {
            win32::show_in_folder(&path);
        }
        self.broadcast_state();
    }

    /// Settings → General → Restore: each setting from the file goes through the same checks as a
    /// change in Settings (a value it won't take is left as it is).
    fn backup_restore(&mut self, name: &str) {
        let Some(dir) = self.backup_dir() else { return };
        let read = std::fs::read_to_string(dir.join(name)).map_err(|_| "can't be read").and_then(|t| crate::backup::read(&t));
        let saved = match read {
            Ok(s) => s,
            Err(why) => {
                log!("settings backup not restored: {why}");
                self.notice(&self.t("backup.failed"), why);
                return;
            }
        };
        // 1.9: the apps the user added come back first (their own settings below need them);
        // the ones added since stay
        let mut list = apps::parse_extras(self.settings.get("extraApps"));
        for e in apps::parse_extras(saved.get("extraApps").unwrap_or(&Value::Null)) {
            if !list.iter().any(|x| x.id == e.id) {
                list.push(e);
            }
        }
        let list = apps::parse_extras(&apps::extras_json(&list));
        apps::set_extras(&list);
        self.settings.set("extraApps", apps::extras_json(&list));
        let next = saved.get("extraNext").and_then(Value::as_i64).unwrap_or(1).clamp(1, 9999);
        self.settings.set("extraNext", json!(self.settings.i64("extraNext").max(next)));
        let mut taken = 0;
        for key in PREF_KEYS {
            if let Some(v) = saved.get(key) {
                // (the profile is put back as it was, below: switching it here would change the
                // settings restored around it)
                if key != "autostart" && key != "profile" && self.set_pref(key, v.clone()) {
                    taken += 1;
                }
            }
        }
        if let Some(apps_on) = saved.get("apps").and_then(Value::as_object) {
            // switched on first, so "keep at least one app" never refuses
            let mut list: Vec<(&String, bool)> = apps_on.iter().filter_map(|(id, on)| Some((id, on.as_bool()?))).collect();
            list.sort_by_key(|(_, on)| !on);
            for (id, on) in list {
                if id == crate::browser::ID {
                    if self.browser_on() != on {
                        self.set_browser_enabled(on);
                    }
                } else if apps::get(id).is_some() && self.is_enabled(id) != on {
                    self.set_app_enabled(id, on);
                }
            }
        }
        if let Some(prefs) = saved.get("appPrefs").and_then(Value::as_object) {
            for (id, p) in prefs.iter().filter(|(id, _)| apps::get(id).is_some()) {
                for k in crate::settings::APP_PREF_KEYS {
                    if let Some(b) = p.get(k).and_then(Value::as_bool) {
                        self.set_app_pref(id, k, b);
                    }
                }
            }
        }
        if let Some(v) = saved.get("vips") {
            self.set_pref("vips", v.clone());
        }
        for key in ["widths", "zoom", "volumes", "discordServers"] {
            if let Some(v) = saved.get(key).filter(|v| crate::backup::shape_ok(key, v)) {
                self.set_setting(key, v.clone());
            }
        }
        if let Some(p) = saved.get("profile").and_then(Value::as_str).filter(|p| crate::profiles::PROFILES.contains(p)) {
            self.settings.set("profile", json!(p));
            // the restored profile's do-not-disturb: Sleeping's has no end, the others have none
            // that never ends (one left from Sleeping here would keep every pop-up away)
            if p == "sleeping" {
                self.set_dnd(-1);
            } else if self.settings.i64("dndUntil") == -1 {
                self.set_dnd(0);
            }
        }
        if let Some(kept) = saved.get("profiles").filter(|v| crate::backup::shape_ok("profiles", v)) {
            self.settings.set("profiles", kept.clone());
        }
        self.set_came_from(None);
        self.save_soon();
        log!("settings backup restored ({taken} settings)");
        self.broadcast_state();
    }

    /// Settings → General → Reset: every setting Settings changes back to a new install's (the
    /// apps, their logins and the important people stay).
    fn backup_reset(&mut self) {
        for key in crate::backup::reset_keys(&PREF_KEYS).into_iter().filter(|k| *k != "profile") {
            if let Some(v) = crate::settings::default_of(key) {
                self.set_pref(key, v);
            }
        }
        // back to Normal, and no profile remembers anything
        self.settings.set("profile", json!("normal"));
        self.settings.set("profiles", json!({}));
        self.set_came_from(None);
        // Normal has no do-not-disturb (one left by Sleeping would keep every pop-up away)
        self.set_dnd(0);
        self.save_soon();
        log!("settings reset to the defaults");
        self.broadcast_state();
    }

    /// "Why no pop-ups?" (1.9): each thing that decides whether a message pops up right now.
    pub fn health_lines(&self) -> Vec<crate::health::Line> {
        let until = self.settings.i64("dndUntil");
        let apps = self
            .enabled_apps()
            .into_iter()
            .filter_map(apps::get)
            .map(|a| crate::health::AppFacts {
                id: a.id,
                name: a.name,
                popups: self.settings.app_pref(a.id, "popups"),
                asleep: *self.asleep.get(a.id).unwrap_or(&false),
                logged_out: self.logged_out.contains(a.id),
                words: self
                    .settings
                    .get("keywords")
                    .get(a.id)
                    .and_then(Value::as_str)
                    .is_some_and(|w| w.split(',').any(|w| !w.trim().is_empty())),
            })
            .collect();
        crate::health::lines(&crate::health::Facts {
            popups: self.settings.bool("popups"),
            dnd: until == -1 || (until > 0 && until > rt::epoch_ms()),
            quiet_now: self.quiet_hours_now(),
            game_holds: self.game_holds(),
            hotkey_taken: !self.settings.str("hotkey").is_empty() && !self.hotkey_ok,
            apps,
        })
    }

    fn health_state(&self) -> Value {
        let lines: Vec<Value> = self
            .health_lines()
            .iter()
            .map(|l| {
                let text = match l.app {
                    Some((_, name)) => self.tv(l.key, &[("name", name.to_string())]),
                    None => self.t(l.key),
                };
                json!({ "ok": l.ok, "text": text })
            })
            .collect();
        Value::Array(lines)
    }

    /// 1.9: whether the app's page is now its login page. The tab gets a mark. An app the user was
    /// logged in to (settings `loggedIn`, set after its page stayed signed in a while) and that has
    /// pop-ups on also gets one notice: pop-ups wait for a login. An app never logged in gets the
    /// mark only.
    pub fn check_login(&mut self, id: &str) {
        let src = self.chats.source(id);
        let out = apps::logged_out(id, &src);
        if !out && !self.was_logged_in(id) && apps::on_own_site(id, &src) {
            let a = id.to_string();
            timer(LOGGED_IN_AFTER_MS, move |c| c.confirm_logged_in(&a));
        }
        if out == self.logged_out.contains(id) {
            return;
        }
        log!("{id}: {}", if out { "on its login page" } else { "logged in" });
        if out {
            self.logged_out.insert(id.to_string());
            if self.was_logged_in(id) && !self.told_logged_out.contains(id) {
                self.login_notice_due.insert(id.to_string());
            }
            self.tell_logged_out();
        } else {
            self.logged_out.remove(id);
            self.told_logged_out.remove(id); // logged out again later: told again
            self.login_notice_due.remove(id);
        }
        self.broadcast_state();
    }

    fn was_logged_in(&self, id: &str) -> bool {
        self.settings.get("loggedIn").get(id).and_then(Value::as_bool).unwrap_or(false)
    }

    /// Still on the app's own site and not its login page a while after loading: logged in.
    fn confirm_logged_in(&mut self, id: &str) {
        let src = self.chats.source(id);
        if !self.was_logged_in(id) && apps::on_own_site(id, &src) && !apps::logged_out(id, &src) {
            log!("{id}: seen logged in");
            self.settings.set_in("loggedIn", id, json!(true));
            self.save_soon();
        }
    }

    /// The logged-out notice, once not over a game or during "do not disturb" (the tab's mark says
    /// it meanwhile). Several apps at once: one notice names them all.
    pub fn tell_logged_out(&mut self) {
        if self.login_notice_due.is_empty() || self.dnd_active() || self.game_holds() {
            return;
        }
        let mut due: Vec<String> = self.login_notice_due.drain().collect();
        due.retain(|id| self.logged_out.contains(id) && self.settings.bool("popups") && self.settings.app_pref(id, "popups"));
        due.sort_by_key(|id| apps::ids().position(|x| x == id));
        if due.is_empty() {
            return;
        }
        let names: Vec<&str> = due.iter().map(|id| apps::get(id).map_or(id.as_str(), |a| a.name)).collect();
        let (title, body) = (self.tv("login.out", &[("name", names.join(", "))]), self.t("login.outBody"));
        self.told_logged_out.extend(due);
        self.notice(&title, &body);
    }

    /// Adds a site (`base` None) or a second account of `base`, switched on. Refused (with a
    /// notice) if the entry isn't sound or there are MAX_EXTRA already.
    fn add_app(&mut self, base: Option<&str>, name: &str, url: &str) {
        let mut list = apps::parse_extras(self.settings.get("extraApps"));
        let (id, next) = apps::take_id(base, self.settings.i64("extraNext"));
        // a second account is named by how many of that app there are ("Discord 2", "Discord 3"),
        // not by its id (the ids count every added app)
        let name = match base.and_then(apps::get) {
            Some(b) if name.is_empty() => format!("{} {}", b.name, 2 + list.iter().filter(|e| apps::kind(&e.id) == b.id).count()),
            _ => name.chars().take(40).collect(),
        };
        let entry = apps::Extra { id: id.clone(), name, url: url.to_string() };
        let before = list.len();
        list.push(entry);
        let list = apps::parse_extras(&apps::extras_json(&list));
        if list.len() == before {
            log!("app not added ({})", if before >= apps::MAX_EXTRA { "too many" } else { "not a usable https address" });
            self.notice(&self.t("addApp.failed"), &self.t(if before >= apps::MAX_EXTRA { "addApp.tooMany" } else { "addApp.badUrl" }));
            return;
        }
        apps::set_extras(&list);
        self.settings.set("extraApps", apps::extras_json(&list));
        self.settings.set("extraNext", json!(next));
        self.settings.set_in("appPrefs", &id, json!(self.settings.app_prefs(&id)));
        self.save_soon();
        log!("app added {id} ({})", apps::kind(&id));
        self.set_app_enabled(&id, true);
        self.broadcast_state();
    }

    /// Removes an added app: its tab, its login and every setting of its own.
    fn remove_app(&mut self, id: &str) {
        let mut list = apps::parse_extras(self.settings.get("extraApps"));
        if !list.iter().any(|e| e.id == id) {
            return; // only added apps (built-ins are switched off instead)
        }
        if self.is_enabled(id) {
            if self.enabled_apps().len() <= 1 {
                return; // keep at least one app
            }
            self.set_app_enabled(id, false);
        }
        self.clear_app_data(id); // (its login: opened for a moment and wiped)
        list.retain(|e| e.id != id);
        apps::set_extras(&list);
        self.settings.set("extraApps", apps::extras_json(&list));
        self.settings.forget(id);
        self.save_soon();
        log!("app removed {id}");
        self.broadcast_state();
    }

    /// Focus profiles (1.9, profiles.rs): the pop-up settings now go into the profile left, and
    /// the picked profile's come back (its own defaults the first time).
    pub fn set_profile(&mut self, id: &str) {
        let from = self.settings.str("profile").to_string();
        if from == id || !crate::profiles::PROFILES.contains(&id) {
            return;
        }
        let app_popups: Map<String, Value> = apps::ids().map(|a| (a.to_string(), json!(self.settings.app_pref(a, "popups")))).collect();
        let now = crate::profiles::snapshot(|k| self.settings.get(k).clone(), app_popups);
        let mut kept = self.settings.obj("profiles");
        let next = kept.get(id).cloned().unwrap_or_else(|| crate::profiles::first_time(id, &now));
        kept.insert(from.clone(), now);
        self.settings.set("profiles", Value::Object(kept));
        self.settings.set("profile", json!(id));
        log!("profile {from} -> {id}");
        // game mode without its explainer window (a switch made by a full-screen game must not
        // put a window over it)
        if let Some(v) = next.get("popupQuietFullscreen").filter(|v| v.is_boolean()) {
            self.set_setting("popupQuietFullscreen", v.clone());
        }
        for key in ["ramSaver", "popups"] {
            if let Some(v) = next.get(key).filter(|v| **v != *self.settings.get(key)) {
                self.set_pref(key, v.clone());
            }
        }
        let dnd = next.get("dndUntil").and_then(Value::as_i64).unwrap_or(0);
        // only "until I turn it off" goes with a profile: a timed one ("1 hour") runs on
        if (dnd == -1) != (self.settings.i64("dndUntil") == -1) {
            self.set_dnd(if dnd == -1 { -1 } else { 0 });
        }
        if let Some(m) = next.get("appPopups").and_then(Value::as_object) {
            for (app, on) in m {
                if let Some(on) = on.as_bool().filter(|_| apps::get(app).is_some()) {
                    if self.settings.app_pref(app, "popups") != on {
                        self.set_app_pref(app, "popups", on);
                    }
                }
            }
        }
        self.save_soon();
        self.broadcast_state();
    }

    /// "Gaming during full-screen games" switched on (or on at start): one watch, every few seconds.
    pub fn start_profile_watch(&mut self) {
        if self.settings.bool("profileAuto") && !self.profile_watching {
            self.profile_watching = true;
            self.profile_watch();
        }
    }

    /// The profile auto-Gaming comes back to when the game ends. Kept in the settings, so a restart
    /// in the middle of a game doesn't leave Gaming on for good.
    pub fn came_from(&self) -> Option<String> {
        self.settings.get("profileBack").as_str().filter(|p| crate::profiles::PROFILES.contains(p)).map(str::to_string)
    }

    pub fn set_came_from(&mut self, back: Option<String>) {
        if self.came_from() != back {
            self.settings.set("profileBack", json!(back));
            self.save_soon();
        }
    }

    pub fn profile_watch(&mut self) {
        if !self.settings.bool("profileAuto") {
            self.profile_watching = false;
            // switched off during a game: back to where it came from
            if let Some(back) = self.came_from() {
                self.set_came_from(None);
                if self.settings.str("profile") == "gaming" {
                    self.set_profile(&back);
                }
                log!("profile: auto switching off");
            }
            return;
        }
        let in_front = self.toasts.test_game.unwrap_or_else(win32::game_in_front);
        let back = self.came_from();
        // in auto-Gaming, ChatDock's own window in front and a short alt-tab don't end the game
        let game = if back.is_some() {
            let ours = self.toasts.test_game.is_none() && self.is_ours(win32::foreground_window());
            let (seen, gone) = crate::profiles::game_seen(in_front, ours, self.profile_gone);
            self.profile_gone = gone;
            seen
        } else {
            self.profile_gone = 0;
            in_front
        };
        let current = self.settings.str("profile").to_string();
        if let Some((to, back)) = crate::profiles::auto_switch(game, &current, back.as_deref()) {
            if to != current {
                log!("profile: a full-screen game {}", if game { "came" } else { "went" });
                self.set_profile(&to);
            }
            self.set_came_from(back);
        }
        timer(PROFILE_WATCH_MS, |c| c.profile_watch());
    }

    /// "Reduce motion" is on in Settings, or Windows' animation effects are off.
    pub fn reduce_motion(&self) -> bool {
        self.settings.bool("reduceMotion") || win32::animations_off()
    }

    /// "Reduce motion" (1.9): ChatDock's own pages are told the user prefers less motion, as when
    /// Windows' animation effects are off (their CSS follows prefers-reduced-motion). `label`: one
    /// page that just loaded, or every page.
    pub fn apply_motion(&self, label: Option<&str>) {
        use tauri::Manager;
        use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2};
        let params = if self.settings.bool("reduceMotion") {
            r#"{"features":[{"name":"prefers-reduced-motion","value":"reduce"}]}"#
        } else {
            r#"{"features":[]}"#
        };
        for (name, w) in rt::app().webview_windows() {
            if label.is_some_and(|l| l != name) {
                continue;
            }
            let _ = w.with_webview(move |pw| unsafe {
                if let Ok(wv) = pw.controller().CoreWebView2() {
                    let wv: ICoreWebView2 = wv;
                    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
                    let _ = wv.CallDevToolsProtocolMethod(
                        &windows::core::HSTRING::from("Emulation.setEmulatedMedia"),
                        &windows::core::HSTRING::from(params),
                        &done,
                    );
                }
            });
        }
    }

    /// "Free memory now" (tray): every app sleeps except the one on screen (the mini chat's too),
    /// music and calls. They
    /// load again when opened; until then no pop-ups or unread numbers from them.
    pub fn free_memory(&mut self) {
        let showing = self.panel_state.showing();
        let active = self.active().to_string();
        let mut slept = Vec::new();
        for id in self.enabled_apps() {
            if (showing && active == id) || self.in_mini(id) || self.chats.playing_audio(id) || self.chats.in_call(id) {
                continue;
            }
            if self.chats.has(id) && !*self.asleep.get(id).unwrap_or(&false) {
                self.sleep_app(id);
                slept.push(id);
            }
        }
        log!("free memory now: asleep {slept:?}");
        timer(3000, |c| c.read_ram());
    }

    /// ChatDock's whole RAM for the tray tooltip.
    pub fn read_ram(&mut self) {
        self.ram_mb = self.chats.memory().total;
        self.update_tray();
    }

    /// The RAM saver level changed: apps it no longer puts to sleep wake up (they have
    /// notifications to deliver again), the others go to sleep at the next check.
    fn apply_ram_saver(&mut self) {
        for id in self.enabled_apps() {
            if *self.asleep.get(id).unwrap_or(&false) && !self.sleep_eligible(id) {
                self.wake_app(id);
            }
        }
        self.sleep_check();
    }

    pub fn sleep_app(&mut self, id: &str) {
        if *self.asleep.get(id).unwrap_or(&false) || !self.chats.has(id) {
            return;
        }
        self.destroy_view(id);
        self.asleep.insert(id.to_string(), true);
        self.toasts_dismiss_app(id);
        log!("app sleeping {id}");
        self.broadcast_state();
        self.update_glow(false);
    }

    pub fn wake_app(&mut self, id: &str) {
        if !*self.asleep.get(id).unwrap_or(&false) || !self.is_enabled(id) {
            return;
        }
        self.asleep.insert(id.to_string(), false);
        self.last_used.insert(id.to_string(), rt::epoch_ms());
        self.create_view(id);
        log!("app awake {id}");
        self.broadcast_state();
    }

    pub fn sleep_check(&mut self) {
        let now = rt::epoch_ms();
        let showing = self.panel_state.showing();
        let active = self.active();
        for id in self.enabled_apps() {
            if *self.asleep.get(id).unwrap_or(&false) || !self.chats.has(id) || !self.sleep_eligible(id) {
                continue;
            }
            if (showing && active == id) || self.chats.playing_audio(id) || self.chats.in_call(id) {
                self.last_used.insert(id.to_string(), now); // on screen, playing sound, or in a call
                continue;
            }
            // something unread, or a pop-up of it up or waiting for a game to end: asleep, those
            // would go without a word
            let unread = self.counts.get(id).copied().unwrap_or(0) > 0;
            // (nor the chat in the mini window: it's on screen)
            if unread || self.has_popups(id) || self.in_mini(id) {
                continue;
            }
            if now - self.last_used.get(id).copied().unwrap_or(now) >= sleep_after_ms(self.settings.str("ramSaver")) {
                self.sleep_app(id);
            }
        }
    }

    /// A call (a voice channel, a screen share) started or ended in an app's page. During one the
    /// app stays awake and keeps its memory, even when nobody talks. The edge tab shows a phone
    /// while it's in a call and a screen while it shares the screen.
    pub fn on_call(&mut self, id: &str, live: bool, call: bool, share: bool) {
        if self.chats.page_call_live(id) != live {
            self.chats.set_in_call(id, live);
            self.last_used.insert(id.to_string(), rt::epoch_ms());
            log!("call {id} {}", if live { "started" } else { "ended" });
            if apps::kind(id) == "discord" && self.settings.bool("pttOn") && !self.settings.str("pttKey").is_empty() {
                if live {
                    self.discord_mic(false); // push-to-talk: quiet until the key is held
                } else if self.edge.talking {
                    self.ptt(false); // the call ended while talking: the mic ends muted
                }
            }
            if apps::kind(id) == "discord" {
                self.apply_ptt(); // the key is read only during a call
            }
            self.apply_audio(id); // "all chat sounds off" leaves a call audible
        }
        if self.chats.call_state(id) != (call, share) {
            self.chats.set_call_state(id, call, share);
            log!("call {id}: in a call {call}, sharing the screen {share}");
            self.broadcast_state();
            self.refit_tab(); // taller or shorter
        }
    }

    fn calls_browser_pid(&self) -> u32 {
        self.test_browser_pid.unwrap_or_else(chats::browser_pid)
    }

    /// A chat opened a call window: Messenger and Instagram calls run in a window of their own.
    /// ChatDock makes it (popups.rs, popup_shown); when it can't, WebView2 makes it by itself, and
    /// then it is found as a new window of the chats' browser. While it's open the app is in a call.
    pub fn call_window_opening(&mut self, app: &str) {
        let before = win32::top_windows_of(self.calls_browser_pid());
        self.call_window_search = Some((app.to_string(), before, rt::epoch_ms() + 8000));
        timer(150, |c| c.find_call_window());
    }

    fn find_call_window(&mut self) {
        let Some((app, before, until)) = self.call_window_search.clone() else { return };
        let found = win32::top_windows_of(self.calls_browser_pid()).into_iter().find(|&h| {
            let r = win32::window_rect(h);
            !before.contains(&h) && !self.call_windows.iter().any(|(w, _)| *w == h) && win32::is_visible(h) && r.w >= 200 && r.h >= 150
        });
        match found {
            Some(h) => {
                self.call_window_search = None;
                self.add_call_window(h, &app);
            }
            None if rt::epoch_ms() > until => {
                self.call_window_search = None;
                log!("call window {app}: none showed up");
            }
            None => {
                timer(150, |c| c.find_call_window());
            }
        }
    }

    fn add_call_window(&mut self, h: isize, app: &str) {
        let watching = !self.call_windows.is_empty();
        self.call_windows.push((h, app.to_string()));
        log!("call window {app} open");
        self.call_windows_changed(app);
        if !watching {
            timer(CALL_WATCH_MS, |c| c.watch_call_windows());
        }
    }

    /// A window a chat opened is on screen (popups.rs): a call's is the app's call until it closes.
    pub fn popup_shown(&mut self, hwnd: isize, app: &str, call: bool) {
        if call && win32::is_window(hwnd) {
            self.add_call_window(hwnd, app);
        }
    }

    /// One of them is gone (a call it held ends at the next look, watch_call_windows).
    pub fn popup_closed(&mut self, hwnd: isize) {
        self.own_hwnds.retain(|h| *h != hwnd);
    }

    /// Every second while a call window is open: closed, that call ended. And a small window of the
    /// chats' browser whose title starts with the site ("www.messenger.com is sharing your
    /// screen.") says the screen is shared from it.
    fn watch_call_windows(&mut self) {
        let closed: Vec<(isize, String)> =
            self.call_windows.iter().filter(|(h, _)| !win32::is_window(*h) || !win32::is_visible(*h)).cloned().collect();
        self.call_windows.retain(|w| !closed.contains(w));
        let mut changed: Vec<String> = closed.into_iter().map(|(_, app)| app).collect();
        for app in &changed {
            log!("call window {app} closed");
        }
        let shares = self.share_bars();
        if shares != self.bar_shares {
            log!("screen shared from a call window: {:?}", shares.iter().collect::<Vec<_>>());
            changed.extend(self.bar_shares.symmetric_difference(&shares).cloned());
            self.bar_shares = shares;
        }
        changed.sort();
        changed.dedup();
        for app in changed {
            self.call_windows_changed(&app);
        }
        if !self.call_windows.is_empty() {
            timer(CALL_WATCH_MS, |c| c.watch_call_windows());
        }
    }

    /// The apps with a call window whose site shares the screen right now.
    fn share_bars(&self) -> HashSet<String> {
        let mut sharing = HashSet::new();
        if self.call_windows.is_empty() {
            return sharing;
        }
        for h in win32::top_windows_of(self.calls_browser_pid()) {
            if !win32::is_visible(h) || win32::window_rect(h).h >= 150 || self.call_windows.iter().any(|(w, _)| *w == h) {
                continue;
            }
            let title = win32::window_title(h);
            let host = title.split_whitespace().next().unwrap_or("");
            if !host.contains('.') {
                continue;
            }
            for (_, app) in &self.call_windows {
                if apps::owns(app, &format!("https://{host}/")) {
                    sharing.insert(app.clone());
                }
            }
        }
        sharing
    }

    fn call_windows_changed(&mut self, app: &str) {
        let open = self.call_windows.iter().any(|(_, a)| a == app);
        self.chats.set_popup_call(app, open); // stays awake and keeps its memory, like any call
        self.last_used.insert(app.to_string(), rt::epoch_ms());
        self.broadcast_state();
        self.refit_tab(); // taller or shorter
    }

    /// The icons on the edge tab under the apps: (app, "call" | "share"), in the apps' order.
    pub fn call_chips(&self) -> Vec<(&'static str, &'static str)> {
        let mut chips = Vec::new();
        for id in self.enabled_apps() {
            let (page_call, page_share) = self.chats.call_state(id);
            let call = page_call || self.call_windows.iter().any(|(_, a)| a == id);
            let share = page_share || self.bar_shares.contains(id);
            if call {
                chips.push((id, "call"));
            }
            if share {
                chips.push((id, "share"));
            }
        }
        chips
    }

    /// This app's volume in ChatDock, 0-100 (on top of the site's own).
    pub fn app_volume(&self, id: &str) -> u8 {
        self.settings.get("volumes").get(id).and_then(Value::as_u64).map(|v| v.min(100) as u8).unwrap_or(100)
    }

    /// The speaker in the chat's header: how loud this app plays, without touching the others.
    pub fn set_app_volume(&mut self, id: &str, level: f64) {
        if apps::get(id).is_none() || !level.is_finite() {
            return;
        }
        let level = level.round().clamp(0.0, 100.0) as u8;
        if level == self.app_volume(id) {
            return;
        }
        let mut all = self.settings.get("volumes").as_object().cloned().unwrap_or_default();
        all.insert(id.to_string(), json!(level));
        self.set_setting("volumes", Value::Object(all));
        self.send_volume(id);
        self.broadcast_state();
    }

    /// Tell the app's page its volume (its script scales everything it plays).
    pub fn send_volume(&self, id: &str) {
        self.chats.post_json(id, &json!({ "type": crate::chats::volume_key(), "level": self.app_volume(id) as f64 / 100.0 }));
    }

    pub fn apply_audio(&mut self, id: &str) {
        // "all chat sounds off" is about the chats' alert sounds: music plays on, and a call the user
        // joined stays audible (a Discord voice channel)
        let all_off = self.settings.bool("muted") && apps::kind(id) != "spotify" && !self.chats.page_call_live(id);
        let muted = all_off || !self.settings.app_pref(id, "sound");
        self.chats.set_muted(id, muted);
    }

    // -----------------------------------------------------------------------------------------
    // Unread counts (read from the page title, e.g. "(3) Instagram")
    // -----------------------------------------------------------------------------------------
    pub fn on_title(&mut self, id: &str, title: &str) {
        if apps::kind(id) == "spotify" {
            // the song playing: no unread numbers there, but the edge's music buttons show it
            let song = clean_text(title, 80);
            if self.now_playing.get(id) != Some(&song) {
                self.now_playing.insert(id.to_string(), song);
                self.broadcast_state();
                self.refit_tab(); // its buttons may come or go
            }
            return;
        }
        let n = parse_count(title);
        if n.is_none() {
            let text = title.trim();
            if !text.is_empty() && !apps::plain_title(id, text) && message_words(text) {
                self.last_flash.insert(id.to_string(), (text.to_string(), rt::epoch_ms()));
            }
        }
        let n = n.unwrap_or(0);
        if n > 0 {
            if let Some(t) = self.zero_timers.remove(id) {
                rt::cancel(t);
            }
            self.set_site_count(id, n);
        } else if *self.site_counts.get(id).unwrap_or(&0) > 0 && !self.zero_timers.contains_key(id) {
            // Titles flash ("Name sent you a message" <-> "(1) Facebook"), so only trust a zero that sticks.
            let app = id.to_string();
            let t = timer(3000, move |c| {
                // (gone from the map: a number came meanwhile and cancelled it, but it had already fired)
                if c.zero_timers.remove(&app).is_some() {
                    c.set_site_count(&app, 0);
                }
            });
            self.zero_timers.insert(id.to_string(), t);
        }
    }

    /// The user can see this app's chat right now: the panel is out on it (not on Settings or the
    /// welcome screen), or it's in the mini chat window (1.9; the panel then shows a note instead).
    pub fn chat_in_view(&self, id: &str) -> bool {
        if self.in_mini(id) {
            return true;
        }
        self.panel_state.showing() && !self.settings_mode && !self.help_mode && self.active() == id
    }

    fn seen_count(&self, id: &str) -> u32 {
        self.settings.get("seenCounts").get(id).and_then(Value::as_u64).unwrap_or(0) as u32
    }

    fn set_site_count(&mut self, id: &str, n: u32) {
        let was = self.site_counts.insert(id.to_string(), n).unwrap_or(0);
        // (on screen a drop is the user reading: what comes after it is news, never a blink)
        if self.chat_in_view(id) || !inbox::counts_notifications(id) {
            self.count_drops.remove(id);
        } else if n == 0 && was > 0 && self.counted_pages.contains(id) {
            // kept a while: it may come straight back (count_blink)
            let drop =
                CountDrop { site: was, seen: self.seen_count(id), unread: self.counts.get(id).copied().unwrap_or(0), at: rt::epoch_ms() };
            self.count_drops.insert(id.to_string(), drop);
        } else if n > 0 {
            if let Some(d) = self.count_drops.remove(id) {
                if self.counted_pages.contains(id) && count_blink(&d, n, rt::epoch_ms()) {
                    // what was seen before the blink stays seen, and what was shown doesn't pop up again
                    self.settings.set_in("seenCounts", id, json!(d.seen));
                    self.save_soon();
                    self.quiet_rises.insert(id.to_string(), d.unread);
                    site_log!(id, "{id}: its number came back ({} -> 0 -> {n}): nothing was read meanwhile", d.site);
                }
            }
        }
        self.refresh_count(id);
        if n > 0 {
            self.counted_pages.insert(id.to_string()); // (after: its first number is checked against "seen")
        }
    }

    /// 1.9 "Clear notifications" (the edge tab's menu): what the site counts now counts as seen,
    /// its pop-ups go; a message after this counts again.
    pub fn clear_unread(&mut self, id: &str) {
        let site = *self.site_counts.get(id).unwrap_or(&0);
        self.settings.set_in("seenCounts", id, json!(site.max(self.seen_count(id))));
        self.save_soon();
        self.count_drops.remove(id);
        self.refresh_count(id);
        self.toasts_dismiss_app(id);
        log!("{id}: notifications cleared");
    }

    /// Unread = what the site counts minus what the user has already seen. Whatever it counts while
    /// its chat is on screen has been seen (a message that arrives in the conversation you're reading,
    /// or the likes and follows a site adds to the same number), so it never pops up or shows as a
    /// number once you look away. Remembered across restarts (seen_after: a page ChatDock wasn't
    /// watching).
    pub fn refresh_count(&mut self, id: &str) {
        let site = *self.site_counts.get(id).unwrap_or(&0);
        let seen = self.seen_count(id);
        let seen_now = seen_after(seen, site, self.chat_in_view(id), self.counted_pages.contains(id));
        if seen_now != seen {
            self.settings.set_in("seenCounts", id, json!(seen_now));
            self.save_soon();
        }
        self.set_count(id, site.saturating_sub(seen_now));
    }

    /// A page finished loading: if it never shows a number, it has nothing unread (page_settled).
    pub fn settle_after_load(&mut self, id: &str) {
        self.cancel_settle(id);
        let app = id.to_string();
        let t = timer(SETTLED_MS, move |c| {
            if c.settle_timers.remove(&app).is_some() {
                c.page_settled(&app);
            }
        });
        self.settle_timers.insert(id.to_string(), t);
    }

    pub fn cancel_settle(&mut self, id: &str) {
        if let Some(t) = self.settle_timers.remove(id) {
            rt::cancel(t);
        }
    }

    /// A page that loaded a while ago and has shown no number all along has nothing unread. What
    /// was remembered as seen is from before (read elsewhere meanwhile, say on the phone while the
    /// PC was off), so the next number it shows is all new instead of hiding behind it (seen_after).
    pub fn page_settled(&mut self, id: &str) {
        if !self.counted_pages.contains(id) && self.site_counts.get(id).copied().unwrap_or(0) == 0 {
            self.counted_pages.insert(id.to_string());
            self.refresh_count(id);
        }
    }

    /// The chat on screen changed (the panel came out, another app, back from Settings): what its
    /// site counts now has been seen.
    pub fn counts_seen_in_view(&mut self) {
        let active = self.active();
        if self.chat_in_view(&active) {
            self.refresh_count(&active);
        }
    }

    pub fn set_count(&mut self, id: &str, n: u32) {
        let before = *self.counts.get(id).unwrap_or(&0);
        // back after a blink: as many as were shown before it aren't new
        let shown = self.quiet_rises.remove(id).unwrap_or(0);
        if before == n {
            return;
        }
        self.counts.insert(id.to_string(), n);
        site_log!(id, "unread {id} {before} -> {n} (the site counts {})", self.site_counts.get(id).copied().unwrap_or(0));
        self.broadcast_state();
        let badge = self.settings.app_pref(id, "badge");
        let rise = n > before.max(shown);
        self.update_glow(rise && badge);
        if rise {
            self.schedule_count_popup(id);
        } else if n == 0 && self.count_drops.contains_key(id) {
            // maybe only its title blinking (count_blink): its pop-ups, and the ones waiting for the
            // end of a game, go only if it is still at nothing once that can't be the case any more
            let app = id.to_string();
            timer(BLINK_MS as u64 + 500, move |c| {
                if c.counts.get(&app).copied().unwrap_or(0) == 0 {
                    c.toasts_dismiss_app(&app);
                }
            });
        } else if n == 0 {
            self.toasts_dismiss_app(id); // read elsewhere (e.g. on the phone)
        }
    }

    // -----------------------------------------------------------------------------------------
    // Message pop-ups: who may pop up when
    // -----------------------------------------------------------------------------------------
    pub fn dnd_active(&self) -> bool {
        let until = self.settings.i64("dndUntil");
        until == -1 || (until > 0 && until > rt::epoch_ms()) || self.quiet_hours_now()
    }

    /// Quiet hours (1.9): do-not-disturb every day from–to (Settings → Notifications).
    pub fn quiet_hours_now(&self) -> bool {
        self.settings.bool("quietOn") && in_quiet_hours(rt::local_minutes(), self.settings.i64("quietFrom"), self.settings.i64("quietTo"))
    }

    pub fn set_dnd(&mut self, minutes: i64) {
        let until = if minutes == -1 {
            -1
        } else if minutes > 0 {
            rt::epoch_ms() + minutes * 60_000
        } else {
            0
        };
        self.set_setting("dndUntil", json!(until));
        if until != 0 {
            self.toasts_dismiss_all();
        }
        self.schedule_dnd_end();
        self.broadcast_state();
        log!(
            "do not disturb {}",
            if until == -1 {
                "on".into()
            } else if until > 0 {
                format!("for {minutes} min")
            } else {
                "off".into()
            }
        );
    }

    pub fn schedule_dnd_end(&mut self) {
        rt::cancel(self.dnd_timer);
        self.dnd_timer = 0;
        let until = self.settings.i64("dndUntil");
        if until <= 0 {
            return;
        }
        let ms = (until - rt::epoch_ms()).max(0) as u64;
        self.dnd_timer = timer(ms, |c| {
            c.dnd_timer = 0;
            let until = c.settings.i64("dndUntil");
            if until <= 0 {
                return; // switched off, or "until switched off" chosen meanwhile: not this timer's to end
            }
            if until > rt::epoch_ms() {
                c.schedule_dnd_end(); // a later end was chosen meanwhile (or the clock moved)
                return;
            }
            c.set_setting("dndUntil", json!(0));
            c.broadcast_state();
            log!("do not disturb over");
        });
    }

    /// Every "should this pop up?" rule the user can set, except "already reading that chat" (and
    /// game mode, which keeps pop-ups for later instead: toasts.rs).
    pub fn popup_allowed(&self, id: Option<&str>) -> bool {
        if !self.settings.bool("popups") || self.dnd_active() {
            return false;
        }
        match id {
            Some(id) => self.settings.app_pref(id, "popups"),
            None => true,
        }
    }

    /// Is the user already looking at this app's chat?
    pub fn app_on_screen(&self, id: &str) -> bool {
        self.panel_state == PanelState::Open
            && !self.settings_mode
            && !self.help_mode
            && self.active() == id
            && win32::foreground_window() == self.panel.hwnd
    }

    /// A site raised a web notification (WebView2 NotificationReceived): who wrote, what, and their picture.
    pub fn on_site_notification(&mut self, id: &str, key: u64, title: &str, body: &str, icon: &str, tag: &str) {
        self.last_content_at.insert(id.to_string(), rt::epoch_ms());
        // Discord says where a message is: "Name (#channel, Server)", or just "Name" for a direct
        // message. The pop-up shows the server and channel; a server's pop-ups can be switched off
        // here without touching Discord's own settings (those are the same on the phone). Read
        // before the title is shortened: a long server name would lose its ")".
        let place = if apps::kind(id) == "discord" { discord_place(&clean_text(title, 400)) } else { None };
        let mut title = clean_text(title, 90);
        let mut meta = String::new();
        site_log!(
            id,
            "site notification {id} {{\"title\":{},\"body\":{}{}}}",
            title.chars().count(),
            body.chars().count(),
            if apps::kind(id) != "discord" {
                ""
            } else if place.is_some() {
                ",\"from\":\"server\""
            } else {
                ",\"from\":\"direct\""
            }
        );
        if apps::kind(id) == "discord" {
            match &place {
                Some((_, _, server)) => {
                    self.note_discord_server(server);
                    if !self.discord_server_on(server) {
                        return;
                    }
                }
                None if !self.settings.bool("discordDms") => return,
                None => {}
            }
        }
        if let Some((who, channel, server)) = &place {
            title = clean_text(who, 90);
            meta = clean_text(&format!("{server} · {channel}"), 90);
        }
        // the name at the top of that conversation is the notification's title as the site gave it
        // (shortened, it wouldn't match: then no reply box)
        let title_for_reply = if title.chars().count() < 90 { title.clone() } else { String::new() };
        if !self.popup_allowed(Some(id)) || self.app_on_screen(id) {
            return;
        }
        let a = apps::get(id).unwrap();
        let show_text = self.settings.bool("popupText") && self.settings.app_pref(id, "preview");
        let fields = toasts::Fields {
            title: if title.is_empty() { a.name.to_string() } else { title },
            body: if show_text { clean_text(body, 300) } else { self.t("toast.sentYou") },
            icon: if self.settings.bool("popupAvatar") { safe_icon(icon, id) } else { String::new() },
            tag: if tag.is_empty() { String::new() } else { format!("{id}:{}", clean_text(tag, 80)) },
            source: key,
            meta,
            hint: String::new(),
            // 1.9: a reply box when the site's notification opens the conversation (on Discord a
            // direct message only), aimed at who it is from
            target: inbox::note_reply_allowed(id, place.is_none())
                .then(|| inbox::Latest { name: title_for_reply.clone(), note: key, ..Default::default() })
                .filter(|t| !t.name.is_empty()),
        };
        self.popup(id, fields);
    }

    /// Settings' Discord page: is it on, the servers seen in its notifications (A-Z), and whether
    /// the voice keys work (another program can hold a key).
    fn discord_state(&self) -> Value {
        let mut servers: Vec<(String, bool)> = self
            .settings
            .get("discordServers")
            .as_object()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_bool().unwrap_or(true))).collect())
            .unwrap_or_default();
        servers.sort_by_key(|(name, _)| name.to_lowercase());
        let registered = |action: &str, key: &str| self.settings.str(key).is_empty() || self.hotkeys.iter().any(|(_, a)| *a == action);
        json!({
            "on": self.is_enabled("discord"),
            "servers": servers.iter().map(|(name, on)| json!({ "name": name, "on": on })).collect::<Vec<_>>(),
            "muteOk": registered("discord-mute", "discordMuteKey"),
            "deafenOk": registered("discord-deafen", "discordDeafenKey"),
            // asleep it sends nothing: the page offers to keep it awake
            "sleeps": self.settings.app_pref("discord", "sleep"),
        })
    }

    /// The servers in Discord's own sidebar: each gets its switch in Settings right away, not only
    /// after its first pop-up. (Servers inside a closed folder aren't drawn there; they come with
    /// their first pop-up.)
    pub fn read_discord_servers(&mut self) {
        if !self.chats.has("discord") {
            return;
        }
        let js = "JSON.stringify([...document.querySelectorAll('[data-list-item-id^=\"guildsnav___\"]')]\
            .filter((e) => /^guildsnav___\\d+$/.test(e.getAttribute('data-list-item-id')))\
            .map((e) => { const n = e.closest('[data-dnd-name]') || e.querySelector('[data-dnd-name]'); return (n && n.getAttribute('data-dnd-name')) || ''; })\
            .filter(Boolean))";
        self.chats.execute("discord", js, |r| {
            let names: Vec<String> =
                serde_json::from_str::<String>(&r).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            later(move |c| {
                let before = c.settings.get("discordServers").as_object().map(|m| m.len()).unwrap_or(0);
                for name in &names {
                    c.note_discord_server(&clean_text(name, 100));
                }
                let after = c.settings.get("discordServers").as_object().map(|m| m.len()).unwrap_or(0);
                if after != before {
                    log!("discord servers from its sidebar: {} seen, {} new", names.len(), after - before);
                }
            });
        });
    }

    /// A Discord server seen in a notification: listed in Settings (pop-ups on at first).
    fn note_discord_server(&mut self, server: &str) {
        if server.is_empty() || self.settings.get("discordServers").get(server).is_some() {
            return;
        }
        if self.settings.get("discordServers").as_object().is_some_and(|m| m.len() >= 200) {
            return; // enough to choose from
        }
        self.settings.set_in("discordServers", server, json!(true));
        self.save_soon();
        if self.settings_mode {
            self.broadcast_state();
        }
    }

    fn discord_server_on(&self, server: &str) -> bool {
        self.settings.get("discordServers").get(server).and_then(Value::as_bool).unwrap_or(true)
    }

    /// The unread count went up. If the site didn't say who wrote, still pop something up.
    pub fn schedule_count_popup(&mut self, id: &str) {
        if let Some(t) = self.fallback_timers.remove(id) {
            rt::cancel(t);
        }
        let app = id.to_string();
        let t = timer(2500, move |c| {
            c.fallback_timers.remove(&app);
            c.count_rise_checked(&app, 0);
        });
        self.fallback_timers.insert(id.to_string(), t);
    }

    /// A moment after an unread number went up: who wrote, from the page's chat list where there is
    /// one (these sites never say it in a notification), and the pop-up. Facebook's number counts
    /// its other notifications too (likes, comments, friend requests): a rise with nothing unread in
    /// its chat list and no "… sent you a message" in its title is one of those, and isn't counted
    /// (a page that has only just loaded is read again a few times first: its list comes later).
    fn count_rise_checked(&mut self, app: &str, tries: u32) {
        let due = self.count_popup_due(app);
        let checks = inbox::counts_notifications(app);
        if !inbox::reads_list(app) {
            if due {
                self.count_popup(app, None);
            }
            return;
        }
        if !due && !checks {
            return;
        }
        let a = app.to_string();
        // what the list is checked against (a number that goes up while it is read has a look of its own)
        let site = self.site_counts.get(app).copied().unwrap_or(0);
        self.read_list(
            app,
            Box::new(move |c, read| {
                let shown = c.counts.get(&a).copied().unwrap_or(0);
                if checks && shown > 0 {
                    match &read {
                        inbox::ListRead::NothingUnread if !c.flashed_lately(&a) => {
                            c.not_a_chat(&a, site, 0);
                            return;
                        }
                        // more than the chats that look unread: the rest are its other notifications
                        inbox::ListRead::Unread(_, chats) if *chats > 0 && shown > *chats => c.not_a_chat(&a, site, *chats),
                        inbox::ListRead::Unknown if tries < 4 && c.loaded_lately(&a) => {
                            let b = a.clone();
                            timer(3000, move |c| c.count_rise_checked(&b, tries + 1));
                            return;
                        }
                        _ => {}
                    }
                }
                if c.count_popup_due(&a) {
                    c.count_popup(&a, read.latest());
                }
            }),
        );
    }

    /// The title said "… sent you a message" in the last 15 s.
    fn flashed_lately(&self, app: &str) -> bool {
        self.last_flash.get(app).is_some_and(|(_, at)| rt::epoch_ms() - at < 15_000)
    }

    /// The app's page (re)loaded in the last 30 s.
    fn loaded_lately(&self, app: &str) -> bool {
        rt::epoch_ms() - self.load_started_at.get(app).copied().unwrap_or(0) < 30_000
    }

    /// Of what the site counted (`site`, when its list was read) only `chats` are unread chats
    /// (count_rise_checked): the rest counts as seen, so the number stays the chats' own.
    fn not_a_chat(&mut self, app: &str, site: u32, chats: u32) {
        let site = site.min(self.site_counts.get(app).copied().unwrap_or(0));
        if chats == 0 {
            site_log!(app, "{app}: its number went up without an unread chat (one of its other notifications): not counted");
        } else {
            site_log!(app, "{app}: {chats} of its number are unread chats, the rest are its other notifications");
        }
        self.settings.set_in("seenCounts", app, json!(site.saturating_sub(chats).max(self.seen_count(app))));
        self.save_soon();
        self.refresh_count(app);
    }

    /// Is a pop-up for `app`'s unread number still wanted (checked again after its list was read)?
    fn count_popup_due(&self, app: &str) -> bool {
        let count = *self.counts.get(app).unwrap_or(&0);
        if !self.popup_allowed(Some(app)) || self.app_on_screen(app) || count == 0 {
            return false;
        }
        let now = rt::epoch_ms();
        if now - self.last_content_at.get(app).copied().unwrap_or(0) < 8000 {
            return false; // already shown with name + text
        }
        // page just (re)loaded: old unread counts are not new messages
        now - self.load_started_at.get(app).copied().unwrap_or(0) >= COUNT_POPUP_GRACE_MS
    }

    /// The pop-up for `app`'s unread number: who wrote and what when its chat list said so (a click
    /// opens that conversation), else "new message · N unread".
    pub(crate) fn count_popup(&mut self, app: &str, latest: Option<inbox::Latest>) {
        let count = *self.counts.get(app).unwrap_or(&0);
        let tag = format!("{app}:count"); // one card per app, updated in place
        let fields = match latest {
            Some(l) => {
                let show_text = self.settings.bool("popupText") && self.settings.app_pref(app, "preview");
                toasts::Fields {
                    title: clean_text(&l.name, 90),
                    body: if show_text { clean_text(&l.text, 300) } else { self.t("toast.sentYou") },
                    icon: if self.settings.bool("popupAvatar") { safe_icon(&l.avatar, app) } else { String::new() },
                    tag,
                    source: 0,
                    meta: if count > 1 { self.tv("toast.unread", &[("n", count.to_string())]) } else { String::new() },
                    hint: String::new(),
                    target: Some(l),
                }
            }
            None => {
                let now = rt::epoch_ms();
                let flash =
                    self.last_flash.get(app).filter(|(_, at)| now - at < 15_000).map(|(t, _)| clean_text(t, 120)).unwrap_or_default();
                // Discord says who wrote only with its own desktop notifications on (a setting of each
                // browser, ChatDock's too): none from it yet, so the card says where to turn them on
                let hint = if apps::kind(app) == "discord" && self.last_content_at.get(app).copied().unwrap_or(0) == 0 {
                    self.t("toast.discordWho")
                } else {
                    String::new()
                };
                toasts::Fields {
                    title: if flash.is_empty() { self.t("toast.newMessage") } else { flash },
                    body: self.tv("toast.unread", &[("n", count.to_string())]),
                    icon: String::new(),
                    tag,
                    source: 0,
                    meta: String::new(),
                    hint,
                    target: None,
                }
            }
        };
        self.popup(app, fields);
    }

    pub fn test_popup(&mut self) {
        let id = self.active();
        let avatar = format!("data:image/png;base64,{}", toasts::base64(include_bytes!("../../assets/icon.png")));
        let fields = toasts::Fields {
            title: self.t("toast.testTitle"),
            body: if self.settings.bool("popupText") { self.t("toast.testBody") } else { self.t("toast.sentYou") },
            icon: if self.settings.bool("popupAvatar") { avatar } else { String::new() },
            tag: "test".into(),
            source: 0,
            meta: String::new(),
            hint: String::new(),
            target: None,
        };
        self.popup(&id, fields);
    }

    // -----------------------------------------------------------------------------------------
    // After an update: say so once, and offer what's new
    // -----------------------------------------------------------------------------------------
    /// Did this start come right after an update? Returns the version we came from (or 'older').
    pub fn detect_update(&mut self) -> Option<String> {
        let now = rt::version();
        let pending = self.settings.get("pendingUpdate").clone();
        let last = self.settings.str("lastVersion").to_string();
        self.set_setting("lastVersion", json!(now));
        if !pending.is_null() {
            self.set_setting("pendingUpdate", Value::Null);
        }
        let pending_to = pending.get("to").and_then(Value::as_str).unwrap_or("");
        let from = if pending_to == now {
            pending.get("from").and_then(Value::as_str).map(str::to_string)
        } else if !last.is_empty() && last != now {
            Some(last)
        } else if last.is_empty() && self.settings.bool("onboarded") {
            Some("older".into()) // builds before 1.3 didn't record their version
        } else {
            None
        };
        let from = from?;
        let notes = if pending_to == now { pending.get("notes").and_then(Value::as_str).unwrap_or("").to_string() } else { String::new() };
        self.set_setting("whatsNew", json!({ "version": now, "from": from, "notes": notes, "at": rt::epoch_ms() }));
        log!("updated {from} -> {now}");
        Some(from)
    }

    /// The version the user updated from ("older" = before 1.3, which didn't record it), if this
    /// start came right after an update to the version running now.
    pub fn updated_from(&self) -> Option<String> {
        let w = self.settings.get("whatsNew");
        if w.get("version").and_then(Value::as_str) != Some(rt::version().as_str()) {
            return None;
        }
        w.get("from").and_then(Value::as_str).filter(|f| !f.is_empty()).map(str::to_string)
    }

    /// What changed for whoever updated to the version running now: one list per release since the
    /// version they came from, newest first (after a fresh install, this release's). Our own
    /// translated texts ("whatsnew.<build>" in ui/i18n-data.js), else the release notes that came
    /// with the update. The hold-to-open edge (1.4) goes on top: it changes how ChatDock opens.
    pub fn whats_new_sections(&self) -> Vec<(String, Vec<String>)> {
        let now = rt::version();
        let from = self.updated_from();
        let wanted = |v: &str| match from.as_deref() {
            None => version_parts(v) == version_parts(&now),
            // 1.5.1 only fixed what 1.5.0 broke
            Some(f) => (f == "older" || version_less(f, v)) && !version_less(&now, v) && (v != "1.5.1" || f == "1.5.0"),
        };
        let mut found: Vec<(String, String)> = i18n::news_keys().into_iter().filter(|(v, _)| wanted(v)).collect();
        found.sort_by_key(|(v, _)| (v != "1.4.0", std::cmp::Reverse(version_parts(v))));
        let mut sections: Vec<(String, Vec<String>)> = found
            .into_iter()
            .map(|(v, key)| {
                let text = self.t(&key);
                (v, text.lines().map(|l| l.trim().trim_start_matches('•').trim().to_string()).filter(|l| !l.is_empty()).collect())
            })
            .filter(|(_, lines): &(String, Vec<String>)| !lines.is_empty())
            .collect();
        if sections.is_empty() && from.is_some() {
            let notes = note_lines(self.settings.get("whatsNew").get("notes").and_then(Value::as_str).unwrap_or(""));
            if !notes.is_empty() {
                sections.push((now, notes));
            }
        }
        sections
    }

    /// What's new for the settings screen (Updates): the same lists as one.
    pub fn whats_new_state(&self) -> Value {
        let sections = self.whats_new_sections();
        if sections.is_empty() {
            return Value::Null;
        }
        let now = rt::version();
        let text = sections.iter().flat_map(|(_, lines)| lines).map(|l| format!("• {l}")).collect::<Vec<_>>().join("\n");
        let at = self.settings.get("whatsNew").get("at").and_then(Value::as_i64).unwrap_or(0);
        json!({
            "title": self.tv("upd.notesFor", &[("version", self.build_name(&now))]),
            "text": text,
            "justUpdated": self.updated_from().is_some() && rt::epoch_ms() - at < 24 * 60 * 60 * 1000,
        })
    }

    /// Right after an update (which the user started a moment ago): "ChatDock is now on Version
    /// 1.x ✓" and what's new since the version they had, in a window in the middle of the screen. It
    /// never takes the keyboard, and waits while a game runs in exclusive fullscreen or a
    /// presentation is on. Only a pop-up when there is nothing to list.
    pub fn announce_updated(&mut self) {
        if !self.whats_new_sections().is_empty() {
            if win32::nothing_may_show() {
                timer(5000, |c| c.announce_updated());
            } else {
                self.show_whats_new_window();
            }
            return;
        }
        let version = self.build_name(&rt::version());
        let item = toasts::Item::new_own(
            "chatdock",
            "ChatDock",
            "logo",
            "#22c55e",
            self.t("toast.updated"),
            self.tv("toast.updatedTitle", &[("version", version)]),
            self.t("toast.updatedBody"),
            String::new(),
            "chatdock:updated",
            "whatsnew",
        );
        self.toasts_push(item);
    }

    // -----------------------------------------------------------------------------------------
    // RAM figures for the settings screen
    // -----------------------------------------------------------------------------------------
    pub fn memory_stats(&self) -> chats::Memory {
        self.chats.memory()
    }

    pub fn can_autostart(&self) -> bool {
        !cfg!(debug_assertions) && !self.args.profile
    }

    pub fn set_open_at_login(&mut self, on: bool) {
        if !self.can_autostart() {
            return;
        }
        autostart::set(on);
        self.autostart_cache = autostart::get();
        self.broadcast_state();
    }

    pub fn register_hotkey(&mut self) {
        let acc = self.settings.str("hotkey").to_string();
        let discord = self.is_enabled("discord");
        let keys = [
            ("panel", acc.clone()),
            ("discord-mute", if discord { self.settings.str("discordMuteKey").to_string() } else { String::new() }),
            ("discord-deafen", if discord { self.settings.str("discordDeafenKey").to_string() } else { String::new() }),
            ("reply", self.settings.str("replyKey").to_string()),
        ];
        self.hotkeys = tray::register_hotkeys(&keys);
        self.hotkey_ok = self.hotkeys.iter().any(|(_, a)| *a == "panel");
        log!("hotkeys {:?}", self.hotkeys.iter().map(|(_, a)| *a).collect::<Vec<_>>());
        log!(
            "hotkey {acc} {}",
            if self.hotkey_ok {
                "registered"
            } else if acc.is_empty() {
                "off"
            } else {
                "FAILED"
            }
        );
        // said once per key: the Discord keys register again with it on their changes
        if self.hotkey_ok || acc.is_empty() {
            self.hotkey_warned.clear();
        } else if !self.args.selftest && self.hotkey_warned != acc {
            self.hotkey_warned = acc.clone();
            let body = self.tv("balloon.hotkeyBody", &[("hotkey", self.hotkey_label())]);
            let title = self.t("balloon.hotkeyTitle");
            self.notice(&title, &body);
        }
    }

    /// A global hotkey was pressed (its shortcut id).
    pub fn on_shortcut(&mut self, id: u32) {
        match self.hotkeys.iter().find(|(k, _)| *k == id).map(|(_, a)| *a) {
            Some("panel") => self.on_hotkey(),
            Some("discord-mute") => self.discord_voice(0),
            Some("discord-deafen") => self.discord_voice(1),
            Some("reply") => self.reply_to_newest(),
            _ => {}
        }
    }

    /// 1.9: buttons on the screen-edge tab — in a Discord call: mic, sound and leave; while
    /// Spotify plays (or has a song up): back, play/pause and next, with the song.
    pub fn edge_controls(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for id in self.enabled_apps() {
            match apps::kind(id) {
                "discord" if self.chats.in_call(id) => out.push(json!({ "app": id, "kind": "discord" })),
                "spotify" if self.chats.has(id) => {
                    let song = self.now_playing.get(id).map(String::as_str).unwrap_or("");
                    let playing = self.chats.playing_audio(id);
                    // (Spotify's own title while nothing is up: no buttons)
                    if playing || (!song.is_empty() && !song.eq_ignore_ascii_case("spotify") && !song.starts_with("Spotify ")) {
                        out.push(json!({ "app": id, "kind": "spotify", "playing": playing, "song": song }));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// A button of edge_controls was clicked (the panel stays as it is).
    pub fn on_tab_control(&mut self, app: &str, action: &str) {
        if !self.is_enabled(app) {
            return;
        }
        let js = match (apps::kind(app), action) {
            ("discord", "mute") => return self.discord_voice(0),
            ("discord", "deafen") => return self.discord_voice(1),
            // Discord's voice panel: its "Disconnect" button (named in Discord's own language)
            ("discord", "leave") => {
                "(() => { const names = /^(disconnect|ตัดการเชื่อมต่อ|断开连接|中斷連線|切断|接続を切る|verbindung trennen|trennen)$/i;                  const b = [...document.querySelectorAll('section[class*=\"panels\"] button[aria-label]')].find(b => names.test(b.getAttribute('aria-label').trim()));                  if (!b) return 'none'; b.click(); return 'clicked'; })()"
            }
            ("spotify", "prev") => "(() => { const b = document.querySelector('[data-testid=\"control-button-skip-back\"]'); if (!b) return 'none'; b.click(); return 'clicked'; })()",
            ("spotify", "play") => "(() => { const b = document.querySelector('[data-testid=\"control-button-playpause\"]'); if (!b) return 'none'; b.click(); return 'clicked'; })()",
            ("spotify", "next") => "(() => { const b = document.querySelector('[data-testid=\"control-button-skip-forward\"]'); if (!b) return 'none'; b.click(); return 'clicked'; })()",
            _ => return,
        };
        let (a, what) = (app.to_string(), action.to_string());
        self.chats.execute(app, js, move |r| {
            later(move |c| {
                log!("edge control {a} {what}: {}", if r.contains("clicked") { "clicked" } else { "no button" });
                if !r.contains("clicked") {
                    // the page changed: say so instead of doing nothing
                    let title = c.t("ctl.notFound");
                    c.notice_brief(&title, "", 2200);
                }
            });
        });
    }

    /// Mute / deafen in Discord from anywhere, a game included, like the Discord app's own keys:
    /// presses Discord's own switch in its page (0 = the mic, 1 = the sound), then says how it is
    /// now in a short pop-up.
    pub fn discord_voice(&mut self, which: usize) {
        // the Discord in a call (a second account may be the one), else the first one open
        let id = self
            .enabled_apps()
            .into_iter()
            .filter(|a| apps::kind(a) == "discord")
            .find(|a| self.chats.in_call(a))
            .or_else(|| self.enabled_apps().into_iter().find(|a| apps::kind(a) == "discord" && self.chats.has(a)))
            .unwrap_or("discord");
        if !self.chats.has(id) {
            let title = self.t("dc.notOpen");
            self.notice_brief(&title, "", 2500);
            return;
        }
        // Discord's user panel (bottom left): its last two switches are the mic and the sound, on
        // the account row under anything a voice channel adds.
        let js = format!(
            "(() => {{ const s = document.querySelectorAll('section[class*=\"panels\"] button[role=\"switch\"]'); const b = s[s.length - 2 + {which}]; \
             if (!b) return 'none'; b.click(); return 'clicked'; }})()"
        );
        self.chats.execute(id, &js, move |r| {
            if r.contains("none") {
                later(move |c| c.discord_voice_keys(id, which)); // no switch found: Discord's own keys
                return;
            }
            timer(250, move |c| c.discord_voice_said(id, which));
        });
    }

    /// Discord's own shortcuts (Ctrl+Shift+M, Ctrl+Shift+D), typed into its page.
    fn discord_voice_keys(&mut self, id: &'static str, which: usize) {
        let (key, code, vk) = if which == 0 { ("M", "KeyM", 77) } else { ("D", "KeyD", 68) };
        for kind in ["rawKeyDown", "keyUp"] {
            let params = json!({ "type": kind, "modifiers": 2 | 8, "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk });
            self.chats.cdp(id, "Input.dispatchKeyEvent", &params.to_string(), |_| {});
        }
        log!("discord voice key {which}: no switch found, sent Discord's shortcut");
        let title = self.t(if which == 0 { "dc.muteToggled" } else { "dc.deafenToggled" });
        self.notice_brief(&title, "", 1800);
    }

    /// Push-to-talk (wheel.rs reads the key): in a Discord voice channel the mic is on only while
    /// the key is held. The edge glows green meanwhile.
    pub fn ptt(&mut self, down: bool) {
        if down && (!self.settings.bool("pttOn") || !self.chats.in_call("discord")) {
            return;
        }
        // a release always mutes (the call flag may be off for a moment while the page reloads)
        if !down && !self.edge.talking && !self.chats.in_call("discord") {
            return;
        }
        if self.chats.has("discord") {
            self.discord_mic(down);
        }
        self.edge.talking = down;
        self.update_glow(false);
        if down {
            self.ptt_watch();
        }
    }

    /// A key-up that never arrived (ChatDock busy, the key let go while another window took the
    /// input): checked every half second while talking, so Discord never stays open.
    fn ptt_watch(&mut self) {
        timer(500, |c| {
            if !c.edge.talking {
                return;
            }
            if crate::wheel::ptt_held() && c.chats.in_call("discord") {
                c.ptt_watch();
            } else {
                log!("push-to-talk: the key is up (its release went missing)");
                crate::wheel::set_ptt(0); // (resets the held state)
                c.apply_ptt();
                c.ptt(false);
                if !c.chats.in_call("discord") {
                    c.edge.talking = false;
                    c.update_glow(false);
                }
            }
        });
    }

    /// The push-to-talk key from the settings to wheel.rs (none while it is off or Discord is).
    pub fn apply_ptt(&mut self) {
        let on = self.settings.bool("pttOn") && self.is_enabled("discord");
        let code = if on { crate::wheel::key_code(self.settings.str("pttKey")).unwrap_or(0) } else { 0 };
        // only in a call: a side button means copies of every mouse movement (a gaming mouse sends
        // thousands a second), which nothing needs outside one (on_call calls this again)
        crate::wheel::set_ptt(if self.chats.in_call("discord") { code } else { 0 });
        // a keyboard key is read only while in a Discord call (stopping while held mutes)
        crate::wheel::poll(crate::wheel::is_key(code) && self.chats.in_call("discord"));
    }

    /// Discord's mic on or off (its user panel's switch says aria-checked="true" while muted):
    /// clicked only when it isn't that way already, so it never toggles the wrong way; looked at
    /// again a moment later and tried again until it is (the switch may not be on the page yet).
    pub fn discord_mic(&mut self, on: bool) {
        self.mic_gen = self.mic_gen.wrapping_add(1);
        self.discord_mic_try(on, self.mic_gen, 0, 0);
    }

    /// `tries`: looks so far; `clicks`: clicks made for this press or release. Only the newest
    /// press or release acts. For up to a second after a click nothing more is clicked until the
    /// switch shows that click (Discord can be slow to, and a click made on the old state would
    /// flip it back), and at most two clicks per change.
    fn discord_mic_try(&mut self, on: bool, gen: u32, tries: u32, clicks: u32) {
        if gen != self.mic_gen {
            return;
        }
        let pending = match self.mic_click_at {
            Some((at, muted)) if at.elapsed().as_millis() < 1000 => {
                if muted {
                    "true"
                } else {
                    "false"
                }
            }
            _ => "null",
        };
        let want_muted = !on;
        let may_click = clicks < 2;
        let js = format!(
            "(() => {{ const s = document.querySelectorAll('section[class*=\"panels\"] button[role=\"switch\"]'); const b = s[s.length - 2];              if (!b) return 'none'; const m = b.getAttribute('aria-checked') === 'true'; if ({pending} !== null && m !== {pending}) return 'wait';              if (m === {want_muted}) return 'ok'; if (!{may_click}) return 'wrong'; b.click(); return 'clicked'; }})()"
        );
        self.chats.execute("discord", &js, move |r| {
            later(move |c| {
                if r.contains("wait") {
                    timer(150, move |c| c.discord_mic_try(on, gen, tries, clicks));
                    return;
                }
                if r.contains("clicked") {
                    c.mic_click_at = Some((std::time::Instant::now(), want_muted));
                } else if !r.contains("none") {
                    c.mic_click_at = None; // the last click shows (or a second went by)
                }
                if r.contains("ok") || gen != c.mic_gen {
                    return;
                }
                if tries >= 20 || r.contains("wrong") {
                    log!("push-to-talk: Discord's mic switch not found or not changing");
                    return;
                }
                let clicks = clicks + u32::from(r.contains("clicked"));
                timer(if r.contains("clicked") { 150 } else { 500 }, move |c| c.discord_mic_try(on, gen, tries + 1, clicks));
            });
        });
    }

    fn discord_voice_said(&mut self, id: &'static str, which: usize) {
        let js = format!(
            "(() => {{ const s = document.querySelectorAll('section[class*=\"panels\"] button[role=\"switch\"]'); const b = s[s.length - 2 + {which}]; \
             return b ? b.getAttribute('aria-checked') : 'none'; }})()"
        );
        self.chats.execute(id, &js, move |r| {
            let on = r.contains("true");
            later(move |c| {
                let key = match (which, on) {
                    (0, true) => "dc.muted",
                    (0, false) => "dc.unmuted",
                    (_, true) => "dc.deafened",
                    (_, false) => "dc.undeafened",
                };
                log!("discord voice {key}");
                let title = c.t(key);
                c.notice_brief(&title, "", 1800);
            });
        });
    }

    pub fn on_hotkey(&mut self) {
        log!("hotkey {}", self.snap());
        if self.panel_state == PanelState::Open && win32::foreground_window() != self.panel.hwnd {
            // pinned panel sitting behind the game -> bring it forward for typing
            self.remember_foreground("hotkey");
            self.focus_panel();
            return;
        }
        self.toggle_panel("hotkey");
    }

    /// WebView2's browser process is gone: every page is dead and can't be brought back from here.
    /// Start ChatDock again (a clean exit first, so the single-instance lock is free).
    pub fn restart_after_crash(&mut self, why: &str) {
        if self.recovering || self.quitting {
            return;
        }
        self.recovering = true;
        if SESSION_ENDING.load(std::sync::atomic::Ordering::SeqCst) || win32::shutting_down() {
            log!("{why} while Windows signs out: quitting");
            self.quit();
            return;
        }
        // The new copy inherits this: a browser that crashes again right away is left alone
        // (the tray still works, Quit and start ChatDock again), instead of restarting forever.
        const KEY: &str = "CHATDOCK_CRASH_RESTART_AT";
        let now = rt::epoch_ms();
        let last = std::env::var(KEY).ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        if !crash_restart_allowed(now, last) {
            log!("{why} again, within 2 minutes of the last restart: not restarting by itself (asking)");
            ask_restart(); // (every page is gone with the browser: only Windows itself can ask)
            return;
        }
        std::env::set_var(KEY, now.to_string());
        log!("{why}: starting ChatDock again");
        self.settings.flush();
        rt::app().request_restart();
    }

    /// The renderer that draws ChatDock's own pages crashed (they share one, so every page reports
    /// it): load them all again, once, a moment later; slower each time it happens again.
    pub fn reload_ui_pages(&mut self) {
        if self.recovering || self.quitting || self.ui_reload_pending {
            return;
        }
        let now = rt::epoch_ms();
        self.ui_crashes.retain(|t| now - t < 60_000);
        self.ui_crashes.push(now);
        let n = self.ui_crashes.len() as u32;
        if n > 4 {
            self.restart_after_crash("ChatDock's own pages keep crashing");
            return;
        }
        self.ui_reload_pending = true;
        let delay = (300 * 3u64.pow(n - 1)).min(10_000);
        log!("ChatDock's own pages crashed: loading them again in {delay} ms");
        timer(delay, |c| {
            c.ui_reload_pending = false;
            if c.recovering || c.quitting {
                return;
            }
            let mut pages = vec![c.panel.clone(), c.tab.clone(), c.glow.clone(), c.edgewin.clone(), c.toastwin.clone()];
            pages.extend(c.update_win.clone());
            pages.extend(c.whatsnew.win.clone());
            for w in pages {
                c.ready.remove(w.w.label());
                let _ = w.w.reload();
            }
        });
    }

    pub fn quit(&mut self) {
        self.quitting = true;
        self.settings.flush();
        log!("quit");
        rt::app().exit(0);
    }
}

/// Keys for Discord's mute / deafen (the panel's hotkeys are in HOTKEYS).
/// The reply box's hotkey (1.8): R for reply.
pub const REPLY_KEYS: [(&str, &str); 2] = [("Control+Alt+R", "Ctrl + Alt + R"), ("Control+Alt+Shift+R", "Ctrl + Alt + Shift + R")];

/// Push-to-talk keys offered (wheel.rs names; a label starting with "ptt." is translated).
pub const PTT_KEYS: [(&str, &str); 13] = [
    ("Mouse4", "ptt.mouse4"),
    ("Mouse5", "ptt.mouse5"),
    ("KeyV", "V"),
    ("KeyB", "B"),
    ("KeyT", "T"),
    ("KeyX", "X"),
    ("KeyZ", "Z"),
    ("KeyC", "C"),
    ("CapsLock", "Caps Lock"),
    ("Backquote", "` ~"),
    ("F13", "F13"),
    ("F14", "F14"),
    ("F15", "F15"),
];

pub const VOICE_KEYS: [(&str, &str); 6] = [
    ("Control+Alt+M", "Ctrl + Alt + M"),
    ("Control+Alt+D", "Ctrl + Alt + D"),
    ("Control+Alt+Shift+M", "Ctrl + Alt + Shift + M"),
    ("Control+Alt+Shift+D", "Ctrl + Alt + Shift + D"),
    ("Alt+F9", "Alt + F9"),
    ("Alt+F10", "Alt + F10"),
];

pub const PREF_KEYS: [&str; 45] = [
    "lang",
    "side",
    "edgeMode",
    "edgeHold",
    "edgeWheel",
    "displayId",
    "glow",
    "theme",
    "opacity",
    "pinned",
    "muted",
    "hotkey",
    "autostart",
    "introOnStart",
    "hideFromCapture",
    "popups",
    "popupText",
    "popupAvatar",
    "popupSound",
    "popupPosition",
    "popupDuration",
    "popupMax",
    "popupQuietFullscreen",
    "popupDisplay",
    "discordDms",
    "discordMuteKey",
    "discordDeafenKey",
    "quickReplies",
    "replyKey",
    "pttOn",
    "pttKey",
    "updateAutoCheck",
    "updateAutoDownload",
    "ramSaver",
    "quietOn",
    "quietFrom",
    "quietTo",
    "chimeSound",
    "vipSound",
    "appSounds",
    "accent",
    "reduceMotion",
    "profile",
    "profileAuto",
    "keywords",
];

/// "Gaming during full-screen games" looks this often.
const PROFILE_WATCH_MS: u64 = 4000;

/// A page that stays signed in this long after loading counts as logged in (see check_login).
const LOGGED_IN_AFTER_MS: u64 = 20_000;

/// The accent colours of the panel and Settings (1.9; panel.css has their shades).
pub const ACCENTS: [&str; 7] = ["blue", "purple", "pink", "red", "orange", "green", "teal"];

/// The quick replies: the user's own (setting quickReplies), or `defaults` (the language's three).
fn quick_list(own: &Value, defaults: &[String; 3]) -> Vec<String> {
    let own: Vec<String> = own.as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default();
    if own.is_empty() {
        defaults.to_vec()
    } else {
        own
    }
}

/// At most three quick replies, each 1-60 characters that aren't all spaces.
fn quick_replies_ok(v: &Value) -> bool {
    v.as_array()
        .is_some_and(|a| a.len() <= 3 && a.iter().all(|t| t.as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 60)))
}

/// Important people: at most 50, each of a known app, with a name of 1-80 characters.
fn vips_ok(v: &Value) -> bool {
    v.as_array().is_some_and(|a| {
        a.len() <= 50
            && a.iter().all(|p| {
                p.get("app").and_then(Value::as_str).is_some_and(|x| apps::get(x).is_some())
                    && p.get("name").and_then(Value::as_str).is_some_and(|n| !n.trim().is_empty() && n.chars().count() <= 80)
            })
    })
}

/// A WebView2 crash restarts ChatDock by itself unless the last such restart was under 2
/// minutes ago (then it would only crash again: the user is asked instead).
fn crash_restart_allowed(now: i64, last: i64) -> bool {
    now - last >= 120_000
}

/// The chats' browser keeps crashing: a Windows message (it needs no browser) asks whether to
/// start ChatDock again, without holding anything up meanwhile.
fn ask_restart() {
    std::thread::spawn(|| {
        use windows::{
            core::HSTRING,
            Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONWARNING, MB_YESNO},
        };
        let text = "ChatDock's chat pages stopped working twice in a row.
Start ChatDock again?

หน้าแชทของ ChatDock หยุดทำงานซ้ำสองครั้ง เริ่ม ChatDock ใหม่ไหม";
        let answer = unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("ChatDock"), MB_YESNO | MB_ICONWARNING) };
        if answer == IDYES {
            later(|c| {
                log!("restart asked for after repeated crashes");
                c.settings.flush();
                rt::app().request_restart();
            });
        }
    });
}

/// "1.5.2" -> [1, 5, 2] (anything unreadable counts as 0)
pub fn version_parts(v: &str) -> Vec<u64> {
    v.split(['.', '-', '+']).take(3).map(|p| p.parse().unwrap_or(0)).collect()
}

/// "1.3.0" < "1.4.0" (numbers compared part by part)
pub fn version_less(a: &str, b: &str) -> bool {
    version_parts(a) < version_parts(b)
}

/// The points of a release's notes (Markdown from GitHub): its "- " lines, without the formatting.
fn note_lines(notes: &str) -> Vec<String> {
    notes
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("- ").or_else(|| l.trim_start().strip_prefix("* ")))
        .map(|l| clean_text(&l.replace(['*', '`'], ""), 300))
        .filter(|l| !l.is_empty())
        .take(12)
        .collect()
}

/// Where a Discord notification's message is: "Name (#channel, Server)" -> (name, "#channel",
/// server). None for a direct message ("Name") or a group ("Name (Group)").
pub fn discord_place(title: &str) -> Option<(String, String, String)> {
    let t = title.trim();
    let inner = t.strip_suffix(')')?;
    let open = inner.find(" (#")?;
    let (who, rest) = (inner[..open].trim(), &inner[open + 2..]);
    let (channel, server) = rest.split_once(", ")?;
    let (channel, server) = (channel.trim(), server.trim());
    if who.is_empty() || channel.len() < 2 || server.is_empty() {
        return None;
    }
    Some((who.to_string(), channel.to_string(), server.to_string()))
}

/// "(3) Instagram" -> Some(3); no count in front -> None
pub fn parse_count(title: &str) -> Option<u32> {
    let t = title.trim_start();
    let rest = t.strip_prefix('(')?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let after = &rest[digits.len()..];
    let after = after.strip_prefix('+').unwrap_or(after);
    if !after.starts_with(')') {
        return None;
    }
    digits.parse().ok()
}

/// How much of what a site counts the user has already seen, now that it counts `site`.
/// `counted`: this page has already shown a number, so `seen` has been checked against it.
fn seen_after(seen: u32, site: u32, in_view: bool, counted: bool) -> u32 {
    if site == 0 && !counted {
        seen // no number yet: the page may still be loading
    } else if in_view {
        site // on screen: everything it counts has been seen
    } else if counted || site >= seen {
        // watched all along, it went down (read elsewhere); or the same or more: the seen part stays seen
        seen.min(site)
    } else {
        // it went down while ChatDock wasn't watching (closed, the app asleep or off), then new
        // messages came: old and new can't be told apart, so none of them is hidden
        0
    }
}

/// Titles like "Somchai sent you a message" / "สมชาย ส่งข้อความถึงคุณ" (not the site's normal title)
pub fn message_words(title: &str) -> bool {
    let t = title.to_lowercase();
    ["messag", "sent", "wrote", "replied", "mention", "ส่ง", "ข้อความ", "ทัก", "ตอบกลับ", "กล่าวถึง"].iter().any(|w| t.contains(w))
}

/// A pop-up's picture: from the app's own sites over https, or a plain picture of at most 64 KB
/// written into the address; nothing else (a page can't make ChatDock fetch from anywhere).
pub fn safe_icon(url: &str, app: &str) -> String {
    let lower = url.get(..24).unwrap_or(url).to_ascii_lowercase();
    let data_ok = ["data:image/png;", "data:image/jpeg;", "data:image/jpg;", "data:image/gif;", "data:image/webp;"]
        .iter()
        .any(|p| lower.starts_with(p));
    // a picture from the app's own sites (https only), or a small picture inside the address
    if (data_ok && url.len() <= 64 * 1024) || (url.len() <= 4096 && apps::owns(app, url)) {
        url.to_string()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        chat_switches, count_blink, crash_restart_allowed, in_quiet_hours, quick_list, quick_replies_ok, safe_icon, same_folder,
        seen_after, sleep_after_ms, sleep_rule, test_folder, vips_ok, CountDrop,
    };

    #[test]
    fn pop_up_pictures_come_only_from_the_apps_own_sites() {
        let ig = "https://scontent-bkk1-1.cdninstagram.com/v/t51/x.jpg";
        assert_eq!(safe_icon(ig, "instagram"), ig);
        assert_eq!(safe_icon("https://cdn.discordapp.com/avatars/1/a.png", "discord"), "https://cdn.discordapp.com/avatars/1/a.png");
        assert_eq!(safe_icon(ig, "discord"), ""); // another app's site
        assert_eq!(safe_icon("https://evil.example/x.png", "instagram"), "");
        assert_eq!(safe_icon("http://scontent.cdninstagram.com/x.jpg", "instagram"), ""); // not https
        let small = format!("data:image/png;base64,{}", "A".repeat(1000));
        assert_eq!(safe_icon(&small, "telegram"), small);
        let big = format!("data:image/png;base64,{}", "A".repeat(70_000));
        assert_eq!(safe_icon(&big, "telegram"), ""); // over 64 KB
        assert_eq!(safe_icon("data:image/svg+xml;base64,AAAA", "telegram"), "");
        // not a plain picture
    }

    #[test]
    fn quiet_hours_can_run_past_midnight() {
        let (h23, h8) = (23 * 60, 8 * 60);
        assert!(in_quiet_hours(23 * 60 + 30, h23, h8));
        assert!(in_quiet_hours(2 * 60, h23, h8));
        assert!(in_quiet_hours(h23, h23, h8)); // from: in
        assert!(!in_quiet_hours(h8, h23, h8)); // to: out
        assert!(!in_quiet_hours(12 * 60, h23, h8));
        // the same day: 13:00-14:30
        assert!(in_quiet_hours(14 * 60, 13 * 60, 14 * 60 + 30));
        assert!(!in_quiet_hours(15 * 60, 13 * 60, 14 * 60 + 30));
        // from = to: never (nothing chosen yet)
        assert!(!in_quiet_hours(h8, h8, h8));
    }

    #[test]
    fn the_ram_saver_puts_more_apps_to_sleep_and_sooner() {
        // off: as before 1.9, the apps set to sleep and those that couldn't alert anyway
        assert!(sleep_rule("off", true, true, true));
        assert!(sleep_rule("off", false, false, false));
        assert!(!sleep_rule("off", false, false, true)); // its unread number still counts
        assert!(!sleep_rule("off", false, true, true));
        // saver: apps with pop-ups off too (their unread number waits until they're opened)
        assert!(sleep_rule("saver", false, false, true));
        assert!(!sleep_rule("saver", false, true, true));
        // max: every app
        assert!(sleep_rule("max", false, true, true));
        // an unknown value is "off"
        assert!(!sleep_rule("??", false, false, true));
        assert_eq!(sleep_after_ms("off"), 10 * 60 * 1000);
        assert_eq!(sleep_after_ms("saver"), 10 * 60 * 1000);
        assert_eq!(sleep_after_ms("max"), 5 * 60 * 1000);
    }

    #[test]
    fn pages_are_drawn_on_the_power_saving_graphics_card() {
        // 1.9: on a laptop with two graphics cards WebView2 drew on the gaming one (2026-12-18:
        // 125 MB of its memory and 273 MB of RAM more than on the built-in one)
        assert!(chat_switches(false, true, None).contains("--force_low_power_gpu"));
        // "lowPowerGpu": false in settings.json: no switch (a PC where it draws badly)
        assert!(!chat_switches(false, false, None).contains("--force_low_power_gpu"));
        assert!(chat_switches(true, true, None).contains("CalculateNativeWinOcclusion"));
        assert!(chat_switches(false, true, Some("--x")).ends_with(" --x"));
    }

    #[test]
    fn a_second_crash_within_two_minutes_asks_instead_of_restarting() {
        assert!(crash_restart_allowed(1_000_000, 0)); // the first one
        assert!(crash_restart_allowed(1_000_000, 1_000_000 - 120_001));
        assert!(!crash_restart_allowed(1_000_000, 1_000_000 - 60_000));
    }
    use serde_json::json;

    #[test]
    fn quick_replies_are_the_users_own_or_the_languages_three() {
        let defaults = ["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(quick_list(&json!([]), &defaults), vec!["a", "b", "c"]);
        assert_eq!(quick_list(&json!(null), &defaults), vec!["a", "b", "c"]);
        assert_eq!(quick_list(&json!(["ไปละ", "ok"]), &defaults), vec!["ไปละ", "ok"]);
        assert!(quick_replies_ok(&json!(["เดี๋ยวตอบนะ", "ok"])));
        assert!(quick_replies_ok(&json!([])));
        assert!(!quick_replies_ok(&json!(["a", "b", "c", "d"]))); // at most three
        assert!(!quick_replies_ok(&json!(["  "])));
        assert!(!quick_replies_ok(&json!(["x".repeat(61)])));
        assert!(!quick_replies_ok(&json!("ok")));
    }

    #[test]
    fn important_people_are_checked_before_they_are_kept() {
        assert!(vips_ok(&json!([{ "app": "instagram", "name": "Nok" }])));
        assert!(vips_ok(&json!([])));
        assert!(!vips_ok(&json!([{ "app": "myspace", "name": "Tom" }])));
        assert!(!vips_ok(&json!([{ "app": "instagram", "name": " " }])));
        assert!(!vips_ok(&json!([{ "app": "instagram" }])));
        assert!(!vips_ok(&json!((0..51).map(|i| json!({ "app": "x", "name": format!("p{i}") })).collect::<Vec<_>>())));
    }

    #[test]
    fn a_folder_is_the_same_however_it_is_written() {
        let tmp = std::env::temp_dir();
        let shouted = PathBuf::from(tmp.to_string_lossy().to_uppercase().replace('\\', "/") + "/");
        assert!(same_folder(&tmp, &shouted));
        assert!(same_folder(Path::new("."), &std::env::current_dir().unwrap()));
        assert!(!same_folder(&tmp, &tmp.join("chatdock-other")));
    }

    #[test]
    fn the_self_test_never_gets_chatdocks_own_data_folder() {
        let base = std::env::temp_dir().join("chatdock-appdata-test");
        let own = ["ChatDock", "ChatDock-dev", "ChatDockUpdTest"].map(|n| base.join(n));
        assert_eq!(test_folder(Some(base.join("ChatDock")), &own), None);
        let written_otherwise = base.join("chatdock-dev").to_string_lossy().replace('\\', "/") + "/";
        assert_eq!(test_folder(Some(PathBuf::from(written_otherwise)), &own), None);
        assert_eq!(test_folder(Some(PathBuf::new()), &own), None); // "--profile="
        assert_eq!(test_folder(None, &own), None);
        let test_dir = base.join("selftest-profile");
        assert_eq!(test_folder(Some(test_dir.clone()), &own), Some(test_dir));
    }

    // seen_after(seen, site, in_view, counted)

    #[test]
    fn on_screen_everything_counted_is_seen() {
        assert_eq!(seen_after(0, 3, true, true), 3);
        assert_eq!(seen_after(5, 2, true, false), 2);
    }

    #[test]
    fn watched_all_along_seen_follows_the_count_down() {
        assert_eq!(seen_after(5, 1, false, true), 1); // read elsewhere, e.g. on the phone
        assert_eq!(seen_after(5, 6, false, true), 5); // one new message
        assert_eq!(seen_after(3, 0, false, true), 0); // a zero that stuck
    }

    #[test]
    fn a_page_without_a_number_yet_keeps_what_was_seen() {
        // a reload or a wake: the title has no "(N)" while the page loads
        assert_eq!(seen_after(3, 0, false, false), 3);
        assert_eq!(seen_after(3, 0, true, false), 3);
    }

    #[test]
    fn a_new_page_with_the_same_or_a_higher_number_keeps_what_was_seen() {
        assert_eq!(seen_after(5, 5, false, false), 5); // the likes and follows seen before a restart
        assert_eq!(seen_after(5, 7, false, false), 5); // and two new messages
    }

    #[test]
    fn a_new_page_with_a_lower_number_shows_all_of_it() {
        // it went down while ChatDock wasn't watching (closed, the app asleep or off), then new
        // messages came: they can't be told apart from the old ones, so none of them is hidden
        assert_eq!(seen_after(5, 2, false, false), 0);
    }

    // count_blink(drop, back to, now)

    #[test]
    fn a_number_back_as_high_and_soon_is_a_blink() {
        // Facebook, 10-05 11:51: "(10)" gone 3.8 s (its zero trusted after 3 s), back as "(10)" 0.8 s
        // after that; 9 of them had been seen
        let drop = CountDrop { site: 10, seen: 9, unread: 1, at: 1_000 };
        assert!(count_blink(&drop, 10, 1_800));
        assert!(count_blink(&drop, 12, 9_000)); // and two new ones meanwhile
    }

    #[test]
    fn a_lower_number_or_a_late_one_is_not() {
        let drop = CountDrop { site: 10, seen: 9, unread: 1, at: 1_000 };
        assert!(!count_blink(&drop, 1, 1_800)); // read elsewhere, then one new message
        assert!(!count_blink(&drop, 10, 1_000 + 15_000)); // back 15 s later: maybe a reply after reading
    }
}
