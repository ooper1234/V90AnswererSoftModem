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
