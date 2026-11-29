//! Feed a recorded caller track (8 kHz s16le) to a fresh answering faxd
//! session from an offset, printing its phases: a failed call, replayed.
//! replay FILE OFFSET_SECONDS
use faxd::Session;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let bytes = std::fs::read(&a[1]).unwrap();
    let off: f64 = a[2].parse().unwrap();
    let x: Vec<i16> = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let mut s = Session::answer("5551000", true);
    let start = (off * 8000.0) as usize;
    let mut last = String::new();
    for (n, f) in x[start.min(x.len())..].chunks(160).enumerate() {
        s.frame(f);
        let t = off + n as f64 * 0.02;
        if std::env::var("EX").is_ok() {
            // exchange needs &mut: done below through a raw clone of nothing
        }
        let c = s.call();
        if std::env::var_os("ROWS").is_some() && t > 14.3 && t < 16.3 && n % 2 == 0 {
            println!("   rec {t:6.2} carrier={} reception={:?} resid={:?} lines={} {:?}",
                c.carrier(), c.reception().map(|v| (v * 100.0).round() / 100.0),
                c.residual_error().map(|v| (v * 1000.0).round() / 1000.0), c.lines_received(),
                c.v34_rows().iter().filter(|r| ["phase","state","primary","receiver","lock","data"].iter().any(|k| r.0.to_lowercase().contains(k))).collect::<Vec<_>>());
        }
        for e in s.call_mut().take_exchange() {
            println!("   rec {t:6.2} frame {:?} {}", e.frame, if e.ours { "sent" } else { "HEARD" });
        }
        let p = s.call().phase_name().to_owned();
        if p != last {
            println!("{:6.2} s (rec {:6.2}) {p}", n as f64 * 0.02, off + n as f64 * 0.02);
            last = p;
        }
    }
    println!("{:?} trouble={:?}", s.results(), s.call().trouble());
    for r in s.call().v34_rows() { println!("  row {r:?}"); }
}
