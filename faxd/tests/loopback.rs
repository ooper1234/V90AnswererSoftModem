//! Two faxd sessions, a sender and the answerer, over an 8 kHz line in 20 ms
//! frames with a delay each way: the path a call takes through Asterisk.

use fax::call::Phase;
use fax::page::{Page, Resolution, WIDTH};
use faxd::Session;
use std::collections::VecDeque;

const FRAME: usize = 160;

fn page(lines: usize, seed: usize) -> Page {
    Page {
        lines: (0..lines)
            .map(|y| (0..WIDTH).map(|x| (x + 7 * y + seed) % 31 < 4 || y % 40 == 20).collect())
            .collect(),
        resolution: Resolution::Standard,
    }
}

/// Run the two until both end or `seconds` of line have gone.
fn run(sender: &mut Session, answerer: &mut Session, delay_frames: usize, seconds: f64) -> f64 {
    let mut to_answerer: VecDeque<Vec<i16>> = (0..delay_frames).map(|_| vec![0; FRAME]).collect();
    let mut to_sender: VecDeque<Vec<i16>> = (0..delay_frames).map(|_| vec![0; FRAME]).collect();
    let frames = (seconds * 50.0) as usize;
    for n in 0..frames {
        let heard_by_sender = to_sender.pop_front().unwrap();
        let heard_by_answerer = to_answerer.pop_front().unwrap();
        to_answerer.push_back(sender.frame(&heard_by_sender));
        to_sender.push_back(answerer.frame(&heard_by_answerer));
        if sender.ended() && answerer.ended() {
            return n as f64 / 50.0;
        }
    }
    seconds
}

#[test]
fn a_super_g3_page_arrives_at_v34_through_the_8k_line() {
    let sent = vec![page(400, 1)];
    let mut sender = Session::originate("5559999", sent.clone(), true);
    let mut answerer = Session::answer("5551000", true);
    let took = run(&mut sender, &mut answerer, 4, 120.0);
    let rows = answerer.results();
    eprintln!("V.34: {took:.1} s, {rows:?}");
    assert_eq!(answerer.phase(), Phase::Done, "{rows:?} trouble {:?}", answerer.call().trouble());
    assert!(answerer.call().v34_agreed(), "not V.34: {rows:?}");
    assert_eq!(answerer.pages().len(), 1);
    assert_eq!(answerer.pages()[0].1.lines, sent[0].lines, "the page arrived changed");
    assert!(rows.contains(&("status", "SUCCESS".into())), "{rows:?}");
    assert!(rows.contains(&("modulation", "V.34".into())), "{rows:?}");
    let rate: u32 = rows.iter().find(|r| r.0 == "rate").unwrap().1.parse().unwrap();
    assert!(rate >= 24_000, "V.34 at only {rate} on a clean line");
}

#[test]
fn a_group_3_fax_without_v34_still_arrives() {
    let sent = vec![page(300, 2), page(200, 3)];
    let mut sender = Session::originate("5559999", sent.clone(), false);
    let mut answerer = Session::answer("5551000", true);
    let took = run(&mut sender, &mut answerer, 4, 180.0);
    let rows = answerer.results();
    eprintln!("G3: {took:.1} s, {rows:?}");
    assert_eq!(answerer.phase(), Phase::Done, "{rows:?} trouble {:?}", answerer.call().trouble());
    assert!(!answerer.call().v34_agreed());
    assert_eq!(answerer.pages().len(), 2);
    for ((_, got), want) in answerer.pages().iter().zip(&sent) {
        assert_eq!(got.lines, want.lines, "a page arrived changed");
    }
    assert!(rows.contains(&("status", "SUCCESS".into())), "{rows:?}");
    assert!(rows.contains(&("pages", "2".into())), "{rows:?}");
    assert!(rows.contains(&("modulation", "V.17".into())) && rows.contains(&("rate", "14400".into())), "{rows:?}");
}

/// A picture the width of the paper: bands of colour, or of grey when
/// `colour` is false.
fn picture(height: usize, colour: bool) -> fax::picture::Picture {
    let rgb: Vec<u8> = (0..height)
        .flat_map(|y| {
            (0..WIDTH).flat_map(move |x| {
                let band = (x / 216 + y / 100) % 4;
                let c = [[220u8, 40, 40], [40, 160, 60], [40, 70, 200], [250, 250, 250]][band];
                let g = [30u8, 110, 190, 250][band];
                if colour { c } else { [g, g, g] }
            })
        })
        .collect();
    let p = fax::picture::Picture::of_rgb(WIDTH, &rgb);
    if colour { p } else { p.lightness() }
}

fn tone_pages_arrive(v34: bool, colour: bool) {
    let ink = vec![page(200, 4), page(200, 5)];
    let pictures = vec![Some(picture(400, colour)), Some(picture(300, colour))];
    let mut sender = Session::originate_pictures("5559999", ink, pictures.clone(), v34);
    let mut answerer = Session::answer("5551000", true);
    let took = run(&mut sender, &mut answerer, 4, 300.0);
    let rows = answerer.results();
    eprintln!("colour {colour}, V.34 {v34}: {took:.1} s, {rows:?}");
    assert_eq!(answerer.phase(), Phase::Done, "{rows:?} trouble {:?}", answerer.call().trouble());
    let got = answerer.pictures();
    assert_eq!(got.len(), 2, "{rows:?}");
    for ((_, g), want) in got.iter().zip(&pictures) {
        let want = want.as_ref().unwrap();
        assert_eq!(g.is_colour(), colour);
        assert_eq!((g.width, g.height), (want.width, want.height));
        assert!(!g.jpeg.is_empty(), "the JPEG as it arrived is kept");
    }
    assert!(rows.contains(&("pages", "2".into())), "{rows:?}");
    let (c, g) = if colour { ("2", "0") } else { ("0", "2") };
    assert!(rows.contains(&("colourpages", c.into())) && rows.contains(&("greypages", g.into())), "{rows:?}");
    let pdf = answerer.pdf().expect("a PDF");
    let text = String::from_utf8_lossy(&pdf);
    assert_eq!(text.matches("/DCTDecode").count(), 2, "two JPEG pages");
    assert_eq!(text.matches("/CCITTFaxDecode").count(), 0, "no ink copies");
    std::fs::write(std::env::temp_dir().join(format!("faxd-colour-{colour}-v34-{v34}.pdf")), &pdf).unwrap();
}

#[test]
fn colour_pages_arrive_at_v34() {
    tone_pages_arrive(true, true);
}

#[test]
fn greyscale_pages_arrive_at_v34() {
    tone_pages_arrive(true, false);
}

#[test]
fn colour_pages_arrive_at_v17() {
    tone_pages_arrive(false, true);
}

#[test]
fn colour_can_be_turned_off() {
    // SAFETY: tests in this file that read FAXD_COLOUR run in their own
    // process only through this one.
    unsafe { std::env::set_var("FAXD_COLOUR", "0") };
    let a = Session::answer("5551000", true);
    unsafe { std::env::remove_var("FAXD_COLOUR") };
    assert!(!a.call().error_correction());
}

/// Packets lost on the way to the answerer, put back as silence, in the
/// middle of a colour page's block (as a live call through a bonded link
/// did, 2026-11-29): 40 ms, then 100 ms. The answerer rides through them
/// and error correction asks for what they spoiled; before, it took the
/// first for the end of the block and the page was lost.
#[test]
fn dropouts_in_the_middle_of_a_block_do_not_end_the_page() {
    let ink = vec![page(200, 7)];
    let mut sender = Session::originate_pictures("5559999", ink, vec![Some(picture(1200, true))], true);
    let mut answerer = Session::answer("5551000", true);
    let mut to_answerer: VecDeque<Vec<i16>> = (0..4).map(|_| vec![0; FRAME]).collect();
    let mut to_sender: VecDeque<Vec<i16>> = (0..4).map(|_| vec![0; FRAME]).collect();
    let (mut receiving_for, mut drops) = (0usize, 0usize);
    for _ in 0..(300 * 50) {
        let heard_by_sender = to_sender.pop_front().unwrap();
        let mut heard_by_answerer = to_answerer.pop_front().unwrap();
        if answerer.call().phase_name() == "receiving the page" {
            receiving_for += 1;
            // Three seconds into a block: two frames lost, and a second
            // later five more.
            if (150..152).contains(&receiving_for) || (200..205).contains(&receiving_for) {
                heard_by_answerer.iter_mut().for_each(|v| *v = 0);
                drops += 1;
            }
        } else {
            receiving_for = 0;
        }
        to_answerer.push_back(sender.frame(&heard_by_sender));
        to_sender.push_back(answerer.frame(&heard_by_answerer));
        if sender.ended() && answerer.ended() {
            break;
        }
    }
    let rows = answerer.results();
    eprintln!("dropouts: {drops} frames silenced, {rows:?}");
    assert!(drops >= 2, "the dropouts never happened");
    assert_eq!(answerer.phase(), Phase::Done, "{rows:?} trouble {:?}", answerer.call().trouble());
    assert_eq!(answerer.pictures().len(), 1, "{rows:?}");
    assert!(drops >= 7, "the page was left at the first dropout: {rows:?}");
    assert!(rows.iter().any(|r| r.0 == "dropouts"), "{rows:?}");
}
