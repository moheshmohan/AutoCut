//! What an Insta360 recording says about its lenses: the `offset` calibration and the factory's
//! lens model (docs/360-video.md). Reads the file, changes nothing, and leaves out the camera's
//! serial number:
//!
//! ```text
//! cargo run -p filmcraft-isobmff --example insta360_lenses -- recording.insv
//! ```

use filmcraft_isobmff::insta360::{parse_factory_lens, parse_offset, read_info};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: insta360_lenses recording.insv")?;
    let info = read_info(&std::fs::File::open(&path)?).ok_or("no Insta360 metadata in this file")?;
    println!("{} {}, one lens's picture {:?}", info.camera, info.firmware, info.lens_size);
    println!("offset: {}", info.offset);
    if let Some(o) = parse_offset(&info.offset) {
        for (k, l) in o.lenses.iter().enumerate() {
            // shares of the lens's own square, as the lens mapping uses them
            let side = o.canvas.1;
            let share = |v: f64| v / side;
            println!("  lens {k} (video track {}): centre {:.5} {:.5}, radius {:.5}", k + 1, share(l.cx - k as f64 * side), share(l.cy), share(l.radius));
        }
    }
    println!("factory lens model (field 54): {}", if info.factory_lens.is_empty() { "none" } else { &info.factory_lens });
    match parse_factory_lens(&info.factory_lens) {
        Some(lenses) => {
            for (k, l) in lenses.iter().enumerate() {
                let c = l.centre(k);
                println!("  lens {k}: centre {:.5} {:.5}, focal lengths {:.5} {:.5}, xi {}", c[0], c[1], l.fx / l.canvas.1, l.fy / l.canvas.1, l.xi);
            }
        }
        None => println!("  not one AutoCut can use"),
    }
    for m in info.lens_models.iter().filter(|m| **m != info.factory_lens) {
        println!("another lens model: {m}");
    }
    Ok(())
}
