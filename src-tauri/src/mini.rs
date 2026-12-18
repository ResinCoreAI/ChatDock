//! Mini chat (1.9): one app's chat in a small window of its own that floats over everything (a
//! game too), out of the panel. Its title strip (mini.html) moves it, and has see-through steps,
//! three sizes, "clicks go through" (through the chat; the strip still takes them) and "back to the panel". The chat itself is the same WebView2
//! view as in the panel, moved into this window (chats::set_parent), so its login, its place in
//! the conversation and its pop-ups stay as they are.

use crate::core::{Core, Win};
use crate::{apps, log, win32};
use serde_json::{json, Value};

/// See-through steps of the title strip's button, in percent (100 = solid).
pub const OPACITY: [u8; 4] = [100, 85, 70, 55];
/// Small, medium, large (logical px).
pub const SIZES: [(f64, f64); 3] = [(320.0, 440.0), (380.0, 560.0), (460.0, 700.0)];
/// The title strip's height (mini.css), logical px.
pub const HEADER: f64 = 34.0;
/// The frame round the chat that takes the mouse to resize the window (mini.css .rs), logical px.
pub const EDGE: f64 = 6.0;
/// The smallest it can be made (logical px).
const MIN_SIZE: (f64, f64) = (260.0, 280.0);
/// How often the mouse is checked while clicks go through (the strip takes them under it).
const THROUGH_WATCH_MS: u64 = 50;

#[derive(Default)]
pub struct Mini {
    /// The app in the mini window.
    pub app: Option<String>,
    pub win: Option<Win>,
    making: bool,
    pub opacity: u8,
    pub through: bool,
    pub size: usize,
    /// its page said it is ready (state can go to it)
    ready: bool,
    /// self-test: where the mouse is, instead of asking Windows
    pub test_cursor: Option<(i32, i32)>,
    /// the mouse is being watched while clicks go through (mini_through_watch)
    watching: bool,
    /// a size the user dragged it to (logical px), instead of the size button's
    custom: Option<(f64, f64)>,
}

/// Windows' hit-test code for a resize handle of mini.html ("n", "se"...).
pub fn resize_hit(dir: &str) -> Option<u32> {
    // HTLEFT 10, HTRIGHT 11, HTTOP 12, HTTOPLEFT 13, HTTOPRIGHT 14, HTBOTTOM 15, HTBOTTOMLEFT 16, HTBOTTOMRIGHT 17
    Some(match dir {
        "w" => 10,
        "e" => 11,
        "n" => 12,
        "nw" => 13,
        "ne" => 14,
        "s" => 15,
        "sw" => 16,
        "se" => 17,
        _ => return None,
    })
}

/// Whether the point is on the title strip (the window's top `strip` px).
pub fn on_strip(r: win32::Rect, strip: i32, (x, y): (i32, i32)) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + strip
}

/// The next see-through step after `now` (wraps around).
pub fn next_opacity(now: u8) -> u8 {
    let i = OPACITY.iter().position(|o| *o == now).unwrap_or(0);
    OPACITY[(i + 1) % OPACITY.len()]
}

impl Core {
    pub fn mini_hwnd(&self) -> Option<isize> {
        self.mini.win.as_ref().map(|w| w.hwnd).filter(|_| self.mini.app.is_some() && self.mini.ready)
    }

    /// Is this app's chat in the mini window (not in the panel)?
    pub fn in_mini(&self, id: &str) -> bool {
        self.mini.app.as_deref() == Some(id) && self.mini_hwnd().is_some()
    }

    /// Takes `id`'s chat out of the panel into the mini window (made the first time).
    pub fn mini_open(&mut self, id: &str) {
        if !self.is_enabled(id) {
            return;
        }
        if self.mini.opacity == 0 {
            self.mini.opacity = 100;
            self.mini.size = 1;
        }
        let before = self.mini.app.replace(id.to_string());
        log!("mini chat {id} (was {before:?})");
        self.wake_app(id);
        self.last_used.insert(id.to_string(), crate::rt::epoch_ms());
        if self.mini.win.is_some() {
            self.mini_show();
            return;
        }
        if self.mini.making {
            return;
        }
        self.mini.making = true;
        let size = SIZES[self.mini.size];
        crate::updater::own_window("mini".into(), "mini.html", size, false, self.args.clone(), |c, made| {
            c.mini.making = false;
            match made {
                Ok(w) => {
                    c.own_hwnds.push(w.hwnd); // (clicks and typing in it are ChatDock's, not "the game ended")
                                              // its edges resize it (mini:resize); never smaller than this
                    let _ = w.w.set_resizable(true);
                    let _ = w.w.set_min_size(Some(tauri::LogicalSize::new(MIN_SIZE.0, MIN_SIZE.1)));
                    c.mini.win = Some(w);
                    c.mini_show(); // its page may have said it's ready already
                }
                Err(err) => {
                    log!("mini chat: {err}");
                    c.mini.app = None;
                }
            }
        });
    }

    /// Its page has loaded (and after a size change): place it, then show it without the focus.
    fn mini_show(&mut self) {
        let (Some(w), Some(id)) = (self.mini.win.as_ref().map(|w| w.hwnd), self.mini.app.clone()) else { return };
        if !self.mini.ready {
            return;
        }
        let d = self.target_display();
        let (lw, lh) = self.mini.custom.unwrap_or(SIZES[self.mini.size.min(SIZES.len() - 1)]);
        let (pw, ph) = ((lw * d.ui).round() as i32, (lh * d.ui).round() as i32);
        let r = win32::window_rect(w);
        // first time: near the top, on the side the panel isn't
        let on_screen = r.x > d.bounds.x - 10000 && r.w > 0;
        let m = (24.0 * d.ui).round() as i32;
        let x = if on_screen {
            r.x
        } else if self.on_left() {
            d.bounds.x + d.bounds.w - pw - m
        } else {
            d.bounds.x + m
        };
        let y = if on_screen { r.y } else { d.bounds.y + (96.0 * d.ui).round() as i32 };
        win32::set_bounds(w, win32::Rect { x, y, w: pw, h: ph });
        win32::set_alpha(w, (self.mini.opacity as u32 * 255 / 100) as u8);
        win32::set_click_through(w, self.mini.through);
        win32::show_inactive(w);
        self.mini_through_tick();
        win32::raise(w);
        let name = apps::get(&id).map(|a| a.name).unwrap_or("");
        let icon = apps::get(&id).map(|a| a.icon).unwrap_or("");
        let state = json!({ "app": id, "name": name, "icon": icon, "opacity": self.mini.opacity, "through": self.mini.through, "size": self.mini.size, "lang": self.lang, "accent": self.settings.str("accent"), "theme": self.settings.str("theme") });
        self.emit("mini", "mini:state", json!([state]));
        self.layout_views();
        self.broadcast_state();
    }

    /// Where the chat goes inside the mini window: under its title strip, inside the thin frame
    /// that resizes it.
    pub fn mini_bounds(&self) -> Option<win32::Rect> {
        let w = self.mini_hwnd()?;
        let r = win32::window_rect(w);
        let ui = self.mini_ui(r);
        let top = (HEADER * ui).round() as i32;
        let m = (EDGE * ui).round() as i32;
        Some(win32::Rect { x: m, y: top, w: (r.w - 2 * m).max(1), h: (r.h - top - m).max(1) })
    }

    /// The scale of the monitor the mini window is on.
    fn mini_ui(&self, r: win32::Rect) -> f64 {
        self.display_at(r.x + r.w / 2, r.y + r.h / 2).map(|d| d.ui).unwrap_or_else(|| self.target_display().ui)
    }

    /// Its size changed (dragged by an edge, or placed by mini_show): the chat follows, and a
    /// dragged size is kept.
    pub fn mini_resized(&mut self) {
        let Some(w) = self.mini_hwnd() else { return };
        let r = win32::window_rect(w);
        if r.x < -10000 || r.w <= 0 {
            return;
        }
        let ui = self.mini_ui(r);
        self.mini.custom = Some(((r.w as f64 / ui).max(MIN_SIZE.0), (r.h as f64 / ui).max(MIN_SIZE.1)));
        self.layout_views();
    }

    /// Back into the panel; the mini window hides (kept for next time).
    pub fn mini_close(&mut self) {
        let Some(id) = self.mini.app.take() else { return };
        log!("mini chat closed ({id})");
        // clicks go through it no more: the next mini chat opens clickable
        self.mini.through = false;
        if let Some(w) = self.mini.win.as_ref().map(|w| w.hwnd) {
            win32::set_click_through(w, false);
            win32::hide(w);
        }
        self.chats.set_parent(&id, self.panel.hwnd);
        self.layout_views();
        self.broadcast_state();
    }

    /// While clicks go through, the title strip still takes them (to move it, or to press the
    /// same button again): checked as the mouse moves.
    pub fn mini_through_tick(&mut self) {
        let Some(w) = self.mini_hwnd() else { return };
        if !self.mini.through {
            win32::set_click_through(w, false);
            return;
        }
        let r = win32::window_rect(w);
        let ui = self.mini_ui(r);
        let at = self.mini.test_cursor.unwrap_or_else(win32::cursor_pos);
        win32::set_click_through(w, !on_strip(r, (HEADER * ui).round() as i32, at));
    }

    fn mini_through_watch(&mut self) {
        if !self.mini.through || self.mini_hwnd().is_none() {
            self.mini.watching = false;
            return;
        }
        self.mini_through_tick();
        crate::core::timer(THROUGH_WATCH_MS, |c| c.mini_through_watch());
    }

    pub fn mini_set_through(&mut self, on: bool) {
        self.mini.through = on;
        if let Some(w) = self.mini_hwnd() {
            win32::set_click_through(w, on);
        }
        log!("mini chat: clicks go through {on}");
        self.mini_show();
        if on && !self.mini.watching {
            self.mini.watching = true;
            self.mini_through_watch();
        }
    }

    /// A message from mini.html.
    pub fn on_mini_message(&mut self, cmd: &str, args: &[Value]) {
        match cmd {
            "mini:ready" => {
                self.mini.ready = true;
                self.mini_show();
            }
            "mini:drag" => {
                // Tauri posts the move to Windows (no wait here while the mouse is held)
                if let (Some(w), true) = (self.mini.win.as_ref(), self.mini_hwnd().is_some()) {
                    if let Err(err) = w.w.start_dragging() {
                        log!("mini chat: move failed {err}");
                    }
                }
            }
            "mini:opacity" => {
                self.mini.opacity = next_opacity(self.mini.opacity);
                self.mini_show();
            }
            "mini:size" => {
                self.mini.custom = None; // back to the button's sizes
                self.mini.size = (self.mini.size + 1) % SIZES.len();
                self.mini_show();
            }
            // the same button turns it on and off (the strip takes clicks either way)
            "mini:through" => self.mini_set_through(!self.mini.through),
            // pressed on an edge or a corner of its frame: Windows resizes it while the mouse is held
            "mini:resize" => {
                if let (Some(w), Some(hit)) = (self.mini_hwnd(), args.first().and_then(Value::as_str).and_then(resize_hit)) {
                    win32::start_resize(w, hit);
                }
            }
            "mini:back" => {
                let id = self.mini.app.clone();
                self.mini_close();
                if let Some(id) = id {
                    self.open_panel(Some(&id), "mini");
                }
            }
            "mini:close" => self.mini_close(),
            _ => log!("mini: unknown {cmd} {}", args.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_handles_resize_by_their_edge() {
        assert_eq!(resize_hit("se"), Some(17));
        assert_eq!(resize_hit("nw"), Some(13));
        assert_eq!(resize_hit("e"), Some(11));
        assert_eq!(resize_hit("middle"), None);
    }

    #[test]
    fn the_title_strip_is_the_top_of_the_window() {
        let r = win32::Rect { x: 100, y: 50, w: 380, h: 560 };
        assert!(on_strip(r, 34, (100, 50)));
        assert!(on_strip(r, 34, (479, 83)));
        assert!(!on_strip(r, 34, (300, 84))); // the chat under it
        assert!(!on_strip(r, 34, (99, 60)));
        assert!(!on_strip(r, 34, (480, 60)));
        assert!(!on_strip(r, 34, (300, 49)));
    }

    #[test]
    fn the_see_through_button_steps_down_and_wraps_around() {
        assert_eq!(next_opacity(100), 85);
        assert_eq!(next_opacity(55), 100);
        assert_eq!(next_opacity(42), 85); // an unknown value starts from solid
    }
}
