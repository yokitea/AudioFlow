//! What the engine can actually see on this machine, so device and rate questions get an answer
//! instead of a guess. Run with:
//!
//!     cargo run -p audioflow-engine --example devices
use audioflow_engine::device::Devices;
use audioflow_engine::model::BitDepth;

fn main() {
    let d = match Devices::scan() {
        Ok(d) => d,
        Err(e) => {
            println!("device scan failed: {e}");
            return;
        }
    };
    println!(
        "{} output device(s), default {:?}",
        d.list.len(),
        d.default_id
    );
    for x in &d.list {
        println!(
            " {}{:<32} {:?}  id {:?}  rates {:?}  ch {:?}  fmts {:?}",
            if x.is_default { "*" } else { " " },
            x.name,
            x.host,
            x.id,
            x.rates,
            x.channels,
            x.formats
        );
    }

    // What the engine would actually do with a 192 kHz / 24 bit / stereo FLAC on each device. This
    // is the decision that turns the BIT-PERFECT lamp off, so it is worth being able to see.
    println!("\nplans for a 192 kHz 24-bit stereo source:");
    for x in d.list.iter().take(14) {
        match d.plan(&x.id, 192_000, 2, BitDepth::S24) {
            Ok(p) => println!(
                "  {:<34} -> {} Hz, {} ch, {}{}",
                x.name,
                p.rate,
                p.channels,
                p.sample_format,
                if p.needs_resample {
                    "  [RESAMPLE]"
                } else {
                    "  [native rate]"
                }
            ),
            Err(e) => println!("  {:<34} -> no usable config: {e}", x.name),
        }
    }
}
