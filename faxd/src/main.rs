//! faxd: the V.90 server's fax answerer.
//!
//! Asterisk sends a call here (AudioSocket) once it hears a fax's calling
//! tone. Each connection is one fax call: BinModem's answering fax, V.34
//! half-duplex offered. Results go in `<dir>/<call id>.txt` (written first
//! with `status=RECEIVING`, which is how the dialplan knows this end took the
//! call), the black and white pages in `<dir>/<call id>.tif`, and every page,
//! greyscale and colour ones as JPEG, in `<dir>/<call id>.pdf`.
//!
//! ```text
//! faxd [--listen 127.0.0.1:9120] [--dir /monitor/fax] [--id "5551000"] [--no-v34]
//! faxd --send 127.0.0.1:9121 [--no-v34]   # a test sender: one test page
//! faxd --replay <dir>/<call id>.in.cap      # an answered call again, offline
//! ```
//!
//! With `FAXD_CAPTURE=<dir>`, each answered call's incoming audio is kept in
//! `<dir>/<call id>.in.cap`, frame by frame as it was fed to the answerer
//! (a little-endian u16 sample count, then the samples). The answerer is
//! deterministic, so `--replay` goes through the call exactly as it went.

use faxd::{call_id, tiff, Session};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const KIND_HANGUP: u8 = 0x00;
const KIND_UUID: u8 = 0x01;
const KIND_AUDIO: u8 = 0x10;
const KIND_ERROR: u8 = 0xff;

/// The longest a fax call may take, whatever it is doing.
const MOST: Duration = Duration::from_secs(30 * 60);
/// Line left running after the call ends, so the far end hears the last
/// frame through (its DCN, our MCF) before the line goes.
const TAIL: Duration = Duration::from_millis(600);
/// The answerer runs on the caller's audio, a frame out for each frame in.
/// If none comes for this long (a provider that stops sending in silence)
/// it carries on as if a frame of silence had come, rather than stall. Long
/// enough that ordinary jitter never puts silence into a page.
const GAP: Duration = Duration::from_millis(300);
/// The test sender keeps its own clock, as a telephone line does.
const TICK: Duration = Duration::from_millis(20);
const FRAME: usize = 160;

#[derive(Debug, Clone)]
struct Config {
    listen: String,
    dir: PathBuf,
    id: String,
    v34: bool,
    send: bool,
    /// Test sender: silence on the line for this long first, as a fax that
    /// sends no calling tone before it hears the answer.
    mute: f64,
}

fn main() {
    let mut cfg = Config {
        listen: "127.0.0.1:9120".into(),
        dir: "/monitor/fax".into(),
        id: "5551000".into(),
        v34: true,
        send: false,
        mute: 0.0,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => cfg.listen = args.next().expect("--listen ADDR"),
            "--send" => {
                cfg.listen = args.next().expect("--send ADDR");
                cfg.send = true;
            }
            "--dir" => cfg.dir = args.next().expect("--dir PATH").into(),
            "--id" => cfg.id = args.next().expect("--id TEXT"),
            "--no-v34" => cfg.v34 = false,
            "--replay" => {
                let path = args.next().expect("--replay FILE");
                std::process::exit(replay(&path, &cfg));
            }
            "--mute" => cfg.mute = args.next().and_then(|v| v.parse().ok()).expect("--mute SECONDS"),
            other => {
                eprintln!("faxd: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let listener = TcpListener::bind(&cfg.listen).unwrap_or_else(|e| {
        eprintln!("faxd: cannot listen on {}: {e}", cfg.listen);
        std::process::exit(1);
    });
    eprintln!(
        "faxd: {} on {} (V.34 {}), files in {}",
        if cfg.send { "test sender" } else { "fax answerer" },
        cfg.listen,
        if cfg.v34 { "offered" } else { "off" },
        cfg.dir.display()
    );
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let cfg = cfg.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve(stream, &cfg) {
                eprintln!("faxd: {e}");
            }
        });
    }
}

fn read_frame(s: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 3];
    s.read_exact(&mut head)?;
    let len = u16::from_be_bytes([head[1], head[2]]) as usize;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body)?;
    Ok((head[0], body))
}

fn write_frame(s: &mut TcpStream, kind: u8, body: &[u8]) -> std::io::Result<()> {
    let mut f = Vec::with_capacity(3 + body.len());
    f.push(kind);
    f.extend_from_slice(&(body.len() as u16).to_be_bytes());
    f.extend_from_slice(body);
    s.write_all(&f)
}

/// Write a file whole or not at all: a temporary name, then a rename, which
/// is also what wakes the PDF converter watching the folder.
fn put(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.part", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn results_text(rows: &[(&str, String)]) -> String {
    rows.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

fn serve(mut s: TcpStream, cfg: &Config) -> Result<(), String> {
    s.set_nodelay(true).ok();
    s.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let (kind, body) = read_frame(&mut s).map_err(|e| format!("no UUID: {e}"))?;
    if kind != KIND_UUID || body.len() != 16 {
        return Err(format!("expected the call's UUID first, got kind {kind:#x}"));
    }
    let uuid: [u8; 16] = body.try_into().unwrap();
    let id = call_id(&uuid);
    let name = id.clone().unwrap_or_else(|| uuid.iter().map(|b| format!("{b:02x}")).collect());
    let started = Instant::now();
    let mut session = if cfg.send {
        Session::originate(&cfg.id, vec![test_page()], cfg.v34)
    } else {
        Session::answer(&cfg.id, cfg.v34)
    };
    let txt = cfg.dir.join(format!("{name}.txt"));
    // The incoming audio, for --replay, when asked for.
    let mut capture = std::env::var_os("FAXD_CAPTURE").filter(|_| !cfg.send).and_then(|d| {
        let path = PathBuf::from(d).join(format!("{name}.in.cap"));
        std::fs::File::create(&path)
            .map_err(|e| eprintln!("faxd: call {name}: no capture, {}: {e}", path.display()))
            .ok()
            .map(std::io::BufWriter::new)
    });
    if !cfg.send && id.is_some() {
        put(&txt, b"engine=binmodem\nstatus=RECEIVING\n").map_err(|e| format!("{}: {e}", txt.display()))?;
    }
    eprintln!("faxd: call {name}: {}", if cfg.send { "sending a test page" } else { "answering" });
    let mut last_phase = String::new();
    let mut ended_at: Option<Instant> = None;
    let mut why = "the line closed";
    // Frames are read on their own thread, so waiting for one can time out
    // without ever splitting one.
    s.set_read_timeout(None).ok();
    let mut reader = s.try_clone().map_err(|e| format!("socket: {e}"))?;
    let (tx, rx) = std::sync::mpsc::channel::<(u8, Vec<u8>)>();
    std::thread::spawn(move || {
        while let Ok(f) = read_frame(&mut reader) {
            if tx.send(f).is_err() {
                break;
            }
        }
    });
    let mut heard: std::collections::VecDeque<i16> = std::collections::VecDeque::new();
    let mut next_tick = Instant::now() + TICK;
    let mut gaps = 0u32;
    loop {
        let wait = if cfg.send { next_tick.saturating_duration_since(Instant::now()) } else { GAP };
        let input: Option<Vec<i16>> = match rx.recv_timeout(wait) {
            Ok((KIND_AUDIO, body)) => {
                let samples = body.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]));
                if cfg.send {
                    heard.extend(samples);
                    // A second behind is a clock that will not catch up.
                    while heard.len() > 8000 {
                        heard.pop_front();
                    }
                    None
                } else {
                    Some(samples.collect())
                }
            }
            Ok((KIND_HANGUP, _)) => {
                why = "the caller hung up";
                break;
            }
            Ok((KIND_ERROR, _)) => {
                why = "Asterisk reported an error";
                break;
            }
            Ok(_) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if cfg.send {
                    next_tick += TICK;
                    Some((0..FRAME).map(|_| heard.pop_front().unwrap_or(0)).collect())
                } else {
                    gaps += 1;
                    if gaps == 1 || gaps.is_power_of_two() {
                        eprintln!("faxd: call {name}: no audio for {} ms, carrying on with silence ({gaps} so far)", GAP.as_millis());
                    }
                    Some(vec![0; FRAME])
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if let Some(input) = input {
            if let Some(cap) = capture.as_mut() {
                let mut rec = (input.len() as u16).to_le_bytes().to_vec();
                rec.extend(input.iter().flat_map(|v| v.to_le_bytes()));
                if cap.write_all(&rec).is_err() {
                    capture = None;
                }
            }
            let mut out = session.frame(&input);
            if cfg.send && started.elapsed().as_secs_f64() < cfg.mute {
                out.iter_mut().for_each(|v| *v = 0);
            }
            let bytes: Vec<u8> = out.iter().flat_map(|v| v.to_le_bytes()).collect();
            if write_frame(&mut s, KIND_AUDIO, &bytes).is_err() {
                break;
            }
        }
        let phase = session.call().phase_name().to_owned();
        if phase != last_phase {
            eprintln!("faxd: call {name}: {:6.2} s {phase}", started.elapsed().as_secs_f64());
            last_phase = phase;
        }
        if session.ended() && ended_at.is_none() {
            ended_at = Some(Instant::now());
        }
        if ended_at.is_some_and(|t| t.elapsed() >= TAIL) {
            why = "the fax call ended";
            let _ = write_frame(&mut s, KIND_HANGUP, &[]);
            break;
        }
        if started.elapsed() > MOST {
            why = "the call ran too long";
            let _ = write_frame(&mut s, KIND_HANGUP, &[]);
            break;
        }
    }
    if let Some(mut cap) = capture.take() {
        let _ = cap.flush();
    }
    let rows = session.results();
    eprintln!(
        "faxd: call {name}: {why} after {:.1} s: {}",
        started.elapsed().as_secs_f64(),
        rows.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
    );
    if cfg.send || id.is_none() {
        return Ok(());
    }
    // The pages first, then the results: the results' rename is what says
    // the call is over, and what wakes the PDF converter.
    let pages: Vec<_> = session.pages().iter().map(|(_, p)| p.clone()).collect();
    if !pages.is_empty() {
        let tif = cfg.dir.join(format!("{name}.tif"));
        put(&tif, &tiff(&pages)).map_err(|e| format!("{}: {e}", tif.display()))?;
    }
    // The PDF of every page, colour and greyscale ones too (the TIFF has the
    // black and white ones only). Written here, so the converter beside
    // faxd finds it already made.
    if let Some(pdf) = session.pdf() {
        let path = cfg.dir.join(format!("{name}.pdf"));
        put(&path, &pdf).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    put(&txt, results_text(&rows).as_bytes()).map_err(|e| format!("{}: {e}", txt.display()))?;
    Ok(())
}

/// Go through a captured call again: the same frames into a fresh answerer,
/// its phases as they change (time is the line's, from the frames), and how
/// it ended. Pages go in `--dir` as `replay.pdf` if any arrived.
fn replay(path: &str, cfg: &Config) -> i32 {
    let Ok(bytes) = std::fs::read(path) else {
        eprintln!("faxd: cannot read {path}");
        return 1;
    };
    let mut session = Session::answer(&cfg.id, cfg.v34);
    let (mut at, mut samples, mut last) = (0usize, 0usize, String::new());
    while at + 2 <= bytes.len() {
        let n = usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
        at += 2;
        let Some(body) = bytes.get(at..at + 2 * n) else { break };
        at += 2 * n;
        let frame: Vec<i16> = body.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        session.frame(&frame);
        samples += n;
        // Every T.30 frame either way, as it went.
        for x in session.call_mut().take_exchange() {
            println!("{:8.3} s   {} {:?}", samples as f64 / 8000.0, if x.ours { "sent " } else { "heard" }, x.frame);
        }
        let phase = session.call().phase_name().to_owned();
        if phase != last {
            println!("{:8.3} s {phase}", samples as f64 / 8000.0);
            last = phase;
        }
    }
    let rows = session.results();
    println!("{}", rows.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" "));
    if let Some(pdf) = session.pdf() {
        let out = cfg.dir.join("replay.pdf");
        if put(&out, &pdf).is_ok() {
            println!("pages in {}", out.display());
        }
    }
    0
}

/// A page for the test sender: a frame, a cross, and bands of text-like
/// strokes, so a page that arrives damaged looks it.
fn test_page() -> fax::page::Page {
    let w = fax::page::WIDTH;
    let h = 1100;
    let lines = (0..h)
        .map(|y| {
            (0..w)
                .map(|x| {
                    let border = !(40..w - 40).contains(&x) || !(40..h - 40).contains(&y);
                    let edge = (x == 40 || x == w - 41 || y == 40 || y == h - 41) && !border;
                    let d = (x as i64 * h as i64 - y as i64 * w as i64).abs() < (2 * w) as i64;
                    let e = ((w - x) as i64 * h as i64 - y as i64 * w as i64).abs() < (2 * w) as i64;
                    let band = y % 60 < 18 && (100..w - 100).contains(&x) && (x / 9 + y / 60) % 5 != 0 && y > 100 && y < 400;
                    edge || ((d || e) && y > 450) || band
                })
                .collect()
        })
        .collect();
    fax::page::Page { lines, resolution: fax::page::Resolution::Standard }
}
