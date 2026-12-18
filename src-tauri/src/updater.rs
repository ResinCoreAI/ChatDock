//! Updates from the project's GitHub Releases (tauri-plugin-updater; every installer is signed with
//! ChatDock's key and checked before it runs). Checks quietly 20 s after start and every 6 hours,
//! can fetch the installer in the background, and installs only when the user presses the button:
//! the "Updating ChatDock" window, then the installer's own progress window (passive mode), and
//! ChatDock starts again by itself with a "What's new" window ("now on Version 1.x ✓").
//! CHATDOCK_UPDATE_FEED=http://127.0.0.1:8765/latest.json (an address on this PC; development builds
//! and the ChatDockUpdTest copy only) points it at a test feed.

use std::{io::Write, path::PathBuf, sync::Mutex, time::Duration};

use serde_json::{json, Value};
use tauri::{WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::{
    core::{later, timer, Args, Core, PanelState, Win},
    i18n, log, rt,
    win32::{self, Rect},
};

const RECHECK_MS: u64 = 6 * 60 * 60 * 1000;
/// A check and a download that haven't finished by then have failed: a feed that stops answering
/// would otherwise hold updates up until ChatDock restarts.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The installer is a few MB, and a download is kept in memory: far past that, it isn't one.
const DOWNLOAD_MAX: u64 = 256 * 1024 * 1024;
/// The watchdog's margin over those limits (for a stall the requests' own timeouts don't cover).
const WATCHDOG_EXTRA_MS: u64 = 15_000;
const SHOW_MS: u64 = 1800;
/// the What's new window's width, CSS px (its card is 448 px wide, the rest is room for the shadow)
const NEWS_WIDTH: f64 = 480.0;

static PENDING: Mutex<Option<(Update, Option<Vec<u8>>)>> = Mutex::new(None);

/// The "What's new" window after an update.
#[derive(Default)]
pub struct WhatsNew {
    pub win: Option<Win>,
    /// being made (off the main thread)
    building: bool,
    /// the last other window in front: it gets the keyboard back when What's new closes
    fg_before: isize,
    watch: u64,
    /// opened from Settings ("See what's new"), not after an update
    pub manual: bool,
    /// it explains game mode (just switched on) instead
    pub intro: bool,
    /// self-test: put it off screen
    pub offscreen: bool,
}

/// While What's new is up: remember the last other window in front (the game, a browser), which
/// gets the keyboard back when the user has clicked What's new and closes it.
fn whats_new_watch(c: &mut Core) {
    rt::cancel(c.whatsnew.watch);
    c.whatsnew.watch = 0;
    let Some(w) = c.whatsnew.win.as_ref() else { return };
    let fg = win32::foreground_window();
    if fg != 0 && fg != w.hwnd && !c.is_ours(fg) {
        c.whatsnew.fg_before = fg;
    }
    c.whatsnew.watch = timer(250, whats_new_watch);
}

/// One of ChatDock's own small windows (update, What's new, monitor numbers): hidden and off screen until its page
/// has said it is ready. Made off the main thread: building a window waits for the main thread.
/// `focused`: whether it may take the keyboard (else its page doesn't grab it as it loads).
pub(crate) fn own_window(
    label: String,
    page: &'static str,
    size: (f64, f64),
    focused: bool,
    args: Args,
    then: impl FnOnce(&mut Core, Result<Win, String>) + Send + 'static,
) {
    std::thread::spawn(move || {
        let built = WebviewWindowBuilder::new(rt::app(), label.clone(), WebviewUrl::App(page.into()))
            .title("ChatDock")
            .visible(false)
            .decorations(false)
            .resizable(false)
            .skip_taskbar(true)
            .always_on_top(true)
            .shadow(false)
            .transparent(true)
            .focused(focused)
            .data_directory(args.webview_dir())
            .additional_browser_args(&args.browser_args())
            .inner_size(size.0, size.1)
            .position(-30000.0, -30000.0)
            .build();
        match built {
            Ok(w) => {
                let hwnd = w.hwnd().map(|h| h.0 as isize).unwrap_or(0);
                win32::set_tool_window(hwnd);
                crate::panel::lock_down_page(&w, args.dev_tools());
                later(move |c| {
                    win32::set_capture_excluded(hwnd, c.settings.bool("hideFromCapture"));
                    then(c, Ok(Win { w, hwnd }))
                });
            }
            Err(err) => {
                let err = format!("{label} window: {err}");
                later(move |c| then(c, Err(err)));
            }
        }
    });
}

#[derive(Default)]
pub struct UpdState {
    pub status: &'static str,
    pub version: String,
    pub percent: u32,
    pub error: String,
    pub checked_at: i64,
    pub notes: String,
    pub enabled: bool,
    first: u64,
    recheck: u64,
    /// the current check or download (a late answer from an earlier one is ignored)
    attempt: u64,
    task: Option<tauri::async_runtime::JoinHandle<()>>,
}

/// How long a check and a download may take and how big a download may get (a self-test waits less).
fn limits(selftest: bool) -> (Duration, Duration, u64) {
    if selftest {
        (Duration::from_secs(3), Duration::from_secs(4), 4 * 1024 * 1024)
    } else {
        (CHECK_TIMEOUT, DOWNLOAD_TIMEOUT, DOWNLOAD_MAX)
    }
}

/// Start the downloaded installer the way Tauri's updater would (progress bar only, restart
/// ChatDock after), but check that it really started before ChatDock quits.
fn launch_installer(version: &str, bytes: &[u8]) -> Result<(), String> {
    use windows::{
        core::{HSTRING, PCWSTR},
        Win32::{
            Foundation::CloseHandle,
            UI::{
                Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW},
                WindowsAndMessaging::SW_SHOWNORMAL,
            },
        },
    };
    let (file, lock) = stage_installer(version, bytes)?;
    let mut params = String::from("/P /R /UPDATE");
    let keep: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with("--selftest") && a != "--keep").collect();
    if !keep.is_empty() {
        params.push_str(" /ARGS");
        for a in keep {
            params.push(' ');
            params.push_str(&if a.contains(' ') { format!("\"{a}\"") } else { a });
        }
    }
    let (verb, path, params) = (HSTRING::from("open"), HSTRING::from(file.as_os_str()), HSTRING::from(params.as_str()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(path.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| format!("the installer did not start: {e}"))?;
        if !info.hProcess.is_invalid() {
            let _ = CloseHandle(info.hProcess);
        }
    }
    drop(lock); // (it runs: Windows has it open itself)
    log!("updater: installer started ({})", file.display());
    Ok(())
}

/// The installer on disk where only ChatDock put it: a new folder with a random name (made here,
/// so not one someone prepared in a temp folder others can write to), the file made new, and kept
/// open until it runs so nothing can change or swap it meanwhile (reading it stays allowed: Windows
/// reads it to start it).
pub(crate) fn stage_installer(version: &str, bytes: &[u8]) -> Result<(PathBuf, std::fs::File), String> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    if !bytes.starts_with(b"MZ") {
        return Err("the download is not an installer".into());
    }
    let mut why = String::new();
    for _ in 0..4 {
        let dir = std::env::temp_dir().join(format!("ChatDock-update-{}", random_hex()));
        if let Err(e) = std::fs::create_dir(&dir) {
            why = e.to_string(); // (there already: another name)
            continue;
        }
        let _ = std::fs::write(dir.join(".chatdock-installer"), ""); // (ours: migrate.rs clears it later)
        let file = dir.join(format!("ChatDock_{version}_x64-setup.exe"));
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(&file).map_err(|e| e.to_string())?;
        out.write_all(bytes).map_err(|e| e.to_string())?;
        drop(out);
        let lock = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&file).map_err(|e| e.to_string())?;
        return Ok((file, lock));
    }
    Err(format!("no folder for the installer ({why})"))
}

fn random_hex() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher(); // (seeded by Windows)
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    format!("{:016x}", h.finish())
}

/// D60: the feed's version and address aren't signed, only the installer, with the name it was
/// signed as in minisign's trusted comment ("file:ChatDock_1.7.2_x64-setup.exe", covered by the
/// signature too). That name must carry the version offered: else a feed could offer "9.9.9" and
/// hand over an older signed installer (a downgrade to a version with known holes).
pub(crate) fn signed_for(signature: &str, version: &str) -> bool {
    let Some(text) = base64_decode(signature).and_then(|b| String::from_utf8(b).ok()) else { return false };
    let Some(comment) = text.lines().find_map(|l| l.strip_prefix("trusted comment: ")) else { return false };
    let Some(file) = comment.split('\t').find_map(|f| f.strip_prefix("file:")) else { return false };
    !version.is_empty() && file.to_ascii_lowercase().ends_with(".exe") && file.split('_').any(|part| part == version)
}

/// Standard base64 (the feed's signatures); None when it isn't.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.trim().bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Update errors as the settings screen understands them: no connection shows its translated
/// "can't reach GitHub" text (it looks for "net::ERR_"); the full reason goes to the log.
fn describe(err: &tauri_plugin_updater::Error) -> String {
    use std::error::Error as _;
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(e) = source {
        text.push_str(": ");
        text.push_str(&e.to_string());
        source = e.source();
    }
    if let tauri_plugin_updater::Error::Reqwest(e) = err {
        if e.is_connect() || e.is_timeout() || e.is_request() || e.is_body() {
            return format!("net::ERR_INTERNET_DISCONNECTED ({text})");
        }
    }
    text
}

/// A local test feed (development builds and the ChatDockUpdTest copy only: a real copy takes its
/// updates from GitHub, whatever is set): the folder (like the Electron builds took it) or its
/// latest.json.
pub(crate) fn test_feed() -> Option<String> {
    if !cfg!(debug_assertions) && !crate::core::test_product() {
        return None;
    }
    local_feed(&std::env::var("CHATDOCK_UPDATE_FEED").ok()?)
}

/// The feed's address if it is on this PC, read as an address: "http://127.0.0.1:1@example.com/"
/// is example.com (the text only starts like this PC).
fn local_feed(feed: &str) -> Option<String> {
    let u = tauri::Url::parse(feed).ok()?;
    if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some() || !crate::apps::is_this_pc(feed) {
        return None;
    }
    let feed = u.to_string();
    Some(if u.path().ends_with(".json") { feed } else { format!("{}/latest.json", feed.trim_end_matches('/')) })
}

fn auto_install() -> bool {
    test_feed().is_some() && std::env::var("CHATDOCK_UPDATE_AUTOINSTALL").as_deref() == Ok("1")
}

/// 1.9: the example scenes (What's new, game mode's explainer) are always in English; the window's
/// title and list stay in the user's language.
fn en(key: &str) -> String {
    i18n::t("en", key, &[])
}
fn en_v(key: &str, vars: &[(&str, String)]) -> String {
    i18n::t("en", key, vars)
}
fn en_build(version: &str) -> String {
    i18n::build_name("en", version)
}

impl Core {
    pub fn init_updater(&mut self) {
        // development builds and the test copy only ever look at a local test feed
        self.upd.enabled = (!cfg!(debug_assertions) && !crate::core::test_product()) || test_feed().is_some();
        self.upd.status = if self.upd.enabled { "idle" } else { "dev" };
        self.schedule_update_checks();
    }

    pub fn schedule_update_checks(&mut self) {
        rt::cancel(self.upd.first);
        rt::cancel(self.upd.recheck);
        self.upd.first = 0;
        self.upd.recheck = 0;
        if !self.upd.enabled || !self.settings.bool("updateAutoCheck") {
            return;
        }
        // the first check once the chats have loaded, then every few hours (scheduling anew checks
        // 20 s later: not twice)
        self.upd.first = timer(20_000, |c| c.check_update());
        self.upd.recheck = timer(RECHECK_MS, |c| c.schedule_update_checks());
    }

    pub fn update_state_json(&self) -> Value {
        json!({
            "status": self.upd.status,
            "version": self.upd.version,
            "percent": self.upd.percent,
            "error": self.upd.error,
            "checkedAt": self.upd.checked_at,
            "notes": self.upd.notes,
            "current": rt::version(),
            "enabled": self.upd.enabled,
        })
    }

    fn set_update(&mut self, status: &'static str) {
        self.upd.status = status;
        self.broadcast_state();
    }

    pub fn check_update(&mut self) {
        if !self.upd.enabled || ["checking", "downloading", "ready", "installing"].contains(&self.upd.status) {
            return;
        }
        self.upd.error.clear();
        self.set_update("checking");
        let attempt = self.next_update_attempt();
        let (limit, _, _) = limits(self.args.selftest);
        timer(limit.as_millis() as u64 + WATCHDOG_EXTRA_MS, move |c| c.update_stuck(attempt, "checking"));
        let task = tauri::async_runtime::spawn(async move {
            let result: Result<Option<Update>, String> = async {
                let mut b = rt::app().updater_builder().timeout(limit);
                if let Some(feed) = test_feed() {
                    let url = tauri::Url::parse(&feed).map_err(|e| e.to_string())?;
                    b = b.endpoints(vec![url]).map_err(|e| e.to_string())?;
                }
                b.build().map_err(|e| e.to_string())?.check().await.map_err(|e| describe(&e))
            }
            .await;
            match result {
                Ok(Some(update)) => {
                    let version = update.version.clone();
                    let notes = update.body.clone().unwrap_or_default();
                    let signature = update.signature.clone();
                    *PENDING.lock().unwrap() = Some((update, None));
                    later(move |c| {
                        if c.update_current(attempt, "checking") {
                            c.update_found(version, notes, &signature);
                        }
                    });
                }
                Ok(None) => later(move |c| {
                    if c.update_current(attempt, "checking") {
                        c.upd.checked_at = rt::epoch_ms();
                        c.upd.version.clear();
                        log!("updater: on the latest version");
                        c.set_update("latest");
                    }
                }),
                Err(err) => later(move |c| {
                    if c.update_current(attempt, "checking") {
                        c.update_error(&err);
                    }
                }),
            }
        });
        self.upd.task = Some(task);
    }

    pub(crate) fn next_update_attempt(&mut self) -> u64 {
        self.upd.attempt += 1;
        self.upd.attempt
    }

    /// Still the check or download under way, in that state (not one the watchdog ended)?
    fn update_current(&self, attempt: u64, status: &str) -> bool {
        self.upd.attempt == attempt && self.upd.status == status
    }

    fn update_error(&mut self, err: &str) {
        log!("updater error: {err}");
        self.upd.error = crate::core::clean_text(err, 300);
        self.set_update("error");
    }

    /// The watchdog: a check or download still going past its time is stopped and said as an
    /// error, so the next check (or "Check now") can run.
    pub(crate) fn update_stuck(&mut self, attempt: u64, status: &'static str) {
        if !self.update_current(attempt, status) {
            return;
        }
        if let Some(task) = self.upd.task.take() {
            task.abort();
        }
        self.update_error(&format!("net::ERR_TIMED_OUT (the {status} took too long)"));
    }

    fn update_too_big(&mut self, attempt: u64) {
        if !self.update_current(attempt, "downloading") {
            return;
        }
        if let Some(task) = self.upd.task.take() {
            task.abort();
        }
        self.update_error("the download is far bigger than an installer: stopped");
    }

    fn update_found(&mut self, version: String, notes: String, signature: &str) {
        log!("updater: found version {version}");
        // (checked for real when the download is in: its signature covers the name; this only
        // saves downloading one that can't pass)
        if !signed_for(signature, &version) {
            *PENDING.lock().unwrap() = None;
            self.update_error(&format!("the update offered as {version} is signed as another version's installer"));
            return;
        }
        self.upd.version = version;
        self.upd.notes = notes.trim().chars().take(1500).collect();
        self.upd.percent = 0;
        if self.settings.bool("updateAutoDownload") {
            self.set_update("available");
            self.download_update();
        } else {
            self.set_update("available");
            let v = self.upd.version.clone();
            self.announce_update(&v, false);
        }
    }

    pub fn download_update(&mut self) {
        if self.upd.status != "available" {
            return;
        }
        let Some((mut update, _)) = PENDING.lock().unwrap().clone() else { return };
        let (_, limit, max) = limits(self.args.selftest);
        update.timeout = Some(limit);
        self.upd.percent = 0;
        self.set_update("downloading");
        let attempt = self.next_update_attempt();
        timer(limit.as_millis() as u64 + WATCHDOG_EXTRA_MS, move |c| c.update_stuck(attempt, "downloading"));
        let task = tauri::async_runtime::spawn(async move {
            let mut got: u64 = 0;
            let mut last = 0u32;
            let mut too_big = false;
            let result = update
                .download(
                    |chunk, total| {
                        got += chunk as u64;
                        if got > max && !too_big {
                            too_big = true;
                            later(move |c| c.update_too_big(attempt));
                        }
                        if let Some(total) = total.filter(|t| *t > 0) {
                            let pct = ((got * 100) / total).min(100) as u32;
                            if pct >= last + 5 {
                                last = pct;
                                later(move |c| {
                                    c.upd.percent = pct;
                                    c.broadcast_state();
                                });
                            }
                        }
                    },
                    || {},
                )
                .await;
            match result {
                // the signature checked out, and with it the name it was made for: this version's
                // installer, not an older one offered as this version
                Ok(_) if !signed_for(&update.signature, &update.version) => {
                    let why = format!("the installer offered as {} is signed as another version's", update.version);
                    later(move |c| {
                        if c.update_current(attempt, "downloading") {
                            c.update_error(&why);
                        }
                    });
                }
                Ok(bytes) => {
                    if let Some(p) = PENDING.lock().unwrap().as_mut() {
                        p.1 = Some(bytes);
                    }
                    later(move |c| {
                        if c.update_current(attempt, "downloading") {
                            c.update_ready();
                        }
                    });
                }
                Err(err) => {
                    let err = describe(&err);
                    later(move |c| {
                        if c.update_current(attempt, "downloading") {
                            c.update_error(&err);
                        }
                    });
                }
            }
        });
        self.upd.task = Some(task);
    }

    fn update_ready(&mut self) {
        log!("updater: version {} has been downloaded", self.upd.version);
        self.upd.percent = 100;
        self.upd.checked_at = rt::epoch_ms();
        self.set_update("ready");
        let v = self.upd.version.clone();
        self.announce_update(&v, true);
        if auto_install() {
            timer(1500, |c| c.install_update()); // update test with a local feed: no button press
        }
    }

    /// A new version is downloaded (or found, when downloading is left to the user): one pop-up per
    /// version. The update button in the panel header stays until it is installed.
    pub fn announce_update(&mut self, version: &str, ready: bool) {
        if version.is_empty() || self.update_announced == version {
            return;
        }
        if self.game_holds() {
            // not over the game (game mode): again in a minute; the header's button is there meanwhile
            let v = version.to_string();
            timer(60_000, move |c| {
                if c.upd.version == v && matches!(c.upd.status, "ready" | "available") {
                    let ready = c.upd.status == "ready";
                    c.announce_update(&v, ready);
                }
            });
            return;
        }
        self.update_announced = version.to_string();
        self.broadcast_state();
        if !self.popup_allowed(None) {
            return;
        }
        let name = self.build_name(version);
        let item = crate::toasts::Item::new_own(
            "chatdock",
            "ChatDock",
            "logo",
            "#8b5cf6",
            self.t("toast.update"),
            self.tv(if ready { "toast.updReadyTitle" } else { "toast.updAvailTitle" }, &[("version", name)]),
            self.t(if ready { "toast.updReadyBody" } else { "toast.updAvailBody" }),
            self.t("toast.updHint"),
            "chatdock:update",
            "update",
        );
        let mut item = item;
        item.chime = self.settings.bool("popupSound");
        self.toasts_push(item);
    }

    /// Show the "Updating" window, then hand over to the installer (it shows its own progress and
    /// starts the new version when it is done).
    pub fn install_update(&mut self) {
        if self.upd.status != "ready" {
            return;
        }
        let version = self.upd.version.clone();
        log!("installing update {version}");
        self.set_update("installing");
        // Remembered so the new version can say "updated" and show what's new when it starts.
        let notes = self.upd.notes.clone();
        self.set_setting("pendingUpdate", json!({ "from": rt::version(), "to": version, "notes": notes }));
        self.settings.flush();
        self.toasts_dismiss_all();
        self.hide_tab(true);
        if self.panel_state != PanelState::Hidden {
            self.close_panel(false, "update");
        }
        self.show_update_window(&version);
        timer(SHOW_MS + 200, |c| c.run_installer());
    }

    fn run_installer(&mut self) {
        self.quitting = true;
        self.settings.flush();
        crate::tray::set_shown(false); // no dead icon left behind in the tray
        log!("updater: starting the installer");
        let version = self.upd.version.clone();
        std::thread::spawn(move || {
            let pending = PENDING.lock().unwrap().take();
            let result = match pending {
                // the download's signature was checked when it arrived (Update::download)
                Some((_, Some(bytes))) => launch_installer(&version, &bytes),
                _ => Err("nothing downloaded".into()),
            };
            match result {
                Ok(()) => later(|c| c.quit()), // the installer runs: step aside (it restarts ChatDock)
                Err(err) => later(move |c| c.install_failed(&err)),
            }
        });
        // Normally ChatDock has quit long before this. If not, something is stuck.
        timer(20_000, |c| c.install_failed("still running"));
    }

    pub(crate) fn install_failed(&mut self, why: &str) {
        if self.upd.status != "installing" {
            return;
        }
        log!("update install did not start: {why}");
        self.quitting = false; // (the edge's watch kept looking while quitting: it carries on)
        crate::tray::set_shown(true);
        self.set_setting("pendingUpdate", Value::Null);
        if let Some(w) = self.update_win.take() {
            let _ = w.w.destroy();
        }
        self.upd.error = crate::core::clean_text(why, 300);
        self.set_update("error");
    }

    /// "Updating ChatDock" window, shown for a moment before ChatDock quits for the installer.
    pub fn show_update_window(&mut self, version: &str) {
        let to = version.to_string();
        self.ready.remove("update");
        own_window("update".into(), "update.html", (452.0, 196.0), true, self.args.clone(), move |c, made| match made {
            Ok(w) if c.upd.status != "installing" => {
                let _ = w.w.destroy(); // made after the install already failed: it would stay up for good
            }
            Ok(w) => {
                c.update_win = Some(w);
                c.pending_update_to = to;
                if c.ready.contains("update") {
                    c.update_window_ready(); // its page was quicker
                }
            }
            Err(err) => log!("{err}"),
        });
    }

    /// The update window's page is ready: fill it in and show it in the middle of the screen.
    pub fn update_window_ready(&mut self) {
        let Some(w) = self.update_win.clone() else { return };
        let d = self.target_display();
        let (width, height) = ((452.0 * d.ui).round() as i32, (196.0 * d.ui).round() as i32);
        win32::set_bounds(
            w.hwnd,
            Rect { x: d.work.x + (d.work.w - width) / 2, y: d.work.y + (d.work.h - height) / 2, w: width, h: height },
        );
        let from = self.build_name(&rt::version());
        let to = self.build_name(&self.pending_update_to.clone());
        self.emit("update", "update:show", json!([{ "lang": self.lang, "from": from, "to": to, "ms": SHOW_MS }]));
        win32::show(w.hwnd);
        win32::raise(w.hwnd);
    }

    /// Settings → Updates → "See what's new": the same window, for the version running now.
    pub fn open_whats_new(&mut self) {
        if self.whatsnew.win.is_some() {
            if let Some(w) = self.whatsnew.win.as_ref() {
                win32::raise(w.hwnd);
            }
            return;
        }
        self.whatsnew.manual = true;
        self.show_whats_new_window();
    }

    /// "What's new" after an update (see announce_updated).
    pub fn show_whats_new_window(&mut self) {
        if self.whatsnew.win.is_some() || self.whatsnew.building {
            return;
        }
        self.whatsnew.building = true;
        self.whatsnew.fg_before = 0; // (what was in front the last time doesn't count)
        self.ready.remove("whatsnew");
        own_window("whatsnew".into(), "whatsnew.html", (NEWS_WIDTH, 420.0), false, self.args.clone(), |c, made| {
            c.whatsnew.building = false;
            match made {
                Ok(w) => {
                    c.own_hwnds.push(w.hwnd);
                    c.whatsnew.win = Some(w);
                    if c.ready.contains("whatsnew") {
                        c.whats_new_window_ready(); // its page was quicker
                    }
                }
                Err(err) => log!("{err}"),
            }
        });
    }

    /// Game mode was switched on (or "How it works" in Settings): the same window explains it, with
    /// three little scenes, and "don't show this again" for the next time it is switched on.
    pub fn show_game_mode_intro(&mut self, from_settings: bool) {
        self.whatsnew.intro = true;
        self.whatsnew.manual = from_settings;
        if self.whatsnew.win.is_some() {
            self.whats_new_window_ready(); // over What's new, in the same window
            if let Some(w) = self.whatsnew.win.as_ref() {
                win32::raise(w.hwnd);
            }
            return;
        }
        log!("game mode explained");
        self.show_whats_new_window();
    }

    fn game_mode_intro_texts(&self) -> Value {
        let names = [en("tour.sampleName"), en("gmIntro.n2"), en("gmIntro.n3")];
        let msgs = [en("tour.sampleMsg"), en("gmIntro.m2"), en("gmIntro.m3")];
        let lines = ["gmIntro.l1", "gmIntro.l2", "gmIntro.l3", "gmIntro.l4"].map(|k| self.t(k));
        json!([{
            "kind": "intro",
            "locale": i18n::locale(&self.lang),
            "title": self.t("gmIntro.title"),
            "route": self.t("gmIntro.sub"),
            "demo": {
                "gm": {
                    "title": en("game.title"),
                    "count": en_v("game.count", &[("n", "4".to_string())]),
                    "countLeft": en_v("game.count", &[("n", "2".to_string())]),
                    "names": names,
                    "msgs": msgs,
                    "reply": en("tour.sampleReply"),
                    "where": "Gamers · #general",
                },
            },
            // "gameMode" picks the scenes in the page (whatsnew.js DEMOS)
            "sections": [{ "title": "", "build": "gameMode", "lines": lines }],
            "ok": self.t("wn.ok"),
            "github": "",
            "close": self.t("toast.close"),
            "again": self.t("gmIntro.again"),
        }])
    }

    /// Its page is ready: send it the texts. It measures the card and asks for its size (below).
    pub fn whats_new_window_ready(&mut self) {
        if self.whatsnew.win.is_none() {
            return;
        }
        if self.whatsnew.intro {
            let texts = self.game_mode_intro_texts();
            self.emit("whatsnew", "whatsnew:show", texts);
            return;
        }
        let now = rt::version();
        let sections = self.whats_new_sections();
        // one list, for this very release: "What's new" (the title above names the version)
        let only_now = sections.len() == 1 && sections[0].0 == now;
        // "build" picks the release's animated demos in the page (whatsnew.js DEMOS)
        let sections: Vec<Value> = sections
            .iter()
            .map(|(v, lines)| {
                json!({
                    "title": if only_now { self.t("wn.heading") } else { self.build_name(v) },
                    "build": i18n::build(v).unwrap_or_default(),
                    "lines": lines,
                })
            })
            .collect();
        let manual = self.whatsnew.manual;
        let route = match self.updated_from() {
            Some(from) if !manual && i18n::build(&from).is_some() => format!("{} → {}", self.build_name(&from), self.build_name(&now)),
            _ => String::new(),
        };
        let title = if manual {
            self.tv("upd.notesFor", &[("version", self.build_name(&now))])
        } else {
            self.tv("toast.updatedTitle", &[("version", self.build_name(&now))])
        };
        self.emit(
            "whatsnew",
            "whatsnew:show",
            json!([{
                "locale": i18n::locale(&self.lang),
                "title": title,
                "route": route,
                "demo": {
                    "voice": en("dc.voice"),
                    "popups": en("dc.popups"),
                    "muted": en("dc.muted"),
                    "unmuted": en("dc.unmuted"),
                    "keepAwake": en("dc.keepAwake"),
                    "gameTitle": en("game.title"),
                    "gameCount": en_v("game.count", &[("n", "3".to_string())]),
                    // 1.8's scenes: the same sample people as game mode's explainer
                    "gm": {
                        "names": [en("tour.sampleName"), en("gmIntro.n2"), en("gmIntro.n3")],
                        "msgs": [en("tour.sampleMsg"), en("gmIntro.m2"), en("gmIntro.m3")],
                        "reply": en("tour.sampleReply"),
                    },
                    "quick": [en("quick.later"), en("quick.gaming"), en("quick.ok")],
                    "vipLabel": en("toast.vip"),
                    "talk": en("ptt.title"),
                    // 1.9's scenes
                    "v19": {
                        "from": en_build("1.8.3"),
                        "to": en_build("1.9.0"),
                        "ram": en("apps.ramInUse"),
                        "sleeping": en("app.sleepingShort"),
                        "mini": en("menu.mini"),
                        "seeThrough": en("mini.opacity"),
                        "profiles": [en("profile.normal"), en("profile.gaming"), en("profile.working"), en("profile.sleeping")],
                        "quietHours": en("set.quietHours"),
                        "addApp": en("set.addApp"),
                        "add": en("addApp.add"),
                        "accent": en("set.accent"),
                        "loggedOut": en_v("login.out", &[("name", "Instagram".to_string())]),
                        "why": en("health.title"),
                        "checks": [
                            en("health.popupsOn"),
                            en("health.dndOff"),
                            en_v("health.appOut", &[("name", "Instagram".to_string())]),
                            en_v("health.appOk", &[("name", "Facebook".to_string())]),
                        ],
                    },
                },
                "sections": sections,
                "ok": self.t("wn.ok"),
                "github": self.t("wn.github"),
                "close": self.t("toast.close"),
            }]),
        );
    }

    /// The page measured its card (CSS px): the window takes that height (at most 85% of the
    /// screen, the list scrolls then), in the middle of the monitor the mouse is on, and shows
    /// without taking the keyboard from whatever is in front.
    pub fn whats_new_size(&mut self, css_height: f64) {
        let Some(w) = self.whatsnew.win.clone() else { return };
        let shown = win32::is_visible(w.hwnd);
        let (x, y) = if shown {
            let r = win32::window_rect(w.hwnd);
            (r.x + r.w / 2, r.y + r.h / 2)
        } else {
            win32::cursor_pos()
        };
        let d = self.display_at(x, y).unwrap_or_else(|| self.target_display());
        let (w_px, h_px) = ((NEWS_WIDTH * d.ui).round() as i32, ((css_height.max(160.0) * d.ui).round() as i32).min(d.work.h * 85 / 100));
        let mut r = Rect { x: d.work.x + (d.work.w - w_px) / 2, y: d.work.y + (d.work.h - h_px) / 2, w: w_px, h: h_px };
        if self.whatsnew.offscreen {
            r.x = -30000;
        }
        win32::set_bounds(w.hwnd, r);
        if !shown {
            win32::show_inactive(w.hwnd);
            win32::raise(w.hwnd);
            log!("what's new shown on {} at {},{} ({} x {})", d.id, r.x, r.y, r.w, r.h);
            whats_new_watch(self);
        }
    }

    /// "Got it", ✕ or Esc; or the GitHub link, which opens the releases page in the browser.
    pub fn close_whats_new(&mut self, releases: bool) {
        let Some(w) = self.whatsnew.win.take() else { return };
        let in_front = win32::foreground_window() == w.hwnd;
        let manual = std::mem::take(&mut self.whatsnew.manual);
        self.whatsnew.intro = false;
        self.own_hwnds.retain(|h| *h != w.hwnd);
        self.ready.remove("whatsnew");
        let _ = w.w.destroy();
        if releases {
            win32::open_url(&format!("{}/releases", crate::core::REPO_URL));
        } else if in_front && manual && self.panel_state.showing() {
            self.focus_panel(); // opened from Settings: back to the chat
        } else if in_front && self.whatsnew.fg_before != 0 {
            win32::restore_foreground(self.whatsnew.fg_before);
        }
        log!("what's new closed{}", if releases { " (releases page)" } else { "" });
    }
}

#[cfg(test)]
mod tests {
    use super::{base64_decode, local_feed, signed_for};

    /// ChatDock 1.7.2's own signature, from its release's latest.json
    const SIGNED_172: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUR3FQNWFVOTMzR1I0cEJLYkJlV1FxUHlYTy9aQmgxSlZUM3hJTXl3R3ZkQWp4ck5FTDBpOFA5M3NmRXdiZXdDVlNDZmxQdmJVdWdPUTZ1N1IzWnl3amxrQ2xUVnlRVWdFPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzkwNjU5MTc1CWZpbGU6Q2hhdERvY2tfMS43LjJfeDY0LXNldHVwLmV4ZQpBb3NHT2ZKaVJlRE9CdkNZSlk1bGllc2t3aXhYRVpQaFV4SjIwSlkyOFNmTVFwMXFYSEtESThuUjJVNXREVXJTUmlDclRxQ2M1NERnbDUzeGdXcktCUT09Cg==";

    #[test]
    fn an_installer_is_signed_for_its_own_version_only() {
        assert!(signed_for(SIGNED_172, "1.7.2"));
        assert!(!signed_for(SIGNED_172, "9.9.9")); // an old installer offered as a new version
        assert!(!signed_for(SIGNED_172, "1.7")); // (a part of it isn't the version)
        assert!(!signed_for(SIGNED_172, ""));
        assert!(!signed_for("not base64!", "1.7.2"));
        assert!(!signed_for("dW50cnVzdGVkIGNvbW1lbnQ6IG5vIHRydXN0ZWQgb25l", "1.7.2"));
        // no trusted comment
    }

    #[test]
    fn base64_as_the_standard_has_it() {
        assert_eq!(base64_decode("aGVsbG8="), Some(b"hello".to_vec()));
        assert_eq!(base64_decode("aGVsbG8gd29ybGQ="), Some(b"hello world".to_vec()));
        assert_eq!(base64_decode("TQ=="), Some(b"M".to_vec()));
        assert_eq!(base64_decode(""), Some(Vec::new()));
        assert_eq!(base64_decode("a b"), None);
    }

    #[test]
    fn a_test_feed_only_on_this_pc() {
        assert_eq!(local_feed("http://127.0.0.1:8765/latest.json").as_deref(), Some("http://127.0.0.1:8765/latest.json"));
        assert_eq!(local_feed("http://localhost:8765").as_deref(), Some("http://localhost:8765/latest.json"));
        assert_eq!(local_feed("http://127.0.0.1:8765/feed/").as_deref(), Some("http://127.0.0.1:8765/feed/latest.json"));
        for elsewhere in [
            "http://127.0.0.1:8765@example.com/latest.json",
            "http://localhost:1@example.com/",
            "http://127.0.0.1.example.com:80/latest.json",
            "https://example.com/?next=http://127.0.0.1:1/",
            "ftp://127.0.0.1/latest.json",
            "file:///C:/feed/latest.json",
        ] {
            assert_eq!(local_feed(elsewhere), None, "{elsewhere}");
        }
    }
}
