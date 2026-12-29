//! WASAPI capture into an AudioRing: the game alone, everything on the PC, or the microphone.
use super::gpu::Err;
use super::now;
use crate::audio_ring::AudioRing;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use windows::core::{implement, Interface, Ref, Result, HRESULT};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VT_BLOB;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Process(u32),
    Desktop,
    Microphone,
}

pub struct AudioCapture {
    pub ring: Arc<Mutex<AudioRing>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AudioCapture {
    pub fn start(source: Source, seconds: u32) -> Self {
        let ring = Arc::new(Mutex::new(AudioRing::new(seconds)));
        let stop = Arc::new(AtomicBool::new(false));
        let (r, s) = (ring.clone(), stop.clone());
        let thread = std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut source = source;
            // Unplugged headsets and changed default devices end the stream; just reopen it.
            while !s.load(Ordering::Relaxed) {
                if let Err(e) = run(source, &r, &s) {
                    crate::log(&format!("audio {source:?}: {e}"));
                    if matches!(source, Source::Process(_)) {
                        crate::log("audio: falling back to all desktop sound");
                        source = Source::Desktop;
                    }
                }
                for _ in 0..20 {
                    if !s.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });
        AudioCapture { ring, stop, thread: Some(thread) }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(mpsc::Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

unsafe fn process_client(pid: u32) -> std::result::Result<IAudioClient, Err> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // The blob points at our stack, so it must never be freed by PropVariantClear.
    let prop = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB { cbSize: size_of_val(&params) as u32, pBlobData: &mut params as *mut _ as *mut u8 },
                },
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Done(tx).into();
    let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*prop), &handler)?;
    rx.recv_timeout(Duration::from_secs(5))?;
    let (mut hr, mut unk) = (HRESULT(0), None);
    op.GetActivateResult(&mut hr, &mut unk)?;
    hr.ok()?;
    Ok(unk.ok_or("no audio client")?.cast()?)
}

unsafe fn run(source: Source, ring: &Mutex<AudioRing>, stop: &AtomicBool) -> std::result::Result<(), Err> {
    let device = |flow| -> Result<IAudioClient> {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.GetDefaultAudioEndpoint(flow, eConsole)?.Activate(CLSCTX_ALL, None)
    };
    let convert = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    let (client, flags) = match source {
        Source::Process(pid) => (process_client(pid)?, AUDCLNT_STREAMFLAGS_LOOPBACK | convert),
        Source::Desktop => (device(eRender)?, AUDCLNT_STREAMFLAGS_LOOPBACK | convert),
        Source::Microphone => (device(eCapture)?, convert),
    };
    let fmt = WAVEFORMATEX { wFormatTag: 3, nChannels: 2, nSamplesPerSec: 48_000, nAvgBytesPerSec: 384_000, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)?;
    let cap: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    crate::log(&format!("audio: recording {source:?}"));
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(10));
        while cap.GetNextPacketSize()? > 0 {
            let (mut data, mut n, mut fl, mut qpc) = (std::ptr::null_mut(), 0, 0, 0u64);
            cap.GetBuffer(&mut data, &mut n, &mut fl, None, Some(&mut qpc))?;
            let bad_ts = fl & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 || qpc == 0;
            let ts = if bad_ts { now() - n as i64 * 10_000_000 / 48_000 } else { qpc as i64 };
            if fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                ring.lock().unwrap().write(ts, &vec![0.0; n as usize * 2]);
            } else {
                ring.lock().unwrap().write(ts, std::slice::from_raw_parts(data as *const f32, n as usize * 2));
            }
            cap.ReleaseBuffer(n)?;
        }
    }
    let _ = client.Stop();
    Ok(())
}
