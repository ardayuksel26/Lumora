//! WASAPI loopback capture of other applications' audio.
//!
//! Windows: process loopback (`ActivateAudioInterfaceAsync` with
//! `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`, Windows 10 2004+).
//! Other platforms: returns an error.

/// What to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackTarget {
    /// Only the audio of the process that owns this window (and its child processes).
    /// The value is an `HWND` as `u64` (same as `CaptureTarget::Window`).
    Window(u64),
    /// Everything played on the default output device EXCEPT this process.
    SystemExceptSelf,
}

#[cfg(windows)]
pub use win::{LoopbackSession, start_loopback};

#[cfg(not(windows))]
pub struct LoopbackSession;

#[cfg(not(windows))]
pub fn start_loopback(
    _target: LoopbackTarget,
    _on_pcm: impl FnMut(&[f32], u64) + Send + 'static,
) -> anyhow::Result<LoopbackSession> {
    Err(anyhow::anyhow!("bu platform henüz desteklenmiyor"))
}

#[cfg(windows)]
mod win {
    use super::LoopbackTarget;
    use anyhow::{Context, anyhow};
    use lumora_proto::media_clock_us;
    use std::mem::ManuallyDrop;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::thread::{self, JoinHandle};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
        AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
        ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
        IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
        IAudioCaptureClient, IAudioClient, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVEFORMATEX,
    };
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::Threading::{
        AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
        GetCurrentProcessId, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    };
    use windows::Win32::System::Variant::VT_BLOB;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    use windows::core::{IUnknown, Interface, Ref, implement, w};

    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

    struct SendHandle(HANDLE);
    unsafe impl Send for SendHandle {}
    unsafe impl Sync for SendHandle {}

    /// Dropping the session stops capture and joins the capture thread.
    pub struct LoopbackSession {
        stop: Arc<AtomicBool>,
        stop_event: Arc<SendHandle>,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for LoopbackSession {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            unsafe {
                let _ = SetEvent(self.stop_event.0);
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            unsafe {
                let _ = CloseHandle(self.stop_event.0);
            }
        }
    }

    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct Handler {
        event: HANDLE,
    }

    impl IActivateAudioInterfaceCompletionHandler_Impl for Handler_Impl {
        fn ActivateCompleted(
            &self,
            _op: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
        ) -> windows::core::Result<()> {
            unsafe { SetEvent(self.event) }
        }
    }

    /// Start capturing. `on_pcm` is called on the capture thread with interleaved stereo f32 48 kHz
    /// and the `media_clock_us` of the first sample. Nothing is delivered while the source is
    /// silent and WASAPI produces no packets; timestamps stay correct across such gaps.
    pub fn start_loopback(
        target: LoopbackTarget,
        on_pcm: impl FnMut(&[f32], u64) + Send + 'static,
    ) -> anyhow::Result<LoopbackSession> {
        let (pid, mode) = match target {
            LoopbackTarget::Window(hwnd) => {
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(HWND(hwnd as usize as *mut _), Some(&mut pid));
                }
                if pid == 0 {
                    return Err(anyhow!("pencere bir sürece çözümlenemedi (hwnd {hwnd:#x})"));
                }
                (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)
            }
            LoopbackTarget::SystemExceptSelf => {
                (unsafe { GetCurrentProcessId() }, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE)
            }
        };

        let stop = Arc::new(AtomicBool::new(false));
        let stop_event = Arc::new(SendHandle(unsafe {
            CreateEventW(None, true, false, None).context("CreateEventW")?
        }));
        let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<()>>();
        let (stop2, ev2) = (stop.clone(), stop_event.clone());
        let thread = thread::Builder::new()
            .name("lumora-loopback".into())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                capture_thread(pid, mode.0, on_pcm, stop2, ev2, ready_tx);
                unsafe { CoUninitialize() };
            })
            .context("loopback thread")?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(LoopbackSession { stop, stop_event, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                unsafe {
                    let _ = CloseHandle(stop_event.0);
                }
                Err(e)
            }
            Err(_) => Err(anyhow!("loopback thread died")),
        }
    }

    fn activate(pid: u32, mode: i32) -> anyhow::Result<IAudioClient> {
        unsafe {
            let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: windows::Win32::Media::Audio::PROCESS_LOOPBACK_MODE(mode),
                    },
                },
            };
            // PROPVARIANT has a Drop that would CoTaskMemFree the (stack) blob: never drop it.
            let pv = ManuallyDrop::new(PROPVARIANT {
                Anonymous: PROPVARIANT_0 {
                    Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                        vt: VT_BLOB,
                        wReserved1: 0,
                        wReserved2: 0,
                        wReserved3: 0,
                        Anonymous: PROPVARIANT_0_0_0 {
                            blob: BLOB {
                                cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                                pBlobData: &mut params as *mut _ as *mut u8,
                            },
                        },
                    }),
                },
            });
            let event = CreateEventW(None, false, false, None).context("CreateEventW")?;
            let handler: IActivateAudioInterfaceCompletionHandler = Handler { event }.into();
            let op = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*pv),
                &handler,
            )
            .context("ActivateAudioInterfaceAsync")?;
            let w = WaitForSingleObject(event, 5000);
            let _ = CloseHandle(event);
            if w != WAIT_OBJECT_0 {
                return Err(anyhow!("audio activation timed out"));
            }
            let mut hr = windows::core::HRESULT(0);
            let mut unk: Option<IUnknown> = None;
            op.GetActivateResult(&mut hr, &mut unk).context("GetActivateResult")?;
            hr.ok().context("process loopback activation (Windows 10 2004+ required)")?;
            unk.ok_or_else(|| anyhow!("no audio client"))?.cast::<IAudioClient>().context("cast IAudioClient")
        }
    }

    fn qpc_100ns() -> u64 {
        let (mut c, mut f) = (0i64, 0i64);
        unsafe {
            let _ = QueryPerformanceCounter(&mut c);
            let _ = QueryPerformanceFrequency(&mut f);
        }
        (c as u128 * 10_000_000 / f.max(1) as u128) as u64
    }

    fn setup(pid: u32, mode: i32) -> anyhow::Result<(IAudioClient, IAudioCaptureClient, HANDLE)> {
        unsafe {
            let client = activate(pid, mode)?;
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: 2,
                nSamplesPerSec: 48_000,
                nAvgBytesPerSec: 48_000 * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let base = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            let flags = base | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200_000, 0, &fmt, None)
                .context("IAudioClient::Initialize (loopback)")?;
            let event = CreateEventW(None, false, false, None).context("CreateEventW")?;
            client.SetEventHandle(event).context("SetEventHandle")?;
            let cap = client.GetService::<IAudioCaptureClient>().context("GetService(capture)")?;
            client.Start().context("Start")?;
            Ok((client, cap, event))
        }
    }

    fn capture_thread(
        pid: u32,
        mode: i32,
        mut on_pcm: impl FnMut(&[f32], u64),
        stop: Arc<AtomicBool>,
        stop_event: Arc<SendHandle>,
        ready: mpsc::Sender<anyhow::Result<()>>,
    ) {
        let (client, cap, event) = match setup(pid, mode) {
            Ok(x) => x,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        let _ = ready.send(Ok(()));
        let mut task = 0u32;
        let mmcss = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task).ok() };
        let handles = [stop_event.0, event];
        let mut zeros: Vec<f32> = Vec::new();
        'outer: while !stop.load(Ordering::SeqCst) {
            let r = unsafe { WaitForMultipleObjects(&handles, false, 20) };
            if r == WAIT_OBJECT_0 {
                break;
            }
            // Drain every pending packet (also on timeout: process loopback can be quiet-but-nonempty).
            loop {
                let frames_avail = match unsafe { cap.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(e) => {
                        tracing::warn!("loopback GetNextPacketSize: {e}");
                        break 'outer;
                    }
                };
                if frames_avail == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let (mut frames, mut flags, mut qpc) = (0u32, 0u32, 0u64);
                if let Err(e) = unsafe {
                    cap.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))
                } {
                    tracing::warn!("loopback GetBuffer: {e}");
                    break 'outer;
                }
                let n = frames as usize * 2;
                let now_us = media_clock_us();
                let ts = if qpc == 0 {
                    now_us
                } else {
                    now_us.saturating_sub(qpc_100ns().saturating_sub(qpc) / 10)
                };
                if flags & (AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32) != 0 {
                    tracing::debug!("loopback: data discontinuity");
                }
                if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                    zeros.clear();
                    zeros.resize(n, 0.0);
                    on_pcm(&zeros, ts);
                } else {
                    let pcm = unsafe { std::slice::from_raw_parts(data as *const f32, n) };
                    on_pcm(pcm, ts);
                }
                let _ = unsafe { cap.ReleaseBuffer(frames) };
            }
        }
        unsafe {
            let _ = client.Stop();
            let _ = CloseHandle(event);
            if let Some(h) = mmcss {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
        let _ = INFINITE;
    }
}
