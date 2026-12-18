//! Windows calls ChatDock needs that Tauri doesn't expose:
//!  - remember / give back the foreground window (closing the chat returns you to your game)
//!  - mouse buttons held, pointer hidden or held by a game, fullscreen apps and exclusive fullscreen
//!  - monitors (bounds, work area, scale, refresh rate) and moving / showing windows without
//!    taking focus. Positions here are physical pixels.

use windows::{
    core::{BOOL, HSTRING, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, TRUE},
        Graphics::Gdi::{
            EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow, DEVMODEW, ENUM_CURRENT_SETTINGS, HDC, HMONITOR,
            MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONULL,
        },
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, VK_CONTROL, VK_LBUTTON, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_SHIFT},
            Shell::{
                SHQueryUserNotificationState, ShellExecuteW, QUERY_USER_NOTIFICATION_STATE, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
                QUNS_RUNNING_D3D_FULL_SCREEN,
            },
            WindowsAndMessaging::{
                BringWindowToTop, GetAncestor, GetClassNameW, GetClipCursor, GetCursorInfo, GetCursorPos, GetForegroundWindow,
                GetSystemMetrics, GetWindow, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
                IsWindow, IsWindowVisible, IsZoomed, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowDisplayAffinity,
                SetWindowLongPtrW, SetWindowPos, ShowWindow, WindowFromPoint, CURSORINFO, CURSOR_SHOWING, GA_PARENT, GA_ROOTOWNER,
                GWL_EXSTYLE, GWL_STYLE, GW_CHILD, GW_HWNDNEXT, HWND_BOTTOM, HWND_TOPMOST, LWA_ALPHA, SM_CXVIRTUALSCREEN,
                SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
                SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOWNA, SW_SHOWNORMAL, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WS_CAPTION, WS_CLIPSIBLINGS,
                WS_EX_LAYERED, WS_EX_TOOLWINDOW,
            },
        },
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    fn from_win(r: RECT) -> Self {
        Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

pub fn h(hwnd: isize) -> HWND {
    HWND(hwnd as *mut std::ffi::c_void)
}

pub fn foreground_window() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn root_owner(hwnd: isize) -> isize {
    if hwnd == 0 {
        return 0;
    }
    unsafe { GetAncestor(h(hwnd), GA_ROOTOWNER).0 as isize }
}

pub fn class_name(hwnd: isize) -> String {
    if hwnd == 0 {
        return String::new();
    }
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h(hwnd), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn is_window(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindow(Some(h(hwnd))).as_bool() }
}

pub fn is_visible(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindowVisible(h(hwnd)).as_bool() }
}

/// SetForegroundWindow, falling back to the AttachThreadInput trick when Windows' focus-stealing
/// protection refuses the plain call. No synthetic key presses (those could leak into a game).
pub fn force_foreground(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        if SetForegroundWindow(h(hwnd)).as_bool() {
            return true;
        }
        let fg = GetForegroundWindow();
        let fg_thread = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(h(hwnd));
        let ok = SetForegroundWindow(h(hwnd)).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        ok
    }
}

/// Give focus back to a window we took it from (un-minimizing exclusive-fullscreen games first).
pub fn restore_foreground(hwnd: isize) -> bool {
    if !is_window(hwnd) || !is_visible(hwnd) {
        return false;
    }
    unsafe {
        if IsIconic(h(hwnd)).as_bool() {
            let _ = ShowWindow(h(hwnd), SW_RESTORE);
        }
    }
    force_foreground(hwnd)
}

pub fn mouse_button_down() -> bool {
    unsafe { [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|vk| (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0) }
}

/// Modifier keys held right now: (ctrl, alt, shift)
pub fn modifiers() -> (bool, bool, bool) {
    let down = |vk: i32| unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 };
    (down(VK_CONTROL.0 as i32), down(VK_MENU.0 as i32), down(VK_SHIFT.0 as i32))
}

fn notification_state() -> QUERY_USER_NOTIFICATION_STATE {
    unsafe { SHQueryUserNotificationState().unwrap_or_default() }
}

pub fn is_exclusive_fullscreen() -> bool {
    notification_state() == QUNS_RUNNING_D3D_FULL_SCREEN
}

/// A game in exclusive fullscreen, or a presentation: nothing may appear over it.
pub fn nothing_may_show() -> bool {
    let s = notification_state();
    s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE
}

/// True when the foreground window covers its whole monitor (borderless / fullscreen game, F11 video, ...).
pub fn is_fullscreen_app_active() -> bool {
    let s = notification_state();
    if s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE {
        return true;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool() {
            return false;
        }
        let class = class_name(fg.0 as isize);
        if ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"].contains(&class.as_str()) {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONULL);
        if mon.0.is_null() {
            return false;
        }
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return false;
        }
        let m = info.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

/// Nobody can see the screen: the PC is locked, a screen saver runs, or another user's session is in
/// front.
pub fn away() -> bool {
    notification_state() == QUNS_NOT_PRESENT
}

/// A game (or a video) fills the screen in front: exclusive fullscreen, a presentation, or a window
/// without a title bar covering its whole monitor (borderless games, F11 in a browser). Not a
/// maximized window: with the taskbar set to hide, one of those covers its monitor too. Not the lock
/// screen either (LockApp is a captionless window covering the screen): that is away(), not a game.
pub fn game_in_front() -> bool {
    let s = notification_state();
    if s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE {
        return true;
    }
    if s == QUNS_NOT_PRESENT {
        return false;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool() || IsZoomed(fg).as_bool() || IsIconic(fg).as_bool() {
            return false;
        }
        if (GetWindowLongW(fg, GWL_STYLE) as u32 & WS_CAPTION.0) == WS_CAPTION.0 {
            return false; // a window with a title bar
        }
    }
    is_fullscreen_app_active()
}

/// The mouse pointer is hidden: a game in mouse-look mode (FPS aiming), a fullscreen video, ...
pub fn cursor_hidden() -> bool {
    let mut info = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    if unsafe { GetCursorInfo(&mut info) }.is_err() {
        return false;
    }
    (info.flags.0 & CURSOR_SHOWING.0) == 0 || info.hCursor.0.is_null()
}

/// Some program keeps the pointer inside part of the screen (ClipCursor), as games do while they
/// own the mouse. Unclipped, the clip rectangle is the whole virtual screen.
pub fn cursor_confined() -> bool {
    unsafe {
        let mut r = RECT::default();
        if GetClipCursor(&mut r).is_err() {
            return false;
        }
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let hh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let slack = 2;
        r.left > x + slack || r.top > y + slack || r.right < x + w - slack || r.bottom < y + hh - slack
    }
}

/// A game (or anything else) has taken the mouse: the pointer reaching the screen edge is then
/// just aiming or camera movement, not the user reaching for ChatDock.
pub fn mouse_captured() -> bool {
    cursor_hidden() || cursor_confined()
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

pub fn window_rect(hwnd: isize) -> Rect {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(h(hwnd), &mut r) };
    Rect::from_win(r)
}

/// The direct child windows of `parent`, top of the stack first.
pub fn children(parent: isize) -> Vec<isize> {
    let mut list = Vec::new();
    unsafe {
        let mut c = GetWindow(h(parent), GW_CHILD).ok();
        while let Some(w) = c.filter(|w| !w.0.is_null()) {
            list.push(w.0 as isize);
            c = GetWindow(w, GW_HWNDNEXT).ok();
        }
    }
    list
}

/// Keep a child window under its siblings, so they are drawn (and clicked) on top of it, and
/// stop it painting over them.
pub fn keep_at_bottom(hwnd: isize) {
    unsafe {
        let style = GetWindowLongPtrW(h(hwnd), GWL_STYLE);
        if style & WS_CLIPSIBLINGS.0 as isize == 0 {
            SetWindowLongPtrW(h(hwnd), GWL_STYLE, style | WS_CLIPSIBLINGS.0 as isize);
        }
        let below = GetWindow(h(hwnd), GW_HWNDNEXT).ok().is_some_and(|w| !w.0.is_null());
        if below {
            let _ = SetWindowPos(h(hwnd), Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        }
    }
}

/// Which direct child of `parent` is really on top at this screen point (0 = none): what a click
/// there would hit.
pub fn child_on_top_at(parent: isize, x: i32, y: i32) -> isize {
    unsafe {
        let mut w = WindowFromPoint(POINT { x, y });
        while !w.0.is_null() {
            let up = GetAncestor(w, GA_PARENT);
            if up.0 as isize == parent {
                return w.0 as isize;
            }
            w = up;
        }
    }
    0
}

/// See-through for the whole window, chats included (0 = invisible, 255 = solid). Once layered the
/// window stays layered, like Electron's: switching it back while visible makes the pages flash.
/// 1.9 mini chat: clicks go through the window to whatever is under it (the game), or not.
pub fn set_click_through(hwnd: isize, on: bool) {
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TRANSPARENT;
    unsafe {
        let ex = GetWindowLongPtrW(h(hwnd), GWL_EXSTYLE);
        let bits = (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize;
        let new = if on { ex | bits } else { ex & !(WS_EX_TRANSPARENT.0 as isize) };
        if new != ex {
            SetWindowLongPtrW(h(hwnd), GWL_EXSTYLE, new);
        }
        if on && ex & WS_EX_LAYERED.0 as isize == 0 {
            // (a layered window shows nothing until it has its attributes)
            let _ = SetLayeredWindowAttributes(h(hwnd), windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA);
        }
    }
}

pub fn click_through(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TRANSPARENT;
    unsafe { GetWindowLongPtrW(h(hwnd), GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as isize != 0 }
}

/// How see-through a layered window is (255 = solid), if it is layered.
pub fn alpha_of(hwnd: isize) -> Option<u8> {
    use windows::Win32::UI::WindowsAndMessaging::{GetLayeredWindowAttributes, LAYERED_WINDOW_ATTRIBUTES_FLAGS};
    let (mut key, mut a, mut f) = (windows::Win32::Foundation::COLORREF(0), 0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
    unsafe { GetLayeredWindowAttributes(h(hwnd), Some(&mut key), Some(&mut a), Some(&mut f)).ok().map(|_| a) }
}

pub fn set_alpha(hwnd: isize, alpha: u8) {
    unsafe {
        let ex = GetWindowLongPtrW(h(hwnd), GWL_EXSTYLE);
        if ex & WS_EX_LAYERED.0 as isize == 0 {
            if alpha == 255 {
                return;
            }
            SetWindowLongPtrW(h(hwnd), GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
        }
        let _ = SetLayeredWindowAttributes(h(hwnd), windows::Win32::Foundation::COLORREF(0), alpha, LWA_ALPHA);
    }
}

/// The id of the process that owns a window (0 if none).
pub fn window_pid(hwnd: isize) -> u32 {
    let mut pid = 0u32;
    if hwnd != 0 {
        unsafe {
            GetWindowThreadProcessId(h(hwnd), Some(&mut pid));
        }
    }
    pid
}

/// The top-level windows of a process, shown or not.
pub fn top_windows_of(pid: u32) -> Vec<isize> {
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
    unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> BOOL {
        let (pid, list) = &mut *(l.0 as *mut (u32, Vec<isize>));
        let mut p = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut p));
        if p == *pid {
            list.push(hwnd.0 as isize);
        }
        TRUE
    }
    let mut found = (pid, Vec::new());
    if pid != 0 {
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut (u32, Vec<isize>) as isize));
        }
    }
    found.1
}

/// A window's title. (Another program's window isn't asked: Windows keeps its title.)
pub fn window_title(hwnd: isize) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(h(hwnd), &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// The file name of the program that owns a window ("" if unknown).
pub fn process_name(hwnd: isize) -> String {
    use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(h(hwnd), Some(&mut pid));
        let Ok(proc) = windows::Win32::System::Threading::OpenProcess(
            windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(proc);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or("").to_string()
    }
}

/// Windows is shutting down or signing out right now.
pub fn shutting_down() -> bool {
    unsafe { GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_SHUTTINGDOWN) != 0 }
}

/// The window's real see-through level (None = not layered, i.e. solid).
pub fn layered_alpha(hwnd: isize) -> Option<u8> {
    use windows::Win32::UI::WindowsAndMessaging::{GetLayeredWindowAttributes, LAYERED_WINDOW_ATTRIBUTES_FLAGS};
    let mut alpha = 0u8;
    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
    unsafe { GetLayeredWindowAttributes(h(hwnd), None, Some(&mut alpha), Some(&mut flags)).ok()? };
    (flags.0 & LWA_ALPHA.0 != 0).then_some(alpha)
}

/// Never listed in Alt+Tab or on the taskbar (the tab, pop-ups and other small windows).
pub fn set_tool_window(hwnd: isize) {
    unsafe {
        let ex = GetWindowLongPtrW(h(hwnd), GWL_EXSTYLE);
        SetWindowLongPtrW(h(hwnd), GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW.0 as isize);
    }
}

/// Show without taking focus (the game keeps its keyboard and mouse).
pub fn show_inactive(hwnd: isize) {
    unsafe {
        let _ = ShowWindow(h(hwnd), SW_SHOWNA);
    }
}

pub fn show(hwnd: isize) {
    unsafe {
        let _ = ShowWindow(h(hwnd), SW_SHOWNORMAL);
    }
}

pub fn hide(hwnd: isize) {
    unsafe {
        let _ = ShowWindow(h(hwnd), SW_HIDE);
    }
}

/// Re-insert at the top of the topmost band (above games that are topmost themselves).
pub fn raise(hwnd: isize) {
    unsafe {
        let _ = SetWindowPos(h(hwnd), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

pub fn set_bounds(hwnd: isize, r: Rect) {
    unsafe {
        let _ = SetWindowPos(h(hwnd), None, r.x, r.y, r.w, r.h, SWP_NOZORDER | SWP_NOACTIVATE);
        if window_rect(hwnd) != r {
            let _ = SetWindowPos(h(hwnd), None, r.x, r.y, r.w, r.h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

pub fn move_to(hwnd: isize, x: i32, y: i32) {
    let before = window_rect(hwnd);
    unsafe {
        let _ = SetWindowPos(h(hwnd), None, x, y, 0, 0, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE);
    }
    let after = window_rect(hwnd);
    if after.w != before.w || after.h != before.h {
        set_bounds(hwnd, Rect { x, y, w: before.w, h: before.h });
    }
}

/// Keep the window out of screenshots, OBS and Discord screen share.
pub fn set_capture_excluded(hwnd: isize, on: bool) {
    unsafe {
        let _ = SetWindowDisplayAffinity(h(hwnd), if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
    }
}

/// Windows resizes the window by `hit` (HTLEFT...HTBOTTOMRIGHT) while the mouse stays held, as if
/// that edge of a normal window had been pressed.
pub fn start_resize(hwnd: isize, hit: u32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_NCLBUTTONDOWN};
    let (x, y) = cursor_pos();
    let point = ((y as u32 & 0xffff) << 16 | (x as u32 & 0xffff)) as isize;
    unsafe {
        let _ = ReleaseCapture();
        let _ = PostMessageW(
            Some(h(hwnd)),
            WM_NCLBUTTONDOWN,
            windows::Win32::Foundation::WPARAM(hit as usize),
            windows::Win32::Foundation::LPARAM(point),
        );
    }
}

/// The window is kept out of captures (set_capture_excluded).
pub fn capture_excluded(hwnd: isize) -> bool {
    let mut affinity = 0u32;
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity(h(hwnd), &mut affinity).is_ok()
            && affinity == WDA_EXCLUDEFROMCAPTURE.0
    }
}

/// Windows is set to dark mode for apps.
pub fn system_dark() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut value = 1u32;
    let mut size = 4u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            &HSTRING::from("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        )
    };
    status.is_ok() && value == 0
}

/// The taskbar or its notification area (where ChatDock's tray icon is).
pub fn is_taskbar(hwnd: isize) -> bool {
    matches!(
        class_name(hwnd).as_str(),
        "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow" | "TopLevelWindowForOverflowXamlIsland"
    )
}

/// A web page in the normal browser, or e-mail / one of the apps' own programs (apps::APP_SCHEMES);
/// nothing else is handed to Windows.
pub fn open_url(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://") || crate::apps::app_scheme(url)) {
        return;
    }
    unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// Windows' "Animation effects" switch is off (Settings → Accessibility → Visual effects).
pub fn animations_off() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut BOOL as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    !on.as_bool()
}

/// The WebView2 Runtime's version ("131.0.2903.70"), for Report a bug.
pub fn webview2_version() -> String {
    use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
    unsafe {
        let mut p = windows::core::PWSTR::null();
        if GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut p).is_ok() && !p.is_null() {
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            return s;
        }
    }
    "unknown".into()
}

/// The user's Documents folder (wherever Windows keeps it, e.g. in OneDrive).
pub fn documents_dir() -> Option<std::path::PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Documents, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(std::path::PathBuf::from)
    }
}

pub fn show_in_folder(path: &std::path::Path) {
    let args = format!("/select,\"{}\"", path.display());
    unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from("explorer.exe"), &HSTRING::from(args), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

#[derive(Clone, Debug)]
pub struct Display {
    /// Windows' name for it right now ("\\.\DISPLAY1"): can change after a replug or a driver update
    pub id: String,
    /// stays the same for this monitor on this port (its device path): what Settings remembers
    pub key: String,
    /// the monitor's own name ("DELL U2720Q"); empty when Windows doesn't know it
    pub name: String,
    /// a laptop's own screen
    pub internal: bool,
    pub bounds: Rect,
    pub work: Rect,
    /// monitor scale: DIP -> physical px (panel widths, cursor distances)
    pub scale: f64,
    /// scale of ChatDock's own pages' CSS px: the monitor scale times Windows' "Text size" (WebView2
    /// renders pages with both)
    pub ui: f64,
    pub hz: u32,
    pub primary: bool,
}

unsafe extern "system" fn monitor_cb(mon: HMONITOR, _hdc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
    let list = &mut *(data.0 as *mut Vec<Display>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(mon, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        let len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
        let id = String::from_utf16_lossy(&info.szDevice[..len]);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let hz = if EnumDisplaySettingsW(&HSTRING::from(id.as_str()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            dm.dmDisplayFrequency
        } else {
            60
        };
        list.push(Display {
            key: id.clone(),
            id,
            name: String::new(),
            internal: false,
            bounds: Rect::from_win(info.monitorInfo.rcMonitor),
            work: Rect::from_win(info.monitorInfo.rcWork),
            scale: dx as f64 / 96.0,
            ui: dx as f64 / 96.0 * text_scale(),
            hz: if hz > 1 { hz } else { 60 },
            primary: info.monitorInfo.dwFlags & 1 != 0,
        });
    }
    TRUE
}

static DISPLAYS: std::sync::Mutex<Option<(std::time::Instant, Vec<Display>)>> = std::sync::Mutex::new(None);

/// Self-test only: monitor layouts that aren't plugged in (to draw Settings' monitor map with).
/// Never set otherwise.
pub static TEST_DISPLAYS: std::sync::Mutex<Option<Vec<Display>>> = std::sync::Mutex::new(None);

impl Display {
    /// A made-up monitor for the self-test.
    pub fn test(n: u32, name: &str, internal: bool, (x, y, w, h): (i32, i32, i32, i32), primary: bool) -> Display {
        Display {
            id: format!(r"\\.\TESTDISPLAY{n}"),
            key: format!(r"\\?\display#test{n}#{name}"),
            name: name.to_string(),
            internal,
            bounds: Rect { x, y, w, h },
            work: Rect { x, y, w, h: h - if primary { 48 } else { 0 } },
            scale: 1.0,
            ui: 1.0,
            hz: 60,
            primary,
        }
    }
}

/// All monitors, primary first. Kept for a minute (the edge looks at them several times a second);
/// forget_displays() drops it as soon as Windows says something changed (WM_DISPLAYCHANGE,
/// WM_DPICHANGED, WM_SETTINGCHANGE).
pub fn displays() -> Vec<Display> {
    if let Some(list) = TEST_DISPLAYS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return list.clone();
    }
    let mut cache = DISPLAYS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = cache.as_ref() {
        if at.elapsed().as_millis() < 60_000 {
            return list.clone();
        }
    }
    let list = enum_displays();
    *cache = Some((std::time::Instant::now(), list.clone()));
    list
}

pub fn forget_displays() {
    *DISPLAYS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *TEXT_SCALE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *MONITOR_NAMES.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

static TEXT_SCALE: std::sync::Mutex<Option<f64>> = std::sync::Mutex::new(None);

/// Settings > Accessibility > Text size (1.0 - 2.25).
pub fn text_scale() -> f64 {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut cache = TEXT_SCALE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = *cache {
        return v;
    }
    let mut value = 0u32;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(r"Software\Microsoft\Accessibility"),
            &HSTRING::from("TextScaleFactor"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        )
        .is_ok()
    };
    let v = if ok && (100..=225).contains(&value) { value as f64 / 100.0 } else { 1.0 };
    *cache = Some(v);
    v
}

fn enum_displays() -> Vec<Display> {
    let mut list: Vec<Display> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(monitor_cb), LPARAM(&mut list as *mut Vec<Display> as isize));
    }
    let mut names = monitor_names();
    let known = names.as_deref().unwrap_or(&[]);
    let mut all_named = true;
    for d in &mut list {
        if let Some(m) = known.iter().find(|m| m.gdi.eq_ignore_ascii_case(&d.id)) {
            d.key = m.key.clone();
            d.name = m.name.clone();
            d.internal = m.internal;
        } else {
            all_named = false;
        }
    }
    if !all_named {
        *names = None; // Windows didn't answer for every monitor (e.g. mid-change): ask again next time
    }
    list.sort_by_key(|d| (!d.primary, d.bounds.x, d.bounds.y));
    list
}

struct MonitorName {
    gdi: String,
    key: String,
    name: String,
    internal: bool,
}

static MONITOR_NAMES: std::sync::Mutex<Option<Vec<MonitorName>>> = std::sync::Mutex::new(None);

fn wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

/// What Windows knows about each monitor beyond its GDI name: its own name, the device path that
/// stays the same, and whether it is built in. Asked once until the displays change.
fn monitor_names() -> std::sync::MutexGuard<'static, Option<Vec<MonitorName>>> {
    let mut cache = MONITOR_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if cache.is_none() {
        *cache = Some(query_monitor_names());
    }
    cache
}

fn query_monitor_names() -> Vec<MonitorName> {
    use windows::Win32::{
        Devices::Display::{
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
            DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
        },
        Foundation::ERROR_SUCCESS,
    };
    let mut out: Vec<MonitorName> = Vec::new();
    unsafe {
        // the layout can change between asking for the sizes and reading it: try again then
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::new();
        for _ in 0..3 {
            let (mut np, mut nm) = (0u32, 0u32);
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
                return out;
            }
            paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) == ERROR_SUCCESS {
                paths.truncate(np as usize);
                break;
            }
            paths.clear();
        }
        for p in &paths {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source.header.adapterId = p.sourceInfo.adapterId;
            source.header.id = p.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                continue;
            }
            let gdi = wide(&source.viewGdiDeviceName);
            if gdi.is_empty() || out.iter().any(|m| m.gdi == gdi) {
                continue; // duplicated screens share one source: the first one names it
            }
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            target.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            target.header.adapterId = p.targetInfo.adapterId;
            target.header.id = p.targetInfo.id;
            let named = DisplayConfigGetDeviceInfo(&mut target.header) == 0;
            let tech = if named { target.outputTechnology } else { p.targetInfo.outputTechnology };
            let internal = tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED;
            let path = if named { wide(&target.monitorDevicePath) } else { String::new() };
            let name = if named { wide(&target.monitorFriendlyDeviceName) } else { String::new() };
            out.push(MonitorName { key: if path.is_empty() { gdi.clone() } else { path.to_lowercase() }, gdi, name, internal });
        }
    }
    out
}

/// Text for the clipboard as Windows keeps it (UTF-16, ending in a 0).
pub fn clipboard_units(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Put text on the clipboard (the right-click menu's Copy, Copy link).
pub fn set_clipboard_text(text: &str) -> bool {
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            Ole::CF_UNICODETEXT,
        },
    };
    let units = clipboard_units(text);
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let mut ok = false;
        if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) {
            let p = GlobalLock(mem) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
                let _ = GlobalUnlock(mem);
                ok = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))).is_ok();
            }
            if !ok {
                let _ = GlobalFree(Some(mem)); // (the clipboard owns it once it took it)
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

/// The clipboard's text, if it holds text (the right-click menu's Paste).
pub fn clipboard_text() -> Option<String> {
    use windows::Win32::{
        Foundation::HGLOBAL,
        System::{
            DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard},
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Ole::CF_UNICODETEXT,
        },
    };
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() || OpenClipboard(None).is_err() {
            return None;
        }
        let mut out = None;
        if let Ok(h) = GetClipboardData(CF_UNICODETEXT.0 as u32) {
            let mem = HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u16;
            if !p.is_null() {
                let max = GlobalSize(mem) / 2;
                let units = std::slice::from_raw_parts(p, max);
                let end = units.iter().position(|&u| u == 0).unwrap_or(max);
                out = Some(String::from_utf16_lossy(&units[..end]));
                let _ = GlobalUnlock(mem);
            }
        }
        let _ = CloseClipboard();
        out
    }
}

/// Windows' build number and its "24H2"-style name (for a bug report).
pub fn windows_version() -> (u32, String) {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let read = |name: &str| -> String {
        let mut buf = vec![0u16; 64];
        let mut size = (buf.len() * 2) as u32;
        let ok = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
                Some(&mut size),
            )
        }
        .is_ok();
        if !ok {
            return String::new();
        }
        let len = (size as usize / 2).saturating_sub(1).min(buf.len());
        String::from_utf16_lossy(&buf[..len])
    };
    (read("CurrentBuild").parse().unwrap_or(0), read("DisplayVersion"))
}

#[cfg(test)]
mod clipboard_tests {
    #[test]
    fn clipboard_text_is_utf16_with_an_end() {
        assert_eq!(super::clipboard_units("ok"), vec![111, 107, 0]);
        let thai = super::clipboard_units("แชท");
        assert_eq!(thai.len(), 4);
        assert_eq!(String::from_utf16(&thai[..3]).unwrap(), "แชท");
    }
}
