//! Decodes every frame of both lenses as fast as possible and reports throughput.
use std::{sync::Arc, time::Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: decode_bench <file.insv>")?;
    let file = Arc::new(insv::Insv::open(path)?);
    let mut player = insv_decode::Player::new(file)?;
    let n = player.frame_count;
    // Wait for the initial seek frame, then play everything.
    let first = loop {
        if let Some(f) = player.try_next() {
            break f?;
        }
    };
    {
        let lock = first.lenses[0].lock();
        println!(
            "frame: {}x{} Y (stride {}), {}x{} UV",
            lock.planes[0].width, lock.planes[0].height, lock.planes[0].bytes_per_row, lock.planes[1].width, lock.planes[1].height
        );
    }
    player.set_playing(true);
    let t = Instant::now();
    let mut got = 1;
    while got < n {
        if let Some(f) = player.try_next() {
            f?;
            got += 1;
        } else {
            std::thread::yield_now();
        }
    }
    let s = t.elapsed().as_secs_f64();
    println!("decoded {n} frame pairs in {s:.2}s = {:.1} fps (2 × 3840²), {:.1}x realtime", (n - 1) as f64 / s, (n - 1) as f64 / s / player.fps);

    let t = Instant::now();
    for i in [800, 100, 450, 31, 600] {
        player.seek(i);
        loop {
            if let Some(f) = player.try_next() {
                assert_eq!(f?.index, i);
                break;
            }
        }
    }
    println!("random seeks: {:.1} ms avg", t.elapsed().as_secs_f64() * 1000.0 / 5.0);
    Ok(())
}
