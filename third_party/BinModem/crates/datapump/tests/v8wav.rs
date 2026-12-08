//! Read a captured call off disk and print what the answering end's own
//! receivers hear on it. Set `V8WAV` to the capture's path; without it the
//! test skips.
//!
//! Channel 0 of the capture is the line the answerer heard, so this is what
//! the far end sent it.

use std::fs;

/// One WAV channel, as f64 in [-1, 1]. 8 kHz, 16-bit, canonical header.
fn channel(path: &str, want: u8) -> Vec<f64> {
    let bytes = fs::read(path).expect("read the capture");
    assert_eq!(&bytes[0..4], b"RIFF", "not a WAV");
    assert_eq!(&bytes[8..12], b"WAVE", "not a WAV");
    let mut p = 12usize;
    let mut rate = 0u32;
    let mut bits = 0u16;
    let mut chans = 0u16;
    let mut data = None;
    while p + 8 <= bytes.len() {
        let id = &bytes[p..p + 4];
        let size = u32::from_le_bytes(bytes[p + 4..p + 8].try_into().unwrap()) as usize;
        let body = p + 8;
        match id {
            b"fmt " => {
                chans = u16::from_le_bytes(bytes[body + 2..body + 4].try_into().unwrap());
                rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().unwrap());
                bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().unwrap());
            }
            b"data" => data = Some((body, size)),
            _ => {}
        }
        p = body + size + (size & 1);
    }
    let (at, size) = data.expect("no data chunk");
    assert_eq!(bits, 16, "only 16-bit captures");
    assert_eq!(rate, 8000, "only 8 kHz captures");
    let n = size / 2;
    let mut out = Vec::with_capacity(n / chans as usize);
    for i in 0..n / chans as usize {
        let s = i * chans as usize + want as usize;
        out.push(i16::from_le_bytes(bytes[at + s * 2..at + s * 2 + 2].try_into().unwrap()) as f64
            / 32768.0);
    }
    out
}

#[test]
fn v8_octets_on_a_capture() {
    let path = std::env::var("V8WAV").unwrap_or_default();
    if path.is_empty() {
        eprintln!("V8WAV unset: skipping");
        return;
    }
    let sig = channel(&path, 0);
    // The answering end listens for CM and CJ on the low channel.
    let mut rx = datapump::bell103::Bell103Rx::with_tones(
        datapump::v8::LOW.0,
        datapump::v8::LOW.1,
        8000.0,
    );
    let mut decoder = v8::Decoder::new();
    let mut n = 0usize;
    for (i, s) in sig.iter().enumerate() {
        if let Some(byte) = rx.feed(*s) {
            n += 1;
            let heard = decoder.feed(byte);
            eprintln!(
                "{:8.3} s  {:02x}  {:?}",
                i as f64 / 8000.0,
                byte,
                heard
            );
        }
    }
    eprintln!("{} octets decoded", n);
}

/// The same capture through a whole answering V.8 modem, as the server runs
/// it after V.8bis selected K56flex: a fresh modem whose menu names no PCM
/// and no access, starting from V.8's quiet.
#[test]
fn answering_modem_on_a_capture() {
    let path = std::env::var("V8WAV").unwrap_or_default();
    if path.is_empty() {
        eprintln!("V8WAV unset: skipping");
        return;
    }
    let sig = channel(&path, 0);
    // What the server builds for a K56flex answer (crates/ffi/src/lib.rs
    // `v8_modem`): V.34 in the menu, and V.8bis offering K56flex.
    let mut menu = v8::Modulations::of(&[
        v8::Modulation::V22bis,
        v8::Modulation::V32bis,
        v8::Modulation::V23Duplex,
        v8::Modulation::V34Duplex,
    ]);
    let mut m = datapump::v8::Modem::new(
        datapump::v8::Role::Answering,
        v8::CallFunction::Data,
        menu,
        8000.0,
    );
    m = m.offering_k56_v8bis();
    let mut state = String::new();
    for (i, s) in sig.iter().enumerate() {
        let t = i as f64 / 8000.0;
        m.step(*s);
        let now = format!("{:?}", m.status());
        if now != state {
            eprintln!("{:8.3} s  state -> {}", t, now);
            state = now;
        }
    }
    eprintln!("end state {:?}", m.status());
}