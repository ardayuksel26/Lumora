#![allow(clippy::collapsible_if, clippy::chunks_exact_to_as_chunks, clippy::zombie_processes)]
//! Manual verification of lumora-audio. Run: `cargo run -p lumora-audio --example audio_probe`
//! (needs `ffplay` on PATH for the loopback inclusion/exclusion checks).

use lumora_audio::*;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Sine {
    phase: f32,
    freq: f32,
    amp: f32,
}

impl PlaybackSource for Sine {
    fn fill(&mut self, out: &mut [f32]) {
        let step = 2.0 * std::f32::consts::PI * self.freq / 48000.0;
        for f in out.chunks_exact_mut(2) {
            let v = self.phase.sin() * self.amp;
            f[0] = v;
            f[1] = v;
            self.phase += step;
            if self.phase > 2.0 * std::f32::consts::PI {
                self.phase -= 2.0 * std::f32::consts::PI;
            }
        }
    }
}

/// Amplitude of `freq` in interleaved-stereo `pcm` (left channel), via Goertzel.
fn tone_amp(pcm: &[f32], freq: f32) -> f32 {
    let l: Vec<f32> = pcm.chunks_exact(2).map(|f| f[0]).collect();
    if l.is_empty() {
        return 0.0;
    }
    let w = 2.0 * std::f32::consts::PI * freq / 48000.0;
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f32, 0.0f32);
    for &x in &l {
        let s = x + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = s1 * s1 + s2 * s2 - c * s1 * s2;
    2.0 * power.max(0.0).sqrt() / l.len() as f32
}

fn rms(pcm: &[f32]) -> f32 {
    if pcm.is_empty() {
        return 0.0;
    }
    (pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len() as f32).sqrt()
}

fn ffplay(freq: u32, secs: u32, window: bool) -> Child {
    let mut c = Command::new("ffplay");
    if !window {
        c.arg("-nodisp");
    }
    c.args(["-autoexit", "-loglevel", "quiet", "-f", "lavfi", "-i"])
        .arg(format!("sine=frequency={freq}:duration={secs}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c.spawn().expect("ffplay not found on PATH")
}

/// Start ffplay detached from our process tree: `cmd /c start /B` exits right away, so ffplay is an
/// orphan whose parent (cmd) is gone. (A direct child would be excluded by `SystemExceptSelf`,
/// which excludes our whole process tree -- that is the intended behaviour.)
fn ffplay_orphan(freq: u32, secs: u32) {
    let _ = Command::new("cmd")
        .args(["/c", "start", "", "/B", "ffplay", "-nodisp", "-autoexit", "-loglevel", "quiet", "-f", "lavfi", "-i"])
        .arg(format!("sine=frequency={freq}:duration={secs}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn kill_ffplay_orphan(freq: u32) {
    let script = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='ffplay.exe'\" | Where-Object {{ $_.CommandLine -like '*frequency={freq}:*' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}"
    );
    let _ = Command::new("powershell").args(["-NoProfile", "-Command", &script]).output();
}

#[cfg(windows)]
fn find_window(pid: u32, timeout: Duration) -> Option<u64> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::core::BOOL;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    struct St {
        pid: u32,
        found: u64,
    }
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        let st = unsafe { &mut *(l.0 as *mut St) };
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
        if p == st.pid && unsafe { IsWindowVisible(h) }.as_bool() {
            st.found = h.0 as usize as u64;
            return false.into();
        }
        true.into()
    }
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        let mut st = St { pid, found: 0 };
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut st as *mut _ as isize));
        }
        if st.found != 0 {
            return Some(st.found);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

struct Capture {
    pcm: Arc<Mutex<Vec<f32>>>,
    packets: Arc<AtomicU64>,
    stamps: Arc<Mutex<Vec<(u64, usize)>>>,
    _session: LoopbackSession,
}

fn capture(target: LoopbackTarget) -> anyhow::Result<Capture> {
    let pcm = Arc::new(Mutex::new(Vec::new()));
    let packets = Arc::new(AtomicU64::new(0));
    let stamps = Arc::new(Mutex::new(Vec::new()));
    let (p2, k2, s2) = (pcm.clone(), packets.clone(), stamps.clone());
    let session = start_loopback(target, move |d, ts| {
        k2.fetch_add(1, Ordering::Relaxed);
        s2.lock().unwrap().push((ts, d.len() / 2));
        p2.lock().unwrap().extend_from_slice(d);
    })?;
    Ok(Capture { pcm, packets, stamps, _session: session })
}

fn report(name: &str, c: &Capture, freqs: &[f32]) {
    let pcm = c.pcm.lock().unwrap();
    let st = c.stamps.lock().unwrap();
    let span = match (st.first(), st.last()) {
        (Some(a), Some(b)) => (b.0 - a.0) as f64 / 1e6,
        _ => 0.0,
    };
    print!(
        "  [{name}] packets={} samples/ch={} rms={:.5} span={:.2}s",
        c.packets.load(Ordering::Relaxed),
        pcm.len() / 2,
        rms(&pcm),
        span
    );
    for f in freqs {
        print!("  amp@{}Hz={:.5}", f, tone_amp(&pcm, *f));
    }
    // coarse spectral peak
    let mut best = (0.0f32, 0.0f32);
    let mut f = 100.0;
    while f < 6000.0 {
        let a = tone_amp(&pcm, f);
        if a > best.0 {
            best = (a, f);
        }
        f += 10.0;
    }
    print!("  peak {:.0} Hz (amp {:.5})", best.1, best.0);
    println!();
}

fn main() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt().with_env_filter("lumora_audio=info").try_init();

    println!("== devices");
    let d = list_devices();
    println!("  inputs: {:?}\n  outputs: {:?}", d.inputs, d.outputs);
    println!("  default in: {:?}\n  default out: {:?}", d.default_input, d.default_output);

    println!("== DSP cost per 10 ms frame (dev build, dsp deps at opt-level 3)");
    for (aec, ns) in [(true, true), (true, false), (false, true), (false, false)] {
        let t = bench_dsp_frame(aec, ns, 1000);
        println!("  aec={aec} ns={ns}: {:.1} us/frame ({:.2}% of one core)", t.as_secs_f64() * 1e6, t.as_secs_f64() * 1e6 / 100.0);
    }

    println!("== engine");
    let stats = Arc::new(Mutex::new((0u32, 0u32, 0f32, 0u64, 0u32))); // frames, voice, max level, last ts, ts violations
    let st2 = stats.clone();
    let engine = AudioEngine::start(
        EngineConfig { vad_threshold: 0.0, ..Default::default() },
        move |f| {
            let mut s = st2.lock().unwrap();
            if f.samples.len() != 480 {
                s.4 += 1000;
            }
            s.0 += 1;
            if f.voice_active {
                s.1 += 1;
            }
            s.2 = s.2.max(f.level);
            if s.3 != 0 && f.timestamp_us <= s.3 {
                s.4 += 1;
            }
            s.3 = f.timestamp_us;
        },
    )?;
    let t0 = Instant::now();
    while stats.lock().unwrap().0 == 0 && t0.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(50));
    }
    println!(
        "  engine up; first mic frame after {:.1} s (mic driver init is slow on some machines)",
        t0.elapsed().as_secs_f32()
    );
    engine.set_mic_muted(true); // keep the speaker sine out of the mic stats
    engine.add_source(1, Box::new(Sine { phase: 0.0, freq: 440.0, amp: 0.3 }));
    std::thread::sleep(Duration::from_millis(2000));
    println!(
        "  sine playing 2 s: output_latency = {} us, source_level = {:.2}",
        engine.output_latency_us(),
        engine.source_level(1)
    );

    engine.remove_source(1);
    engine.set_mic_muted(false);
    println!("  capturing mic 3 s (silence is fine)...");
    std::thread::sleep(Duration::from_millis(3000));
    {
        let s = stats.lock().unwrap();
        println!(
            "  mic: frames={} (expect ~300) voice_active={} max_level={:.3} mic_level_now={:.3} ts_violations={}",
            s.0, s.1, s.2, engine.mic_level(), s.4
        );
    }
    engine.set_mic_muted(true);
    let before = stats.lock().unwrap().0;
    std::thread::sleep(Duration::from_millis(300));
    println!("  muted: frames delivered while muted = {}", stats.lock().unwrap().0 - before);
    engine.set_mic_muted(false);

    println!("== loopback: SystemExceptSelf, own 440 Hz sine playing, nothing else");
    engine.add_source(1, Box::new(Sine { phase: 0.0, freq: 440.0, amp: 0.3 }));
    {
        let c = capture(LoopbackTarget::SystemExceptSelf)?;
        std::thread::sleep(Duration::from_millis(3000));
        report("self only", &c, &[440.0, 880.0]);
    }

    println!("== loopback: SystemExceptSelf, own 440 Hz + orphan ffplay 880 Hz (880 must appear, 440 must not;");
    println!("   any other rms is whatever else the machine is playing)");
    {
        let c = capture(LoopbackTarget::SystemExceptSelf)?;
        std::thread::sleep(Duration::from_millis(500));
        ffplay_orphan(880, 5);
        std::thread::sleep(Duration::from_millis(5500));
        kill_ffplay_orphan(880);
        report("except self", &c, &[440.0, 880.0, 1000.0]);
    }

    println!("== loopback: Window(ffplay A: 1000 Hz window) while ffplay B plays 880 Hz and we play 440");
    {
        let mut a = ffplay(1000, 8, true);
        let mut b = ffplay(880, 8, false);
        let hwnd = find_window(a.id(), Duration::from_secs(5));
        match hwnd {
            None => println!("  ffplay window not found"),
            Some(h) => {
                println!("  ffplay A pid={} hwnd={h:#x}", a.id());
                let c = capture(LoopbackTarget::Window(h))?;
                std::thread::sleep(Duration::from_millis(4000));
                report("window A", &c, &[440.0, 880.0, 1000.0]);
            }
        }
        let _ = a.kill();
        let _ = b.kill();
        let _ = a.wait();
        let _ = b.wait();
    }

    println!("== loopback: silence / gap behaviour (Window of a process that is quiet)");
    {
        let mut a = ffplay(1000, 2, true);
        if let Some(h) = find_window(a.id(), Duration::from_secs(5)) {
            let c = capture(LoopbackTarget::Window(h))?;
            std::thread::sleep(Duration::from_millis(5000)); // 2 s of tone then 3 s of nothing
            report("gap test", &c, &[1000.0]);
            let st = c.stamps.lock().unwrap();
            if let (Some(a), Some(b)) = (st.first(), st.last()) {
                let n: usize = st.iter().map(|x| x.1).sum();
                println!(
                    "  timeline span {:.2}s vs audio duration {:.2}s (gaps keep timestamps right if span > duration)",
                    (b.0 - a.0) as f64 / 1e6,
                    n as f64 / 48000.0
                );
            }
        }
        let _ = a.kill();
        let _ = a.wait();
    }

    engine.remove_source(1);
    println!("== reconfigure (toggle only)");
    engine.reconfigure(EngineConfig { noise_suppression: false, echo_cancellation: false, vad_threshold: 0.5, ..Default::default() })?;
    println!("  ok");
    Ok(())
}
