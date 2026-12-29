//! Finds the Minecraft window and captures it with Windows.Graphics.Capture. Nothing is injected
//! into the game, so it can't crash it or upset an anti-cheat.
use super::gpu::{Err, Gpu};
use std::sync::{Arc, Mutex};
use windows::core::{factory, Interface, BOOL, PWSTR};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct GameWindow {
    pub hwnd: isize,
    pub pid: u32,
}

impl GameWindow {
    pub fn handle(&self) -> HWND {
        HWND(self.hwnd as _)
    }
    pub fn alive(&self) -> bool {
        unsafe { IsWindow(Some(self.handle())).as_bool() }
    }
}

fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        r.ok()?;
        let p = String::from_utf16_lossy(&buf[..n as usize]);
        Some(p.rsplit('\\').next()?.to_ascii_lowercase())
    }
}

/// Java Edition's window comes from GLFW (1.13 - 26.2), SDL (26.3 on) or LWJGL 2 (1.8.9 and older,
/// including most PvP clients). Launchers and mod installers are also Java, but use other classes.
pub fn is_game(process: &str, class: &str, title: &str) -> bool {
    match process {
        "javaw.exe" | "java.exe" => class.starts_with("GLFW") || class.starts_with("SDL") || class == "LWJGL",
        "minecraft.windows.exe" => title.starts_with("Minecraft"),
        // Bedrock from the Store before it became a normal desktop app.
        "applicationframehost.exe" => title == "Minecraft",
        _ => false,
    }
}

pub fn find_game() -> Option<GameWindow> {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        let found = &mut *(out.0 as *mut Option<GameWindow>);
        if !IsWindowVisible(hwnd).as_bool() {
            return true.into();
        }
        let mut class = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        let mut title = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut title) as usize;
        let title = String::from_utf16_lossy(&title[..n]);
        let maybe = class.starts_with("GLFW") || class.starts_with("SDL") || class == "LWJGL" || title.starts_with("Minecraft");
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if maybe && process_name(pid).is_some_and(|p| is_game(&p, &class, &title)) {
            *found = Some(GameWindow { hwnd: hwnd.0 as isize, pid });
            return false.into(); // topmost match wins
        }
        true.into()
    }
    let mut found = None;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

/// The drawable part of the window within the captured image: (left, top, width, height).
fn client_box(hwnd: HWND, tex: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return None;
        }
        let (mut frame, mut client, mut origin) = (RECT::default(), RECT::default(), POINT::default());
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut _ as _, size_of::<RECT>() as u32).ok()?;
        GetClientRect(hwnd, &mut client).ok()?;
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return None;
        }
        let l = (origin.x - frame.left).max(0) as u32;
        let t = (origin.y - frame.top).max(0) as u32;
        let w = (client.right.max(0) as u32).min(tex.0.saturating_sub(l));
        let h = (client.bottom.max(0) as u32).min(tex.1.saturating_sub(t));
        (w >= 160 && h >= 160).then_some((l, t, w, h))
    }
}

/// Direct3D devices are free-threaded; the WinRT wrapper just isn't marked as such.
struct AnyThread(IDirect3DDevice);
unsafe impl Send for AnyThread {}
impl AnyThread {
    fn get(&self) -> &IDirect3DDevice {
        &self.0
    }
}

/// Windows 11 wants this asked for before it will hide the yellow capture border.
fn allow_borderless() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok(op) = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless) {
            let _ = op.get();
        }
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
}

pub struct Capture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
}

impl Capture {
    pub fn start(gpu: Arc<Mutex<Gpu>>, game: GameWindow, show_cursor: bool) -> Result<Self, Err> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("this version of Windows can't capture windows (needs Windows 10 1903 or newer)".into());
        }
        unsafe {
            let dxgi: IDXGIDevice = gpu.lock().unwrap().device.cast()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(game.handle())?;
            let size = item.Size()?;
            let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format, 3, size)?;
            let session = pool.CreateCaptureSession(&item)?;
            // Each of these exists only on newer Windows builds; without them capture still works.
            allow_borderless();
            let _ = session.SetIsBorderRequired(false);
            // The default can cap capture near 60 fps, and values under 1 ms misbehave.
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 10_000 });

            // Keep Windows' hands off the cursor; see pointer.rs. Before Windows 10 2004 this can't be
            // turned off, and then Windows' own cursor is the one in the clip.
            let ours = session.SetIsCursorCaptureEnabled(false).is_ok();
            crate::log(if ours { "cursor: drawn by Clip+" } else { "cursor: drawn by Windows" });

            let hwnd = game.hwnd;
            let device = AnyThread(device);
            let current = Mutex::new(size);
            let token = pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, _>::new(move |p, _| {
                let mut cur = current.lock().unwrap(); // also keeps callbacks one at a time
                let Some(p) = p.as_ref() else { return Ok(()) };
                while let Ok(frame) = p.TryGetNextFrame() {
                    let ts = frame.SystemRelativeTime()?.Duration;
                    let content = frame.ContentSize()?;
                    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                    let tex: ID3D11Texture2D = access.GetInterface()?;
                    let mut d = D3D11_TEXTURE2D_DESC::default();
                    tex.GetDesc(&mut d);
                    if content != *cur {
                        // Window was resized; this frame is cropped or padded, so skip it.
                        *cur = content;
                        drop(frame);
                        p.Recreate(device.get(), format, 3, content)?;
                        break;
                    }
                    if let Some((l, t, w, h)) = client_box(HWND(hwnd as _), (d.Width, d.Height)) {
                        let pointer = (ours && show_cursor).then(|| super::pointer::sample(HWND(hwnd as _))).flatten();
                        gpu.lock().unwrap().offer(&tex, (l, t), (w, h), ts, pointer)?;
                    }
                    let _ = frame.Close();
                }
                Ok(())
            }))?;
            session.StartCapture()?;
            Ok(Capture { pool, session, token })
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::is_game;
    #[test]
    fn recognises_the_game_but_not_launchers() {
        assert!(is_game("javaw.exe", "GLFW30", "Minecraft 1.21.4"));
        assert!(is_game("javaw.exe", "SDL_app", "Minecraft 26.3"));
        assert!(is_game("javaw.exe", "LWJGL", "Lunar Client 1.8.9"));
        assert!(is_game("minecraft.windows.exe", "Bedrock", "Minecraft"));
        assert!(!is_game("javaw.exe", "SunAwtFrame", "Minecraft Launcher"));
        assert!(!is_game("chrome.exe", "Chrome_WidgetWin_1", "Minecraft - YouTube"));
    }
}
