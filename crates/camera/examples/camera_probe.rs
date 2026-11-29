#![allow(clippy::chunks_exact_to_as_chunks)]
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Stats {
    frames: u32,
    cb_time: Duration,
    sample: Option<lumora_proto::CapturedFrame>,
}

fn main() {
    {
        let (w, h) = (640usize, 360usize);
        let src = vec![100u8; w * h * 3 / 2];
        let mut dst = vec![0u8; w * h * 4];
        let t = Instant::now();
        for _ in 0..100 {
            lumora_camera::convert::nv12_to_bgra(&src, w, w * h, w, h, &mut dst);
        }
        println!("nv12->bgra 640x360: {:.3} ms/frame (dev build)", t.elapsed().as_secs_f64() * 10.0);
    }
    let cams = lumora_camera::list_cameras();
    println!("{} camera(s):", cams.len());
    for c in &cams {
        println!("  {} | {}", c.name, c.id);
    }
    let stats = Arc::new(Mutex::new(Stats {
        frames: 0,
        cb_time: Duration::ZERO,
        sample: None,
    }));
    let s2 = stats.clone();
    let session = match lumora_camera::start(
        cams.get(std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(0)).map(|c| c.id.as_str()),
        640,
        360,
        30,
        move |f| {
            let t = Instant::now();
            let mut g = s2.lock().unwrap();
            g.frames += 1;
            if g.frames == 1 { println!("first frame at {} us", f.timestamp_us); }
            if g.frames == 10 {
                g.sample = Some(f);
            }
            g.cb_time += t.elapsed();
        },
        |e| println!("ON_ERROR: {e}"),
    ) {
        Ok(s) => s,
        Err(e) => {
            println!("start failed: {e}");
            return;
        }
    };
    println!("resolution {:?}", session.resolution());
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_secs(8));
    let el = t0.elapsed().as_secs_f64();
    drop(session);
    let g = stats.lock().unwrap();
    println!("frames {} => {:.1} fps", g.frames, g.frames as f64 / el);
    if let Some(f) = &g.sample {
        let rgba: Vec<u8> = f
            .data
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0], 255])
            .collect();
        image::save_buffer(
            r"C:\Users\arday\AppData\Local\Temp\claude\30bbbaf13a2251db\6378c7d6-8604-4649-aa3f-4b2be73ff469\scratchpad\camera_probe.png",
            &rgba,
            f.width,
            f.height,
            image::ColorType::Rgba8,
        )
        .unwrap();
        println!("saved png");
    }
}
