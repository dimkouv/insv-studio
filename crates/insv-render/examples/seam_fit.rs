//! Prints the per-clip seam calibration: `seam_fit file.insv [file.insv…]`.

use std::sync::Arc;

fn main() {
    for path in std::env::args().skip(1) {
        let file = Arc::new(insv::Insv::open(&path).expect("open"));
        let start = std::time::Instant::now();
        let fit = insv_render::calibrate::fit(&file).expect("fit");
        let name = std::path::Path::new(&path).file_name().unwrap().to_string_lossy().into_owned();
        match fit {
            Some(f) => println!(
                "{name}: rot [{:.2} {:.2} {:.2}]° scale {:+.2}% centre [{:.1} {:.1}] px · residual {:.2}° from {} sectors ({:.2}s)",
                f.rotation_deg[0],
                f.rotation_deg[1],
                f.rotation_deg[2],
                f.scale * 100.0,
                f.centre[0],
                f.centre[1],
                f.residual_deg,
                f.samples,
                start.elapsed().as_secs_f64()
            ),
            None => println!("{name}: no fit (too little texture along the seam, or the calibration is too far off)"),
        }
    }
}
