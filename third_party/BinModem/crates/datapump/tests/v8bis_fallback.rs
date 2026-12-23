//! How long the answering end's V.8 bis waits for a caller that has none
//! before it gives way to ordinary V.8. Measured on the wire, not asserted
//! from the constants: the wait runs from the CRe, and the 400 ms of silence
//! before it is not part of it.

use datapump::v8bis::{Answerer,Output,V8BIS_GIVE_UP};
use v8::{Modulation,Modulations};

const CRe_SENT: &str = "V.8 bis: capabilities request sent";

/// Seconds from the CRe going out until the offering gives up, i.e. until
/// ordinary V.8 runs. `None` if the caller never got a CRe out, or if the
/// offering was selected rather than given up on.
fn wait_after_cre(offer: fn(f64,Modulations,bool,bool)->Answerer)->Option<f64> {
    const FS: f64 = 8000.0;
    let modes = Modulations::of(&[Modulation::V34Duplex,Modulation::V32bis,Modulation::V22bis]);
    let mut a = offer(FS,modes,true,true);
    let mut since_cre = None;
    let mut sent_at = None;
    for i in 0..(FS*20.0) as usize {
        let out = a.step(0.0);
        let phase = a.phase();
        if phase == CRe_SENT {
            if sent_at.is_none() { sent_at = Some(i); }
            since_cre = Some(i - sent_at.unwrap());
        }
        match out {
            Output::Sample(_)=>{}
            // Anything other than a give-up means the caller answered.
            Output::Fallback=>return since_cre.map(|s| s as f64/FS),
            _=>return None,
        }
    }
    None
}

#[test]
fn a_caller_with_no_v8bis_reaches_v8_after_three_seconds() {
    // The live configuration is V90_K56=1 with --v90, so the K56flex offering
    // is the one that runs on a call. Both offerings wait the same, so a
    // caller with no V.8 bis reaches V.8 at the same point either way.
    let k56 = wait_after_cre(Answerer::offering_k56);
    let plain = wait_after_cre(Answerer::offering);
    eprintln!("V.8bis give-up from the CRe: K56flex {k56:?} s, plain {plain:?} s");
    // The station counts whole samples and gives up on the first sample whose
    // wait reaches the target, so allow a single sample either side.
    let want = (V8BIS_GIVE_UP * 8000.0) as isize;
    for (which, got) in [("K56flex", k56), ("plain", plain)] {
        let samples = got.unwrap_or_else(|| panic!("the {which} offering never gave up")) * 8000.0;
        assert!((samples.round() as isize - want).abs() <= 1,
            "the {which} offering waited {} samples, not {V8BIS_GIVE_UP} s",
            samples.round() as isize);
    }
}