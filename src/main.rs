#![windows_subsystem = "windows"]
mod audio_ring;
mod av;
mod config;
mod pacer;
mod ring;
mod win;

use std::io::Write;
use std::sync::Mutex;

pub fn log(msg: &str) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock();
    println!("{msg}");
    let path = config::dir().join("clipplus.log");
    // Start over once the log passes 1 MB.
    let fresh = std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000);
    let f = std::fs::OpenOptions::new().create(true).write(true).append(!fresh).truncate(fresh).open(path);
    if let Ok(mut f) = f {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let _ = writeln!(f, "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {msg}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    unsafe {
        use windows::Win32::System::Console::*;
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    let _ = std::fs::create_dir_all(config::dir());
    std::panic::set_hook(Box::new(|p| log(&format!("crash: {p}"))));
    av::init();
    let code = match args.first().map(String::as_str) {
        Some("--settings") => win::ui::run(),
        Some("--selftest") => win::selftest::run(&args[1..]),
        Some("--background") => win::app::run(false),
        _ => win::app::run(true),
    };
    std::process::exit(code);
}
