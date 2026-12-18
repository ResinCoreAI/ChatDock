//! ChatDock's own message pop-ups: a small always-on-top window in a screen corner that also shows
//! over borderless games (Windows' own toasts are muted while you play). One window holds a stack of
//! cards; it is shown without taking focus, so a game keeps its keyboard and mouse.
//! Game mode (Settings: popupQuietFullscreen): while a game or a video fills the screen the pop-ups
//! wait, and when it's gone one card says who wrote (one waiting pop-up just shows as itself).

use serde_json::{json, Value};

use crate::{
    apps,
    core::{timer, Core},
    inbox::Sent,
    log, rt,
    win32::{self, Display, Rect},
};

const CARD_W: f64 = 360.0;
const PAD: f64 = 16.0; // transparent room around the cards for their shadow (keep in sync with toast.css)
const EDGE: f64 = 12.0; // gap between the cards and the screen edge / the open chat panel
const MAX_QUEUE: usize = 30;
/// Game mode: conversations kept for the card after the game, and how often it looks whether the
/// game is still in front (it has to be gone this long: a quick Alt+Tab back doesn't count).
const MAX_HELD: usize = 20;
const GAME_CHECK_MS: u64 = 1000;
const GAME_GONE_MS: i64 = 1500;
/// rows the card after the game shows (the rest: "and N more")
const SUMMARY_ROWS: usize = 4;

/// People quieted for an hour from their pop-up (1.9): (app, name) -> until (epoch ms). This
/// session only: nothing is saved.
#[derive(Default)]
pub struct Quieted(std::collections::HashMap<(String, String), i64>);

const QUIET_MS: i64 = 60 * 60 * 1000;

impl Quieted {
    pub fn quiet(&mut self, app: &str, name: &str, now: i64) {
        self.0.retain(|_, until| *until > now);
        self.0.insert((app.to_string(), name.to_string()), now + QUIET_MS);
    }
    pub fn is_quiet(&self, app: &str, name: &str, now: i64) -> bool {
        self.0.get(&(app.to_string(), name.to_string())).is_some_and(|until| *until > now)
    }
}

/// A recent pop-up for the tray's "Recent messages" (1.9): who, which app, when, and the
/// conversation a click opens. No message text; this session only.
#[derive(Clone)]
pub struct Recent {
    pub app: String,
    pub who: String,
    pub at: i64,
    pub target: Option<crate::inbox::Latest>,
}

const MAX_RECENT: usize = 30;

/// Keyword alerts (1.9): with words set for an app ("raid, lura", commas between), only a message
/// whose sender or text has one of them pops up. Any case; part of a word counts (Thai has no
/// spaces between words). No words: every message. Checked as it arrives; nothing is kept.
pub fn mentions(words: &str, title: &str, body: &str) -> bool {
    let words: Vec<String> = words.split(',').map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return true;
    }
    let (t, b) = (title.to_lowercase(), body.to_lowercase());
    words.iter().any(|w| t.contains(w) || b.contains(w))
}

/// The pop-up chimes (toast.js plays them): the usual one, per app, and for the important people.
pub const SOUNDS: [&str; 4] = ["soft", "bell", "pop", "drop"];

/// Which chime a pop-up plays: an important person's own (unless "same"), else the app's own, else
/// the usual one. Unknown names fall back.
pub fn chime_sound<'a>(usual: &'a str, app: Option<&'a str>, vip_sound: &'a str, vip: bool) -> &'a str {
    let known = |s: &str| SOUNDS.contains(&s);
    if vip && known(vip_sound) {
        return vip_sound;
    }
    match app {
        Some(a) if known(a) => a,
        _ if known(usual) => usual,
        _ => SOUNDS[0],
    }
}

/// What a site notification (or the unread count) turns into.
pub struct Fields {
    pub title: String,
    pub body: String,
    pub icon: String,
    pub tag: String,
    pub source: u64, // WebView2 notification to click through to (0 = none)
    /// the small line after the app's name ("Server · #channel"); "" = "just messaged"
    pub meta: String,
    /// the last line; "" = "Click to open this chat"
    pub hint: String,
    /// the conversation a click opens (read from the app's chat list)
    pub target: Option<crate::inbox::Latest>,
}

/// A pop-up game mode kept for later: one per conversation (the newest of it, and how many came).
#[derive(Clone, Debug)]
pub struct Held {
    pub app: String,
    tag: String,
    who: String,
    text: String,
    icon: String,
    meta: String,
    source: u64,
    target: Option<crate::inbox::Latest>,
    chime: bool,
    pub n: u32,
}

#[derive(Clone)]
pub struct Item {
    key: String,
    pub app_id: String,
    app_name: String,
    icon_name: String,
    accent: String,
    title: String,
    body: String,
    icon: String,
    meta: String,
    hint: String,
    tag: String,
    pub source: u64,
    pub chime: bool,
    /// which chime (SOUNDS)
    pub sound: String,
    pub action: String,
    pub target: Option<crate::inbox::Latest>,
    /// the card after a game: who wrote meanwhile, one row each
    pub rows: Vec<Held>,
    /// from one of the important people (settings vips): shown through game mode, tagged
    pub vip: bool,
    /// its reply box is open or its reply is on its way: it stays (no timing out, not replaced by
    /// a newer message of the same conversation, never pushed out of view)
    busy: bool,
    remaining: i64,
    timer: u64,
    started_at: i64,
}

impl Item {
    #[allow(clippy::too_many_arguments)]
    pub fn new_own(
        app_id: &str,
        app_name: &str,
        icon_name: &str,
        accent: &str,
        meta: String,
        title: String,
        body: String,
        hint: String,
        tag: &str,
        action: &str,
    ) -> Self {
        Item {
            key: String::new(),
            app_id: app_id.into(),
            app_name: app_name.into(),
            icon_name: icon_name.into(),
            accent: accent.into(),
            title,
            body,
            icon: String::new(),
            meta,
            hint,
            tag: tag.into(),
            source: 0,
            chime: false,
            sound: SOUNDS[0].into(),
            action: action.into(),
            target: None,
            rows: Vec::new(),
            vip: false,
            busy: false,
            remaining: 0,
            timer: 0,
            started_at: 0,
        }
    }
}

#[derive(Default)]
pub struct Toasts {
    items: Vec<Item>, // newest first
    content_height: f64,
    hovered: bool,
    fg_before: isize, // window that was in front of the pop-ups (usually the game)
    last_fg: isize,
    watch_timer: u64,
    seq: u64,
    pending_show: bool,
    show_fallback: u64,
    hide_fallback: u64,
    /// "Where the mouse is" (Settings: pop-ups show on): the monitor the mouse was on when the first
    /// of the pop-ups on screen came, so the stack doesn't jump around after it
    pub display: String,
    /// game mode: what waits for the end of the game (newest first), the look at whether it's still
    /// in front, and since when it hasn't been
    pub held: Vec<Held>,
    held_away: bool,
    game_timer: u64,
    game_gone_at: i64,
    /// self-test: a pretend game in front (or not), and the pop-ups shown off screen
    pub test_game: Option<bool>,
    pub offscreen: bool,
    /// the reply box is open on this card: the pop-ups keep the keyboard until it closes
    pub replying: Option<String>,
    reply_timer: u64,
    /// the window that had the keyboard before the reply box took it
    reply_fg: isize,
    /// self-test: the reply box closes after this long untouched (30 s otherwise)
    pub test_idle_ms: Option<u64>,
    /// who wrote lately: (app, name), newest first (note_sender)
    pub recent: Vec<(String, String)>,
    /// people quieted for an hour from their pop-up
    pub quieted: Quieted,
    /// the tray's "Recent messages", newest first
    pub away: Vec<Recent>,
}

pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

impl Core {
    fn lifetime_ms(&self) -> i64 {
        self.settings.i64("popupDuration").max(0) * 1000 // 0 = stays until dismissed
    }

    fn max_visible(&self) -> usize {
        self.settings.i64("popupMax").clamp(1, 5) as usize
    }

    /// A message pop-up for a chat app (in game mode, while a game fills the screen: kept for later).
    pub fn popup(&mut self, id: &str, f: Fields) {
        if apps::get(id).is_none() {
            return;
        }
        // (the game just ended and what waited hasn't come out yet: this comes out with it, in the
        // same card, instead of showing first and being replaced or repeated by it)
        self.note_sender(id, &f.title);
        if self.toasts.quieted.is_quiet(id, &f.title, rt::epoch_ms()) {
            log!("pop-up from a person quieted for an hour: not shown");
            return;
        }
        self.note_recent(id, &f.title, f.target.clone());
        // one of the important people: through game mode at once (not while nothing may show at
        // all: exclusive fullscreen or a presentation)
        let vip = crate::settings::vip_match(self.settings.get("vips"), id, &f.title);
        // keyword alerts: only what mentions a word set for this app (the important people always)
        if !vip && !mentions(self.settings.get("keywords").get(id).and_then(Value::as_str).unwrap_or(""), &f.title, &f.body) {
            log!("pop-up from {id} without any of its words: not shown");
            return;
        }
        if (self.game_holds() || !self.toasts.held.is_empty()) && !(vip && !win32::nothing_may_show()) {
            self.hold_popup(id, f);
            return;
        }
        self.show_popup(id, f);
    }

    /// Who wrote lately (Settings → Important people offers them), this session only, newest first.
    fn note_sender(&mut self, app: &str, name: &str) {
        if name.trim().is_empty() {
            return;
        }
        self.toasts.recent.retain(|(a, n)| !(a == app && n == name));
        self.toasts.recent.insert(0, (app.to_string(), name.to_string()));
        self.toasts.recent.truncate(30);
    }

    /// The tray's "Recent messages": one row per person, newest first.
    fn note_recent(&mut self, app: &str, who: &str, target: Option<crate::inbox::Latest>) {
        if who.trim().is_empty() {
            return;
        }
        self.toasts.away.retain(|r| !(r.app == app && r.who == who));
        // (the conversation without its text: the list keeps who and when only)
        let target = target.map(|mut l| {
            l.text.clear();
            l
        });
        self.toasts.away.insert(0, Recent { app: app.to_string(), who: who.to_string(), at: rt::epoch_ms(), target });
        self.toasts.away.truncate(MAX_RECENT);
        self.update_tray();
    }

    /// "Quiet for 1 hour" on a pop-up: that person's pop-ups stop for an hour (their unread number
    /// still counts), and their cards go.
    fn quiet_person(&mut self, key: &str) {
        let Some(it) = self.toasts.items.iter().find(|x| x.key == key) else { return };
        let (app, name) = (it.app_id.clone(), it.title.clone());
        self.toasts.quieted.quiet(&app, &name, rt::epoch_ms());
        log!("a person quieted for an hour on {app}");
        self.toasts_drop(|x| x.app_id == app && x.title == name && x.rows.is_empty(), |h| h.app == app && h.who == name);
    }

    fn show_popup(&mut self, id: &str, f: Fields) {
        let Some(a) = apps::get(id) else { return };
        let mut item = Item::new_own(
            id,
            a.name,
            a.icon,
            a.colors[a.colors.len() - 1],
            if f.meta.is_empty() { self.t("toast.justMessaged") } else { f.meta },
            f.title,
            f.body,
            if f.hint.is_empty() { self.t("toast.clickToOpen") } else { f.hint },
            &f.tag,
            "",
        );
        item.icon = f.icon;
        item.source = f.source;
        item.target = f.target;
        item.chime = self.settings.bool("popupSound") && self.settings.app_pref(id, "chime");
        item.vip = crate::settings::vip_match(self.settings.get("vips"), id, &item.title);
        item.sound = chime_sound(
            self.settings.str("chimeSound"),
            self.settings.get("appSounds").get(id).and_then(Value::as_str),
            self.settings.str("vipSound"),
            item.vip,
        )
        .to_string();
        self.toasts_push(item);
    }

    /// A pop-up of this app is on screen (its own, or a row of the card after a game) or waiting
    /// for the end of a game.
    pub fn has_popups(&self, id: &str) -> bool {
        self.toasts.held.iter().any(|h| h.app == id)
            || self.toasts.items.iter().any(|it| it.app_id == id || it.rows.iter().any(|h| h.app == id))
    }

    // -----------------------------------------------------------------------------------------
    // Game mode
    // -----------------------------------------------------------------------------------------
    /// Game mode is on and a game (or a video) fills the screen, or nobody can see the screen (the PC
    /// is locked, a screen saver runs): pop-ups wait.
    pub fn game_holds(&self) -> bool {
        self.settings.bool("popupQuietFullscreen") && self.toasts.test_game.unwrap_or_else(|| win32::game_in_front() || win32::away())
    }

    fn hold_popup(&mut self, id: &str, f: Fields) {
        if self.toasts.held.is_empty() {
            // what the card afterwards says: while playing, or while away
            self.toasts.held_away = self.toasts.test_game.is_none() && win32::away() && !win32::game_in_front();
        }
        let tag = if f.tag.is_empty() { format!("{id}:{}", f.title) } else { f.tag };
        let n = match self.toasts.held.iter().position(|h| h.tag == tag) {
            Some(i) => self.toasts.held.remove(i).n + 1,
            None => 1,
        };
        let chime = self.settings.bool("popupSound") && self.settings.app_pref(id, "chime");
        let held = Held {
            app: id.into(),
            tag,
            who: f.title,
            text: f.body,
            icon: f.icon,
            meta: f.meta,
            source: f.source,
            target: f.target,
            chime,
            n,
        };
        self.toasts.held.insert(0, held);
        self.toasts.held.truncate(MAX_HELD);
        log!("game mode: a pop-up from {id} waits ({} waiting)", self.toasts.held.len());
        if self.toasts.game_timer == 0 {
            self.toasts.game_gone_at = 0;
            self.toasts.game_timer = timer(GAME_CHECK_MS, |c| c.game_tick());
        }
    }

    /// While pop-ups wait: is the game still in front? Gone a moment (not a quick look elsewhere and
    /// back), or game mode switched off: they come.
    fn game_tick(&mut self) {
        self.toasts.game_timer = 0;
        if self.toasts.held.is_empty() {
            return;
        }
        if self.game_holds() {
            self.toasts.game_gone_at = 0;
        } else {
            let now = rt::epoch_ms();
            if self.toasts.game_gone_at == 0 {
                self.toasts.game_gone_at = now;
            } else if now - self.toasts.game_gone_at >= GAME_GONE_MS {
                self.release_held();
                return;
            }
        }
        self.toasts.game_timer = timer(GAME_CHECK_MS, |c| c.game_tick());
    }

    /// After the game: what waited and is still news, in one card (a single one shows as itself).
    fn release_held(&mut self) {
        let held = std::mem::take(&mut self.toasts.held);
        let mut rows: Vec<Held> = held.into_iter().filter(|h| self.still_news(h)).collect();
        log!("game mode: the game is gone, {} conversations waited", rows.len());
        for h in rows.iter_mut().filter(|h| h.tag.ends_with(":count")) {
            h.n = self.counts.get(&h.app).copied().unwrap_or(h.n).max(1); // an unread number: as it is now
        }
        if rows.is_empty() {
            return;
        }
        // the card of an earlier game still up: its rows come along (the newer of a conversation
        // wins), and the new card takes its place
        let earlier = self.toasts.items.iter().find(|it| it.action == "game").map(|it| it.rows.clone());
        if let Some(old) = &earlier {
            let more: Vec<Held> = old.iter().filter(|o| !rows.iter().any(|h| h.tag == o.tag)).cloned().collect();
            rows.extend(more);
        }
        if rows.len() == 1 && earlier.is_none() {
            let h = rows.remove(0);
            if h.tag.ends_with(":count") {
                self.count_popup(&h.app, h.target); // an unread number: said as it is now
                return;
            }
            let meta = if h.meta.is_empty() && h.n > 1 { self.tv("toast.unread", &[("n", h.n.to_string())]) } else { h.meta };
            let fields = Fields {
                title: h.who,
                body: h.text,
                icon: h.icon,
                tag: h.tag,
                source: h.source,
                meta,
                hint: String::new(),
                target: h.target,
            };
            self.show_popup(&h.app, fields);
            return;
        }
        let total: u32 = rows.iter().map(|h| h.n).sum();
        let mut item = Item::new_own(
            "chatdock",
            "ChatDock",
            "logo",
            "#8b5cf6",
            self.tv("game.count", &[("n", total.to_string())]),
            self.t(if self.toasts.held_away { "game.titleAway" } else { "game.title" }),
            String::new(),
            String::new(),
            "chatdock:game",
            "game",
        );
        item.chime = rows.iter().any(|h| h.chime);
        item.rows = rows;
        self.toasts_push(item);
        // more to read than one message: it stays longer
        if let Some(it) = self.toasts.items.first_mut().filter(|it| it.action == "game" && it.remaining > 0) {
            it.remaining = (it.remaining * 2).max(15_000);
            if !self.toasts.hovered && self.ready.contains("toasts") {
                self.toast_start(0);
            }
        }
    }

    /// A pop-up that waited is still news: its app may still pop up, its chat isn't on screen, and
    /// (an unread number's) something is still unread.
    fn still_news(&self, h: &Held) -> bool {
        self.popup_allowed(Some(&h.app))
            && !self.app_on_screen(&h.app)
            && (!h.tag.ends_with(":count") || self.counts.get(&h.app).copied().unwrap_or(0) > 0)
    }

    /// Pop-ups waiting for the end of the game (the self-test).
    pub fn held_count(&self) -> usize {
        self.toasts.held.len()
    }

    /// ChatDock telling the user something (instead of a tray balloon).
    pub fn notice(&mut self, title: &str, body: &str) {
        let item = Item::new_own(
            "chatdock",
            "ChatDock",
            "logo",
            "#8b5cf6",
            String::new(),
            title.into(),
            body.into(),
            String::new(),
            "chatdock:notice",
            "",
        );
        self.toasts_push(item);
    }

    /// A short word from ChatDock that goes by itself (e.g. "Discord: mic off" after a voice key),
    /// shown even when message pop-ups are off: the user just asked for it.
    pub fn notice_brief(&mut self, title: &str, body: &str, ms: i64) {
        let item = Item::new_own(
            "chatdock",
            "ChatDock",
            "logo",
            "#8b5cf6",
            String::new(),
            title.into(),
            body.into(),
            String::new(),
            "chatdock:brief",
            "",
        );
        self.toasts_push(item);
        if let Some(it) = self.toasts.items.first_mut().filter(|it| it.tag == "chatdock:brief") {
            it.remaining = ms;
        }
        if !self.toasts.hovered {
            self.toast_start(0); // with its own, shorter time
        }
    }

    /// The cards' titles, newest first (the self-test reads them).
    pub(crate) fn toast_titles(&self) -> Vec<String> {
        self.toasts.items.iter().map(|t| t.title.clone()).collect()
    }

    pub fn toasts_push(&mut self, mut item: Item) {
        if !self.toasts_visible() {
            let (x, y) = win32::cursor_pos();
            self.toasts.display = self.display_at(x, y).map(|d| d.id).unwrap_or_default();
        }
        if !item.tag.is_empty() {
            if let Some(same) = self.toasts.items.iter().find(|x| x.tag == item.tag) {
                if same.busy {
                    return; // being answered: that card stays as it is (the reply goes to the same conversation)
                }
                let same = same.key.clone();
                self.toast_remove(&same, false); // an update of the same conversation replaces the old card
            }
        }
        self.toasts.seq += 1;
        item.key = format!("t{}", self.toasts.seq);
        item.remaining = self.lifetime_ms();
        self.toasts.items.insert(0, item);
        while self.toasts.items.len() > MAX_QUEUE {
            if let Some(old) = self.toasts.items.pop() {
                rt::cancel(old.timer);
            }
        }
        // its time runs once the pop-up page can show it (at start it may still be loading)
        if !self.toasts.hovered && self.ready.contains("toasts") {
            self.toast_start(0);
        }
        self.toasts_render(true);
    }

    fn toasts_send(&self, visible: &[Item], more: usize, is_new: bool) {
        let items: Vec<Value> = visible
            .iter()
            .map(|it| {
                // the card after a game: a row per conversation
                let rows: Vec<Value> = it
                    .rows
                    .iter()
                    .take(SUMMARY_ROWS)
                    .map(|h| {
                        let a = apps::get(&h.app);
                        json!({
                            "tag": h.tag, "appId": h.app, "appName": a.map(|a| a.name).unwrap_or(""), "iconName": a.map(|a| a.icon).unwrap_or("logo"),
                            "who": h.who, "text": h.text, "icon": h.icon, "meta": h.meta, "n": h.n,
                        })
                    })
                    .collect();
                let more = it.rows.len().saturating_sub(SUMMARY_ROWS);
                // one-click replies: a card about one conversation of an app that takes replies
                let quick = if it.rows.is_empty() && it.target.is_some() && crate::inbox::can_reply(&it.app_id) { self.quick_replies() } else { vec![] };
                let reply_label = if quick.is_empty() { String::new() } else { self.t("toast.reply") };
                json!({
                    "vip": it.vip,
                    "vipLabel": if it.vip { self.t("toast.vip") } else { String::new() },
                    "star": if it.rows.is_empty() && it.app_id != "chatdock" { self.t(if it.vip { "toast.unstar" } else { "toast.star" }) } else { String::new() },
                    "quiet": if it.rows.is_empty() && it.app_id != "chatdock" { self.t("toast.quiet") } else { String::new() },
                    "quick": quick,
                    "replyLabel": reply_label,
                    "key": it.key, "appId": it.app_id, "appName": it.app_name, "iconName": it.icon_name, "accent": it.accent,
                    "title": it.title, "body": it.body, "icon": it.icon, "meta": it.meta, "hint": it.hint,
                    "rows": rows, "moreRows": more, "moreLabel": self.tv("game.more", &[("n", more.to_string())]),
                })
            })
            .collect();
        let chime = is_new && !self.args.silent && self.toasts.items.first().is_some_and(|it| it.chime);
        let chime_sound = self.toasts.items.first().map(|it| it.sound.clone()).unwrap_or_default();
        self.emit(
            "toasts",
            "toasts",
            json!([{
                "items": items,
                "more": more,
                "labels": { "more": self.tv("toast.more", &[("n", more.to_string())]), "close": self.t("toast.close") },
                "lang": crate::i18n::locale(&self.lang),
                "position": self.settings.str("popupPosition"),
                "shown": win32::is_visible(self.toastwin.hwnd),
                "chime": chime,
                "chimeSound": chime_sound,
                "accent": self.settings.str("accent"),
            }]),
        );
    }

    fn toasts_render(&mut self, is_new: bool) {
        if !self.ready.contains("toasts") {
            return; // the page sends 'ui:ready' and gets everything then
        }
        if self.toasts.items.is_empty() {
            if win32::is_visible(self.toastwin.hwnd) && !self.toasts.pending_show {
                // The last cards slide away first; the page says 'toast:empty' when they are gone.
                self.toasts_send(&[], 0, false);
                rt::cancel(self.toasts.hide_fallback);
                self.toasts.hide_fallback = timer(900, |c| {
                    // (a timer already on its way can't be cancelled: a new card may have come meanwhile)
                    if c.toasts.items.is_empty() {
                        c.toasts_hide();
                    }
                });
            } else {
                self.toasts_hide();
            }
            return;
        }
        rt::cancel(self.toasts.hide_fallback);
        let n = self.max_visible().min(self.toasts.items.len());
        let mut visible: Vec<Item> = self.toasts.items[..n].to_vec();
        if let Some(busy) = self.toasts.items[n..].iter().find(|it| it.busy) {
            visible[n - 1] = busy.clone(); // (the card being answered keeps its place on screen)
        }
        let more = self.toasts.items.len() - n;
        self.toasts_send(&visible, more, is_new);
        if !win32::is_visible(self.toastwin.hwnd) && !self.toasts.pending_show {
            // Wait for the page to report the stack's height, so the window never shows at a wrong size.
            let fg = win32::foreground_window();
            if fg != 0 && fg != self.toastwin.hwnd {
                self.toasts.fg_before = fg;
            }
            self.toasts.pending_show = true;
            rt::cancel(self.toasts.show_fallback);
            self.toasts.show_fallback = timer(150, |c| c.toasts_reveal()); // in case the size report is slow
        } else if win32::is_visible(self.toastwin.hwnd) {
            win32::raise(self.toastwin.hwnd);
        }
    }

    /// The conversation the newest pop-up of `app` opens (the self-test).
    pub(crate) fn toasts_target(&self, app: &str) -> Option<crate::inbox::Latest> {
        self.toasts.items.iter().find(|it| it.app_id == app).and_then(|it| it.target.clone())
    }

    /// Pop-ups whose time hasn't started yet (the self-test).
    pub(crate) fn toasts_unstarted(&self) -> usize {
        self.toasts.items.iter().filter(|it| it.timer == 0).count()
    }

    pub fn toasts_ready(&mut self) {
        // 1.9: a damaged settings.json at start (kept as settings.json.bad): said once
        if crate::settings::STARTED_FROM_BROKEN.swap(false, std::sync::atomic::Ordering::Relaxed) {
            let (title, body) = (self.t("settings.broken"), self.t("settings.brokenBody"));
            self.notice(&title, &body);
        }
        if !self.toasts.items.is_empty() {
            // pop-ups made before the page was ready: their time starts now
            for i in 0..self.toasts.items.len() {
                if self.toasts.items[i].timer == 0 && !self.toasts.hovered {
                    self.toast_start(i);
                }
            }
            self.toasts_render(false);
        }
    }

    fn toasts_reveal(&mut self) {
        rt::cancel(self.toasts.show_fallback);
        if !self.toasts.pending_show {
            return;
        }
        self.toasts.pending_show = false;
        if self.toasts.items.is_empty() {
            return;
        }
        self.toasts_place();
        win32::show_inactive(self.toastwin.hwnd); // never takes focus from the game
        win32::raise(self.toastwin.hwnd);
        self.toasts_watch();
    }

    /// The monitor pop-ups show on (Settings): the chat's (the default), the main one, or the one the
    /// mouse was on when they started.
    pub fn toast_display(&self) -> Display {
        let list = win32::displays();
        match self.settings.str("popupDisplay") {
            "main" => list.iter().find(|d| d.primary).cloned(),
            "mouse" => list.iter().find(|d| d.id == self.toasts.display).cloned(),
            _ => None,
        }
        .unwrap_or_else(|| self.target_display())
    }

    fn toasts_place(&mut self) {
        if self.toasts.items.is_empty() {
            return;
        }
        let d = self.toast_display();
        let s = d.ui;
        let wa = d.work;
        let w = ((CARD_W + PAD * 2.0) * s).round() as i32;
        let content = if self.toasts.content_height > 0.0 { self.toasts.content_height } else { 120.0 };
        let h = ((content.max(60.0)) * s).round().min(wa.h as f64) as i32;
        let pos = self.settings.str("popupPosition").to_string();
        let on_left = pos.ends_with("left");
        let (edge, pad) = ((EDGE * s).round() as i32, (PAD * s).round() as i32);
        // the open chat: pop-ups go beside it, never on top of it
        let panel = if self.panel_state.showing() && d.id == self.target_display().id { Some(self.panel_geometry(&d)) } else { None };
        let x = if on_left {
            let mut x = wa.x + edge - pad;
            if let Some(p) = panel.filter(|p| p.x <= wa.x + 1) {
                x = x.max(p.right() + edge - pad);
            }
            x
        } else {
            let mut right = wa.right() - edge + pad;
            if let Some(p) = panel.filter(|p| p.right() >= wa.right() - 1) {
                right = right.min(p.x - edge + pad);
            }
            right - w
        };
        let y = if pos.starts_with("bottom") { wa.bottom() - edge + pad - h } else { wa.y + edge - pad };
        let x = if self.toasts.offscreen { -30_000 } else { x }; // (the self-test: shown, but not on the screen)
        win32::set_bounds(self.toastwin.hwnd, Rect { x, y, w, h });
    }

    fn toast_start(&mut self, index: usize) {
        let lifetime_zero;
        {
            let Some(it) = self.toasts.items.get_mut(index) else { return };
            rt::cancel(it.timer);
            it.timer = 0;
            it.started_at = rt::epoch_ms();
            lifetime_zero = it.remaining <= 0;
        }
        if lifetime_zero {
            return; // stays until clicked or closed
        }
        let it = &mut self.toasts.items[index];
        let key = it.key.clone();
        it.timer = timer(it.remaining.max(1500) as u64, move |c| {
            if c.toasts.items.iter().any(|x| x.key == key && x.busy) {
                return; // (being answered since: it goes once the reply is done)
            }
            c.toast_remove(&key, true);
        });
    }

    fn set_hovered(&mut self, on: bool) {
        if on == self.toasts.hovered {
            return;
        }
        self.toasts.hovered = on;
        let now = rt::epoch_ms();
        for i in 0..self.toasts.items.len() {
            if on {
                let it = &mut self.toasts.items[i];
                if it.timer != 0 {
                    rt::cancel(it.timer);
                    it.timer = 0;
                    // (its time may be up already, the timer just not run yet: still a card that goes)
                    it.remaining = (it.remaining - (now - it.started_at)).max(1);
                }
            } else {
                let it = &mut self.toasts.items[i];
                if it.busy {
                    continue; // (its time starts again once the reply is done)
                }
                if it.remaining > 0 {
                    it.remaining = it.remaining.max(2500);
                }
                self.toast_start(i);
            }
        }
    }

    fn toast_remove(&mut self, key: &str, rerender: bool) -> Option<Item> {
        let i = self.toasts.items.iter().position(|x| x.key == key)?;
        if self.toasts.replying.as_deref() == Some(key) {
            self.close_reply_box(false); // its card went (read elsewhere, closed): so does the box
        }
        let it = self.toasts.items.remove(i);
        rt::cancel(it.timer);
        if rerender {
            self.toasts_render(false);
        }
        Some(it)
    }

    /// The app's chats were read (opened, or read elsewhere): its pop-ups go, the ones waiting for
    /// the end of a game too, and its rows in the card after one.
    pub fn toasts_dismiss_app(&mut self, app: &str) {
        self.toasts.held.retain(|h| h.app != app);
        self.toasts_drop(|it| it.app_id == app, |h| h.app == app);
    }

    /// The site closed its notification (read elsewhere): its pop-up goes, waiting or shown.
    pub fn toasts_dismiss_source(&mut self, app: &str, source: u64) {
        self.toasts.held.retain(|h| !(h.app == app && h.source == source));
        self.toasts_drop(|it| it.app_id == app && it.source == source, |h| h.app == app && h.source == source);
    }

    /// Takes away the cards `card` picks and the rows `row` picks (a card after a game left with no
    /// rows goes too); redraws when anything went.
    fn toasts_drop(&mut self, card: impl Fn(&Item) -> bool, row: impl Fn(&Held) -> bool) {
        let size = |items: &[Item]| items.len() + items.iter().map(|it| it.rows.len()).sum::<usize>();
        let before = size(&self.toasts.items);
        for it in &mut self.toasts.items {
            it.rows.retain(|h| !row(h));
        }
        self.toasts.items.retain(|it| {
            // (a card being answered stays to say how it went: the reply itself marks the chat read)
            let goes = !it.busy && (card(it) || (it.action == "game" && it.rows.is_empty()));
            if goes {
                rt::cancel(it.timer);
            }
            !goes
        });
        if size(&self.toasts.items) != before {
            self.recount_game_cards();
            self.toasts_render(false);
        }
    }

    /// The card after a game says how many came in all: again once a row has gone.
    fn recount_game_cards(&mut self) {
        for i in 0..self.toasts.items.len() {
            if self.toasts.items[i].action == "game" {
                let total: u32 = self.toasts.items[i].rows.iter().map(|h| h.n).sum();
                self.toasts.items[i].meta = self.tv("game.count", &[("n", total.to_string())]);
            }
        }
    }

    pub fn toasts_dismiss_all(&mut self) {
        self.toasts.held.clear();
        for it in &self.toasts.items {
            rt::cancel(it.timer);
        }
        self.toasts.items.clear();
        self.toasts_render(false);
    }

    fn toasts_hide(&mut self) {
        rt::cancel(self.toasts.watch_timer);
        self.toasts.watch_timer = 0;
        rt::cancel(self.toasts.show_fallback);
        rt::cancel(self.toasts.hide_fallback);
        self.toasts.pending_show = false;
        self.toasts.hovered = false;
        self.toasts.content_height = 0.0;
        if win32::is_visible(self.toastwin.hwnd) {
            win32::hide(self.toastwin.hwnd);
            log!("pop-ups hidden");
        }
    }

    fn toasts_return_focus(&mut self) {
        let fg = self.toasts.fg_before;
        if fg != 0 && fg != self.toastwin.hwnd {
            win32::restore_foreground(fg);
            if win32::is_visible(self.toastwin.hwnd) {
                win32::raise(self.toastwin.hwnd);
            }
        }
    }

    /// Safety net: a click on the pop-ups that didn't open the chat (their see-through edge, a
    /// ChatDock notice) must not leave the game unfocused, nor the chat: with the pop-ups in front,
    /// a click elsewhere would never reach the chat, and it would stay over the game.
    pub fn on_toast_focus(&mut self) {
        timer(250, |c| {
            if win32::foreground_window() != c.toastwin.hwnd || c.toasts.replying.is_some() {
                return; // (the reply box has the keyboard on purpose)
            }
            if c.panel_state == crate::core::PanelState::Open {
                c.focus_panel();
            } else if !c.panel_state.showing() {
                c.toasts_return_focus();
            }
        });
    }

    /// While pop-ups are up: remember the latest window in front, and stay above topmost games.
    fn toasts_watch(&mut self) {
        rt::cancel(self.toasts.watch_timer);
        self.toasts.last_fg = win32::foreground_window();
        self.toasts.watch_timer = rt::after(400, toast_watch_tick);
    }

    pub fn toasts_reposition(&mut self) {
        if win32::is_visible(self.toastwin.hwnd) {
            self.toasts_place();
        }
    }

    /// Pop-up settings changed (corner, how many at once): redraw what is on screen.
    pub fn toasts_refresh(&mut self) {
        if !self.toasts.items.is_empty() {
            self.toasts_render(false);
        }
    }

    pub fn toasts_visible(&self) -> bool {
        win32::is_visible(self.toastwin.hwnd)
    }

    /// The self-test: each card's key, app and whether it is being answered.
    pub fn toasts_test_cards(&self) -> Vec<(String, String, bool)> {
        self.toasts.items.iter().map(|it| (it.key.clone(), it.app_id.clone(), it.busy)).collect()
    }

    /// (self-test) each card's chime, newest first
    pub fn toasts_test_sounds(&self) -> Vec<String> {
        self.toasts.items.iter().map(|it| it.sound.clone()).collect()
    }

    pub fn toasts_count(&self) -> usize {
        self.toasts.items.len()
    }

    pub fn toasts_bounds(&self) -> Rect {
        win32::window_rect(self.toastwin.hwnd)
    }

    pub fn on_toast_message(&mut self, channel: &str, args: &[Value]) {
        let key = args.first().and_then(Value::as_str).unwrap_or("").to_string();
        match channel {
            "toast:size" => {
                if let Some(h) = args.first().and_then(Value::as_f64).filter(|h| h.is_finite()) {
                    self.toasts.content_height = h.ceil();
                    self.toasts_place();
                    if self.toasts.pending_show {
                        self.toasts_reveal();
                    }
                }
            }
            // The last card has finished sliding away.
            "toast:empty" => {
                log!("pop-ups: the last one has slid away ({} left)", self.toasts.items.len());
                if self.toasts.items.is_empty() {
                    self.toasts_hide();
                }
            }
            "toast:click" => {
                if let Some(it) = self.toast_remove(&key, true) {
                    self.open_from_toast(it);
                }
            }
            // a row of the card after a game: that chat (the other rows stay). The row by its
            // conversation, not its place: one may have gone meanwhile.
            "toast:row" => {
                let tag = args.get(1).and_then(Value::as_str).unwrap_or("");
                let Some(pos) = self.toasts.items.iter().position(|x| x.key == key) else { return };
                let Some(i) = self.toasts.items[pos].rows.iter().position(|h| h.tag == tag) else { return };
                let row = self.toasts.items[pos].rows.remove(i);
                if self.toasts.items[pos].rows.is_empty() {
                    self.toast_remove(&key, false);
                }
                self.recount_game_cards();
                self.toasts_render(false);
                self.toast_foreground = self.toasts.fg_before;
                self.open_message(&row.app, row.source, row.target);
            }
            "toast:more" => {
                if let Some(first) = self.toasts.items.first().map(|x| x.key.clone()) {
                    if let Some(it) = self.toast_remove(&first, true) {
                        self.open_from_toast(it);
                    }
                }
            }
            "toast:dismiss" => {
                let was_in_front = win32::foreground_window() == self.toastwin.hwnd;
                self.toast_remove(&key, true);
                if was_in_front {
                    self.toasts_return_focus();
                }
            }
            "toast:hover" => {
                let on = args.first().and_then(Value::as_bool).unwrap_or(false);
                self.set_hovered(on);
            }
            "toast:reply-open" => {
                let key = args.first().and_then(Value::as_str).unwrap_or("").to_string();
                self.open_reply_box(&key);
            }
            "toast:reply-alive" => self.reply_idle_restart(),
            "toast:reply-send" => {
                let key = args.first().and_then(Value::as_str).unwrap_or("").to_string();
                let text = args.get(1).and_then(Value::as_str).unwrap_or("").trim().to_string();
                self.close_reply_box(text.is_empty()); // (nothing written: as if cancelled)
                if !text.is_empty() {
                    self.reply_from_card(&key, text);
                }
            }
            "toast:reply-cancel" => self.close_reply_box(true),
            "toast:star" => {
                let key = args.first().and_then(Value::as_str).unwrap_or("").to_string();
                self.toggle_vip(&key);
            }
            "toast:quiet" => {
                let key = args.first().and_then(Value::as_str).unwrap_or("").to_string();
                self.quiet_person(&key);
            }
            "toast:quick" => {
                let key = args.first().and_then(Value::as_str).unwrap_or("").to_string();
                let i = args.get(1).and_then(Value::as_u64).unwrap_or(0) as usize;
                match self.quick_replies().get(i).cloned() {
                    Some(text) => self.reply_from_card(&key, text),
                    None => {
                        let line = self.t("toast.notSent");
                        self.emit(
                            "toasts",
                            "toast:reply-state",
                            json!([{ "key": key, "state": "failed", "text": "", "line": line, "open": self.t("toast.openChat") }]),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// A quick reply clicked (or the reply box's Enter): the card waits on screen while it goes,
    /// then says how it went; once sent it closes a moment later.
    /// "Reply" on a card (or the reply hotkey): the pop-ups take the keyboard for the text box,
    /// remembering who had it (the game) to give it back.
    pub fn open_reply_box(&mut self, key: &str) {
        let Some(i) = self.toasts.items.iter().position(|x| x.key == key) else { return };
        if self.toasts.items[i].target.is_none() || !crate::inbox::can_reply(&self.toasts.items[i].app_id) {
            return;
        }
        if self.toasts.replying.is_some() {
            self.close_reply_box(true); // (the other card's box: that card times out again)
        }
        let it = &mut self.toasts.items[i];
        rt::cancel(it.timer); // no timing out while writing
        it.timer = 0;
        it.busy = true;
        let fg = win32::foreground_window();
        self.toasts.reply_fg = if fg != 0 && !self.is_ours(fg) { fg } else { self.toasts.fg_before };
        self.toasts.replying = Some(key.to_string());
        let hint = self.t("toast.replyHint");
        self.emit("toasts", "toast:reply-box", json!([{ "key": key, "hint": hint }]));
        win32::force_foreground(self.toastwin.hwnd);
        self.reply_idle_restart();
        log!("reply box open");
    }

    /// Something was typed: the box stays another while (it closes by itself when left alone).
    fn reply_idle_restart(&mut self) {
        rt::cancel(self.toasts.reply_timer);
        if self.toasts.replying.is_none() {
            return;
        }
        let ms = self.toasts.test_idle_ms.unwrap_or(30_000);
        self.toasts.reply_timer = timer(ms, |c| {
            c.toasts.reply_timer = 0;
            log!("reply box left alone: closed");
            c.close_reply_box(true);
        });
    }

    /// The reply box closes (sent, Esc, or left alone): the keyboard goes back to whoever had it.
    /// `cancelled`: the card shows its quick replies again and times out as usual.
    pub fn close_reply_box(&mut self, cancelled: bool) {
        let Some(key) = self.toasts.replying.take() else { return };
        rt::cancel(self.toasts.reply_timer);
        self.toasts.reply_timer = 0;
        self.emit("toasts", "toast:reply-closed", json!([{ "key": key }]));
        let fg = self.toasts.reply_fg;
        let now = win32::foreground_window();
        if !self.is_ours(fg) && hand_back_focus(fg, now, now != 0 && self.is_ours(now)) {
            win32::restore_foreground(fg);
            if win32::is_visible(self.toastwin.hwnd) {
                win32::raise(self.toastwin.hwnd);
            }
        }
        if cancelled {
            if let Some(i) = self.toasts.items.iter().position(|x| x.key == key) {
                self.toasts.items[i].busy = false;
                self.toasts.items[i].remaining = self.lifetime_ms();
                self.toast_start(i);
            }
        }
    }

    /// Self-test (1.9 replies): each card's sender and the notification its reply goes through.
    #[cfg(debug_assertions)]
    pub fn toast_targets_for_test(&self) -> Vec<(String, Option<u64>)> {
        self.toasts.items.iter().map(|it| (it.title.clone(), it.target.as_ref().map(|t| t.note))).collect()
    }

    /// The reply hotkey: the reply box of the newest card that can take a reply.
    pub fn reply_to_newest(&mut self) {
        let key = self
            .toasts
            .items
            .iter()
            .find(|it| it.rows.is_empty() && it.target.is_some() && crate::inbox::can_reply(&it.app_id))
            .map(|it| it.key.clone());
        match key {
            Some(k) => self.open_reply_box(&k),
            None => {
                let title = self.t("toast.nothingToReply");
                self.notice_brief(&title, "", 1800);
            }
        }
    }

    /// The star on a card: its sender becomes one of the important people (or stops being one).
    fn toggle_vip(&mut self, key: &str) {
        let Some(it) = self.toasts.items.iter().find(|x| x.key == key) else { return };
        let (app, name, was) = (it.app_id.clone(), it.title.clone(), it.vip);
        let mut list = self.settings.get("vips").as_array().cloned().unwrap_or_default();
        if was {
            list.retain(|v| !crate::settings::vip_match(&json!([v]), &app, &name));
        } else {
            list.push(crate::settings::vip_entry(&app, &name));
        }
        if !self.set_pref("vips", Value::Array(list)) {
            return; // (too many, or a name the setting won't take)
        }
        for it in self.toasts.items.iter_mut().filter(|x| x.app_id == app && x.rows.is_empty()) {
            it.vip = crate::settings::vip_match(self.settings.get("vips"), &app, &it.title);
        }
        log!("important people: {} now", self.settings.get("vips").as_array().map(|a| a.len()).unwrap_or(0));
        self.toasts_render(false);
    }

    pub fn reply_from_card(&mut self, key: &str, text: String) {
        let Some(i) = self.toasts.items.iter().position(|x| x.key == key) else { return };
        let it = &mut self.toasts.items[i];
        let app = it.app_id.clone();
        let Some(target) = it.target.clone() else { return };
        rt::cancel(it.timer); // no timing out while it is being sent
        it.timer = 0;
        it.busy = true;
        self.emit("toasts", "toast:reply-state", json!([{ "key": key, "state": "sending", "text": text }]));
        let k = key.to_string();
        let t = text.clone();
        self.send_reply(
            &app,
            target,
            text,
            Box::new(move |c, sent| {
                let (state, line) = match sent {
                    Sent::Confirmed => ("sent", String::new()),
                    Sent::Typing => ("failed", c.t("toast.typingThere")),
                    _ => ("failed", c.t("toast.notSent")),
                };
                c.emit(
                    "toasts",
                    "toast:reply-state",
                    json!([{ "key": k, "state": state, "text": t, "line": line, "open": c.t("toast.openChat") }]),
                );
                if let Some(i) = c.toasts.items.iter().position(|x| x.key == k) {
                    c.toasts.items[i].busy = false;
                    // sent: gone in a moment; not sent: the usual time to read why
                    c.toasts.items[i].remaining = if sent == Sent::Confirmed { 2500 } else { c.lifetime_ms().max(6000) };
                    c.toast_start(i);
                }
            }),
        );
    }

    /// A pop-up was clicked: open the chat on that app and let the site open that conversation (the
    /// card after a game: its newest one).
    fn open_from_toast(&mut self, it: Item) {
        self.toast_foreground = self.toasts.fg_before;
        if it.action == "update" || it.action == "whatsnew" {
            self.open_settings("updates", "toast");
            return;
        }
        if it.action == "game" {
            if let Some(h) = it.rows.into_iter().next() {
                self.open_message(&h.app, h.source, h.target);
            }
            return;
        }
        if it.app_id == "chatdock" {
            return;
        }
        self.open_message(&it.app_id, it.source, it.target);
    }

    /// The chat on `app`, and in it the conversation a pop-up was about: the site's own notification
    /// clicked (it opens the conversation itself), or the one read from its chat list.
    pub(crate) fn open_message(&mut self, app: &str, source: u64, target: Option<crate::inbox::Latest>) {
        if !self.is_enabled(app) {
            return;
        }
        if source != 0 {
            self.click_notification(source);
        }
        if self.settings_mode {
            self.settings_mode = false;
            self.identify_close();
            self.layout_views();
        }
        log!("pop-up clicked {app}");
        self.open_panel(Some(app), "toast");
        if target.is_some() {
            self.open_conversation(app, target); // straight into who wrote
        }
    }
}

fn toast_watch_tick() {
    let ran = crate::core::with(|c| {
        if !win32::is_visible(c.toastwin.hwnd) {
            c.toasts.watch_timer = 0;
            return;
        }
        let fg = win32::foreground_window();
        if fg != 0 && fg != c.toastwin.hwnd {
            c.toasts.fg_before = fg;
        }
        if fg != c.toasts.last_fg {
            c.toasts.last_fg = fg;
            win32::raise(c.toastwin.hwnd);
        }
        c.toasts.watch_timer = rt::after(400, toast_watch_tick);
    });
    if ran.is_none() {
        rt::after(50, toast_watch_tick); // the app state was busy: look again in a moment
    }
}

/// The reply box closing: the window that had focus before it (`saved`) gets it back only while
/// focus is still with ChatDock or nowhere; a window the user went to meanwhile keeps it.
fn hand_back_focus(saved: isize, now: isize, now_ours: bool) -> bool {
    saved != 0 && saved != now && (now == 0 || now_ours)
}

#[cfg(test)]
mod tests {
    use super::hand_back_focus;

    #[test]
    fn keyword_alerts_pass_only_messages_that_mention_a_word() {
        use super::mentions;
        let words = "lura, raid ,  ".to_string();
        assert!(mentions(&words, "Server #general", "anyone up for a RAID tonight?"));
        assert!(mentions(&words, "Lura", "hi"));
        assert!(!mentions(&words, "Server #general", "good morning"));
        assert!(mentions("", "x", "anything")); // no words: every message
        assert!(mentions(" , ", "x", "anything"));
        assert!(mentions("เกม", "กลุ่ม", "คืนนี้เล่นเกมไหม")); // Thai has no spaces between words
    }

    #[test]
    fn the_chime_is_the_important_persons_then_the_apps_then_the_usual() {
        use super::chime_sound;
        assert_eq!(chime_sound("soft", None, "same", false), "soft");
        assert_eq!(chime_sound("soft", Some("bell"), "same", false), "bell");
        assert_eq!(chime_sound("soft", Some("bell"), "same", true), "bell"); // "same as the app"
        assert_eq!(chime_sound("soft", Some("bell"), "drop", true), "drop");
        assert_eq!(chime_sound("soft", Some("??"), "same", false), "soft"); // an unknown name
        assert_eq!(chime_sound("??", None, "same", false), "soft");
    }

    #[test]
    fn a_quieted_person_stays_quiet_for_an_hour_only() {
        let mut q = super::Quieted::default();
        q.quiet("instagram", "Mint", 1_000);
        assert!(q.is_quiet("instagram", "Mint", 1_000 + 59 * 60_000));
        assert!(!q.is_quiet("instagram", "Mint", 1_000 + 60 * 60_000)); // the hour is over
        assert!(!q.is_quiet("facebook", "Mint", 2_000)); // another app's Mint
        assert!(!q.is_quiet("instagram", "Nok", 2_000));
    }

    #[test]
    fn the_reply_box_hands_focus_back_only_while_it_still_has_it() {
        // the game had focus; the reply box (ours) has it now: back to the game
        assert!(hand_back_focus(100, 7, true));
        // nothing in front (the box just closed): back to the game
        assert!(hand_back_focus(100, 0, false));
        // the user clicked another window meanwhile: leave it there
        assert!(!hand_back_focus(100, 55, false));
        // nothing was saved, or the saved window is that one already
        assert!(!hand_back_focus(0, 7, true));
        assert!(!hand_back_focus(100, 100, false));
    }
}
