//! The always-on part: tray icon, hotkey, and starting/stopping sessions as Minecraft comes and goes.
use super::capture::{find_game, GameWindow};
use super::session::Session;
use crate::config::{parse_hotkey, Config};
use crate::log;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: PCWSTR = w!("ClipPlusRecorder");
const WM_TRAY: u32 = WM_APP + 1;
const WM_SAVED: u32 = WM_APP + 2;
pub const WM_STATUS: u32 = WM_APP + 3;
pub const WM_SAVE: u32 = WM_APP + 4;
const HOTKEY: i32 = 1;

struct App {
    hwnd: HWND,
    cfg: Config,
    cfg_time: Option<std::time::SystemTime>,
    session: Option<Session>,
    error: Option<String>,
    retry_at: Instant,
    hotkey_ok: bool,
    saving: bool,
    shown: (u8, u64),
}

thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });

/// What the settings window shows; packed into one message reply.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Status {
    pub state: u8, // 0 waiting, 1 recording, 2 error
    pub hotkey_ok: bool,
    pub secs: u16,
    pub fps: u16,
    pub dropped: u16,
    pub ram_mb: u16,
}

impl Status {
    fn pack(self) -> isize {
        // Bit 62 marks a real answer, so an all-idle status isn't confused with "no reply".
        (1 << 62 | (self.state as u64 & 3) | (self.hotkey_ok as u64) << 2 | (self.secs as u64 & 0x3FF) << 3 | (self.fps as u64 & 0xFFF) << 13 | (self.dropped as u64) << 25 | (self.ram_mb as u64 & 0x3FFF) << 41) as isize
    }
    pub fn unpack(v: u64) -> Option<Self> {
        (v >> 62 & 1 == 1).then(|| Status {
            state: (v & 3) as u8,
            hotkey_ok: v >> 2 & 1 == 1,
            secs: (v >> 3 & 0x3FF) as u16,
            fps: (v >> 13 & 0xFFF) as u16,
            dropped: (v >> 25) as u16,
            ram_mb: (v >> 41 & 0x3FFF) as u16,
        })
    }
}

/// Short rising two-note chime, built in memory.
fn chime() -> &'static [u8] {
    static WAV: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    WAV.get_or_init(|| {
        let n = 48_000 * 18 / 100;
        let mut v = Vec::with_capacity(44 + n * 2);
        v.extend(b"RIFF");
        v.extend((36 + n as u32 * 2).to_le_bytes());
        v.extend(b"WAVEfmt ");
        v.extend(16u32.to_le_bytes());
        for x in [1u16, 1] {
            v.extend(x.to_le_bytes());
        }
        v.extend(48_000u32.to_le_bytes());
        v.extend(96_000u32.to_le_bytes());
        for x in [2u16, 16] {
            v.extend(x.to_le_bytes());
        }
        v.extend(b"data");
        v.extend((n as u32 * 2).to_le_bytes());
        for i in 0..n {
            let t = i as f32 / 48_000.0;
            let (f, t0) = if t < 0.07 { (880.0, 0.0) } else { (1318.5, 0.07) };
            let env = (-(t - t0) * 28.0).exp() * ((t - t0) * 400.0).min(1.0);
            let s = (t * f * std::f32::consts::TAU).sin() * env * 0.22;
            v.extend(((s * 32767.0) as i16).to_le_bytes());
        }
        v
    })
}

fn wide_into(dst: &mut [u16], s: &str) {
    let max = dst.len() - 1;
    let mut n = 0;
    for (d, c) in dst[..max].iter_mut().zip(s.encode_utf16()) {
        *d = c;
        n += 1;
    }
    dst[n] = 0;
}

impl App {
    fn tray(&self, action: NOTIFY_ICON_MESSAGE, tip: &str, balloon: Option<(&str, &str)>) {
        unsafe {
            let mut d = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: 1, uCallbackMessage: WM_TRAY, ..Default::default() };
            d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            d.hIcon = LoadIconW(GetModuleHandleW(None).ok().map(Into::into), PCWSTR(1 as _)).unwrap_or_default();
            wide_into(&mut d.szTip, tip);
            if let Some((title, text)) = balloon {
                d.uFlags |= NIF_INFO;
                d.dwInfoFlags = NIIF_NOSOUND;
                wide_into(&mut d.szInfoTitle, title);
                wide_into(&mut d.szInfo, text);
            }
            let _ = Shell_NotifyIconW(action, &d);
        }
    }

    fn status(&self) -> Status {
        let mut s = Status { hotkey_ok: self.hotkey_ok, ..Default::default() };
        if let Some(x) = &self.session {
            let st = &x.stats;
            s.state = 1;
            s.secs = st.buffered_secs.load(Relaxed) as u16;
            s.fps = st.source_fps.load(Relaxed).min(4000) as u16;
            s.dropped = st.dropped.load(Relaxed).min(u16::MAX as u64) as u16;
            s.ram_mb = st.ram_mb.load(Relaxed) as u16;
        } else if self.error.is_some() {
            s.state = 2;
        }
        s
    }

    fn apply_config(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY);
            let (mods, vk) = parse_hotkey(&self.cfg.hotkey).unwrap_or((0, 0x78));
            self.hotkey_ok = RegisterHotKey(Some(self.hwnd), HOTKEY, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, vk).is_ok();
            if !self.hotkey_ok {
                log(&format!("hotkey {} is taken by another program", self.cfg.hotkey));
            }
        }
        set_autostart(self.cfg.autostart);
    }

    /// Once a second: pick up new settings and follow the game.
    fn tick(&mut self) {
        let t = Config::modified();
        if t != self.cfg_time {
            self.cfg_time = t;
            let new = Config::load();
            if new != self.cfg {
                // Only settings that affect recording need the buffer thrown away.
                let strip = |c: &Config| Config { hotkey: String::new(), sound: false, autostart: false, ..c.clone() };
                if strip(&new) != strip(&self.cfg) {
                    self.session = None;
                    self.retry_at = Instant::now();
                }
                self.cfg = new;
                self.apply_config();
            }
        }
        if let Some(s) = &self.session {
            let failed = s.error.lock().unwrap().clone();
            if failed.is_some() || !s.game.is_some_and(|g| g.alive()) {
                if failed.is_none() {
                    log("Minecraft closed");
                }
                self.fail(failed);
            }
        }
        if self.session.is_none() && Instant::now() >= self.retry_at {
            if let Some(g) = find_game() {
                self.begin(g);
            } else {
                self.error = None;
            }
        }
        let st = self.status();
        if self.shown != (st.state, 0) {
            self.shown = (st.state, 0);
            self.tray(NIM_MODIFY, ["Clip+: waiting for Minecraft", "Clip+: ready to clip", "Clip+: can't record, open settings"][st.state as usize], None);
        }
    }

    fn fail(&mut self, e: Option<String>) {
        self.session = None;
        if e.is_some() {
            self.retry_at = Instant::now() + Duration::from_secs(15);
        }
        self.error = e;
    }

    fn begin(&mut self, g: GameWindow) {
        log("Minecraft found");
        match Session::start(&self.cfg, Some(g)) {
            Ok(s) => {
                self.session = Some(s);
                self.error = None;
            }
            Err(e) => {
                log(&format!("can't record: {e}"));
                self.fail(Some(e.to_string()));
            }
        }
    }

    fn save(&mut self) {
        if self.saving {
            return;
        }
        let Some(s) = &self.session else {
            self.tray(NIM_MODIFY, "Clip+: waiting for Minecraft", Some(("Nothing to clip", "Start Minecraft first.")));
            return;
        };
        if self.cfg.sound {
            let wav = chime();
            unsafe {
                let _ = PlaySoundW(PCWSTR(wav.as_ptr() as _), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
            }
        }
        self.saving = true;
        let (job, hwnd) = (s.saver(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            let r: Box<Result<PathBuf, String>> = Box::new(job().map_err(|e| e.to_string()));
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_SAVED, WPARAM(0), LPARAM(Box::into_raw(r) as isize));
            }
        });
    }

    fn saved(&mut self, r: Result<PathBuf, String>) {
        self.saving = false;
        match r {
            Ok(p) => {
                log(&format!("saved {}", p.display()));
                let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                self.tray(NIM_MODIFY, "Clip+: ready to clip", Some(("Clip saved", &name)));
            }
            Err(e) => {
                log(&format!("saving failed: {e}"));
                self.tray(NIM_MODIFY, "Clip+", Some(("Clip not saved", &e)));
                unsafe {
                    let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONERROR);
                }
            }
        }
    }
}

fn set_autostart(on: bool) {
    unsafe {
        let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        if on {
            let exe = std::env::current_exe().unwrap_or_default();
            let v: Vec<u16> = format!("\"{}\" --background", exe.display()).encode_utf16().chain([0]).collect();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, key, w!("ClipPlus"), REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, w!("ClipPlus"));
        }
    }
}

pub fn open_settings() {
    unsafe {
        if let Ok(h) = FindWindowW(None, w!("Clip+ Settings")) {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
            return;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--settings").spawn();
    }
}

pub fn open_path(p: &std::path::Path) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(p.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

fn with_app(f: impl FnOnce(&mut App)) {
    APP.with(|a| {
        if let Ok(mut a) = a.try_borrow_mut() {
            if let Some(a) = a.as_mut() {
                f(a)
            }
        }
    })
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => with_app(|a| a.tick()),
        WM_HOTKEY | WM_SAVE => with_app(|a| a.save()),
        WM_SAVED => {
            let r = Box::from_raw(lp.0 as *mut Result<PathBuf, String>);
            with_app(|a| a.saved(*r));
        }
        WM_STATUS => {
            let mut v = 0;
            with_app(|a| v = a.status().pack());
            return LRESULT(v);
        }
        WM_TRAY => match lp.0 as u32 {
            WM_LBUTTONUP => open_settings(),
            WM_RBUTTONUP => {
                if let Ok(m) = CreatePopupMenu() {
                    let _ = AppendMenuW(m, MF_STRING, 1, w!("Save clip now"));
                    let _ = AppendMenuW(m, MF_STRING, 2, w!("Open clips folder"));
                    let _ = AppendMenuW(m, MF_STRING, 3, w!("Settings"));
                    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
                    let _ = AppendMenuW(m, MF_STRING, 4, w!("Quit Clip+"));
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let _ = SetForegroundWindow(hwnd); // or the menu won't close on an outside click
                    let pick = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
                    let _ = DestroyMenu(m);
                    match pick.0 {
                        1 => with_app(|a| a.save()),
                        2 => {
                            let folder = Config::load().folder;
                            let _ = std::fs::create_dir_all(&folder);
                            open_path(&folder);
                        }
                        3 => open_settings(),
                        4 => {
                            let _ = DestroyWindow(hwnd);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        },
        WM_DESTROY => {
            with_app(|a| {
                a.tray(NIM_DELETE, "", None);
                a.session = None;
            });
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

pub fn run(show_settings: bool) -> i32 {
    unsafe {
        let _mutex = CreateMutexW(None, true, w!("ClipPlusSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            open_settings();
            return 0;
        }
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let inst = GetModuleHandleW(None).unwrap();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: CLASS, ..Default::default() });
        let hwnd = match CreateWindowExW(Default::default(), CLASS, w!("Clip+ Recorder"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(inst.into()), None) {
            Ok(h) => h,
            Err(e) => {
                log(&format!("can't start: {e}"));
                return 1;
            }
        };
        log(&format!("Clip+ {} started", env!("CARGO_PKG_VERSION")));
        let mut app = App {
            hwnd,
            cfg: Config::load(),
            cfg_time: Config::modified(),
            session: None,
            error: None,
            retry_at: Instant::now(),
            hotkey_ok: false,
            saving: false,
            shown: (0, 0),
        };
        app.apply_config();
        app.tray(NIM_ADD, "Clip+: waiting for Minecraft", None);
        APP.with(|a| *a.borrow_mut() = Some(app));
        SetTimer(Some(hwnd), 1, 1000, None);
        if show_settings {
            open_settings();
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::Status;
    #[test]
    fn status_survives_packing() {
        let s = Status { state: 2, hotkey_ok: true, secs: 300, fps: 999, dropped: 40_000, ram_mb: 8192 };
        assert_eq!(Status::unpack(s.pack() as u64), Some(s));
        assert_eq!(Status::unpack(0), None);
    }
}
