pub mod app;
pub mod audio;
pub mod capture;
pub mod gpu;
pub mod pointer;
pub mod selftest;
pub mod session;
pub mod ui;

use std::sync::OnceLock;
use windows::Win32::Foundation::*;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Performance::*;
use windows::Win32::System::Threading::*;

/// The clock shared by video and audio: 100 ns units, same origin as capture timestamps.
pub fn now() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let f = *FREQ.get_or_init(|| {
        let mut f = 0;
        unsafe { QueryPerformanceFrequency(&mut f).unwrap() };
        f
    });
    let mut t = 0;
    unsafe { QueryPerformanceCounter(&mut t).unwrap() };
    (t as i128 * 10_000_000 / f as i128) as i64
}

/// Sleeps to an exact time without spinning a CPU core.
pub struct Sleeper(HANDLE, bool);

impl Sleeper {
    pub fn new() -> Self {
        unsafe {
            let all = TIMER_ALL_ACCESS.0;
            match CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, all) {
                Ok(h) => Sleeper(h, false),
                Err(_) => {
                    // Before Windows 10 1803: raise the global timer resolution instead.
                    timeBeginPeriod(1);
                    Sleeper(CreateWaitableTimerExW(None, None, 0, all).expect("timer"), true)
                }
            }
        }
    }
    pub fn until(&self, t: i64) {
        let wait = t - now();
        if wait > 0 {
            unsafe {
                if SetWaitableTimer(self.0, &-wait, 0, None, None, false).is_ok() {
                    WaitForSingleObject(self.0, 1000);
                }
            }
        }
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
            if self.1 {
                timeEndPeriod(1);
            }
        }
    }
}

pub fn raise_priority() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}
