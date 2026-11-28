//! Usage: capture_probe [--window <title substring>] [--secs N] [--fps N] [--no-thumbs]
use lumora_capture::{CaptureTarget, list_sources, start};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const OUT: &str = r"C:\Users\arday\AppData\Local\Temp\claude\30bbbaf13a2251db\6378c7d6-8604-4649-aa3f-4b2be73ff469\scratchpad\capture_probe.png";

#[derive(Default)]
struct Probe {
    n: u64,
    last: Option<Instant>,
    sum_gap: f64,
    max_gap: f64,
    dims: Vec<(u32, u32)>,
    saved: bool,
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1).cloned());
    let secs: u64 = arg("--secs").and_then(|s| s.parse().ok()).unwrap_or(5);
    let fps: u32 = arg("--fps").and_then(|s| s.parse().ok()).unwrap_or(60);
    let thumbs = !args.iter().any(|a| a == "--no-thumbs");

    let t = Instant::now();
    let sources = list_sources(thumbs)?;
    println!("list_sources(thumbnails={thumbs}) took {:?}, {} sources", t.elapsed(), sources.len());
    for s in &sources {
        let th = s
            .thumbnail
            .as_ref()
            .map(|t| format!("{}x{}", t.width, t.height))
            .unwrap_or("-".into());
        println!(
            "  {:?} | {} | app={} | {}x{} | primary={} | thumb={}",
            s.target, s.title, s.app_name, s.width, s.height, s.is_primary, th
        );
    }
    // Save a few thumbnails for visual inspection.
    for (i, s) in sources.iter().take(3).enumerate() {
        if let Some(th) = s.thumbnail.as_ref() {
            let p = OUT.replace("capture_probe.png", &format!("thumb{i}.png"));
            image::save_buffer(&p, &th.rgba, th.width, th.height, image::ColorType::Rgba8)?;
        }
    }

    let window_arg = arg("--window");
    let target = match &window_arg {
        Some(sub) => sources
            .iter()
            .find(|s| {
                matches!(s.target, CaptureTarget::Window(_))
                    && s.title.to_lowercase().contains(&sub.to_lowercase())
            })
            .map(|s| s.target)
            .ok_or_else(|| anyhow::anyhow!("no window matching {sub}"))?,
        None => sources
            .iter()
            .find(|s| s.is_primary)
            .map(|s| s.target)
            .ok_or_else(|| anyhow::anyhow!("no monitor"))?,
    };
    println!("capturing {target:?} for {secs}s at {fps} fps");

    let probe = Arc::new(Mutex::new(Probe::default()));
    let p2 = probe.clone();
    let closed = Arc::new(Mutex::new(false));
    let c2 = closed.clone();
    let out = if window_arg.is_some() {
        OUT.replace("capture_probe", "capture_probe_window")
    } else {
        OUT.to_string()
    };
    let session = start(
        target,
        fps,
        move |f| {
            let now = Instant::now();
            let mut p = p2.lock().unwrap();
            if let Some(l) = p.last {
                let g = now.duration_since(l).as_secs_f64() * 1000.0;
                p.sum_gap += g;
                p.max_gap = p.max_gap.max(g);
            }
            p.last = Some(now);
            p.n += 1;
            if p.dims.last() != Some(&(f.width, f.height)) {
                p.dims.push((f.width, f.height));
            }
            if !p.saved && p.n == 30 {
                p.saved = true;
                let mut rgba = Vec::with_capacity((f.width * f.height * 4) as usize);
                for row in f.data.chunks_exact(f.stride as usize) {
                    for px in row[..f.width as usize * 4].as_chunks::<4>().0 {
                        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                    }
                }
                let _ = image::save_buffer(&out, &rgba, f.width, f.height, image::ColorType::Rgba8);
            }
        },
        move || *c2.lock().unwrap() = true,
    )?;
    std::thread::sleep(Duration::from_secs(secs));
    let st = session.stats();
    let t = Instant::now();
    session.stop();
    println!("stop took {:?}", t.elapsed());
    let p = probe.lock().unwrap();
    println!(
        "frames={} fps={:.1} avg_gap={:.2}ms max_gap={:.2}ms dims={:?} closed={}",
        p.n,
        p.n as f64 / secs as f64,
        p.sum_gap / (p.n.max(2) - 1) as f64,
        p.max_gap,
        p.dims,
        closed.lock().unwrap()
    );
    println!(
        "readback avg={}us max={}us (frames={})",
        st.avg_readback_us, st.max_readback_us, st.frames
    );
    Ok(())
}
