//! Bell 202: 1200 bit/s FSK, mark 1200 Hz and space 2200 Hz, half duplex.
//!
//! On a dialled two-wire line both ends use the same two tones, so only one
//! may send at a time: a modem raises its carrier when it has something to
//! say and the line is quiet, and drops it when it has finished. Tones, the
//! 2225 Hz answer tone and the 900 Hz soft carrier turn-off are from the
//! Silicon Systems 73K302L data sheet (1992 databook); 50 to 250 ms for echo
//! suppressors to turn round from HP's Guidebook to Data Communications
//! (1977). The optional 387 Hz reverse channel is not implemented.
use crate::bell103::{Bell103Rx, Bell103Tx};
use crate::framing::AsyncBits;
use std::collections::VecDeque;

pub const MARK: f64 = 1200.0;
pub const SPACE: f64 = 2200.0;
pub const BAUD: f64 = 1200.0;
const ANSWER_TONE: f64 = 2225.0;
const SOFT_TURN_OFF: f64 = 900.0;

/// Seconds. The tones' frequencies are the standard's; these are this
/// modem's choices within what the sources above allow.
mod timing {
    pub const ANSWER_SILENCE: f64 = 1.0;
    /// Echo suppressors want 400 ms or more of it.
    pub const ANSWER_TONE: f64 = 2.0;
    /// Mark ahead of the data, while suppressors turn round and the far
    /// receiver raises carrier detect.
    pub const LEAD: f64 = 0.220;
    /// Idle mark after the last character before the line is given up.
    pub const HOLD: f64 = 0.100;
    pub const SOFT_OFF: f64 = 0.020;
    /// Deaf after sending: the line's own echo of us is not the far end.
    pub const SQUELCH: f64 = 0.150;
    /// How long the far end must have been quiet before we send.
    pub const QUIET: f64 = 0.060;
    /// Carrier that began while we were sending and is still there after the
    /// squelch is our echo from the far end, but not for ever.
    pub const ECHO_MOST: f64 = 2.0;
    /// A short transmission's echo can begin after the squelch: on a long
    /// route within this time, and this much weaker than the far end is.
    pub const ECHO_WITHIN: f64 = 2.0;
    pub const ECHO_WEAKER: f64 = 3.0;
    /// Mark a carrier must begin with before its characters count. Every
    /// sender leads with far more; the 2225 Hz answer tone reads as space.
    pub const MARK_FIRST: f64 = 0.015;
    /// 900 Hz for this long ends a transmission: the 73K302L detects it in
    /// 4 to 10 ms. What the receiver makes of the cut-off is not data.
    pub const SOFT_HEARD: f64 = 0.004;
    /// A turn is over once the line has been quiet for this long.
    pub const TURN_OVER: f64 = 0.060;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase { Silence, Tone, Listen, Lead, Send, SoftOff, Squelch, Echo }

#[derive(Debug)]
pub struct Modem {
    tx: Bell103Tx,
    rx: Bell103Rx,
    fs: f64,
    phase: Phase,
    left: usize,
    connected: bool,
    quiet: usize,
    /// Samples since the carrier now on the line began, and of steady mark.
    since: usize,
    marked: usize,
    soft: usize,
    /// The far end's level, once heard.
    far: f64,
    /// Samples since we last sent.
    stopped: usize,
    /// Bits not yet sent, always beginning at a start bit while listening.
    queue: VecDeque<bool>,
    /// Ones since the last zero taken from the DTE: idle, once long enough.
    ones: usize,
    /// While listening, bits are asked for at line rate only.
    ask: f64,
    tone: f64,
    received: Vec<bool>,
    framing: AsyncBits,
    turn: Turn,
    clean_turn: bool,
}

/// What the turn now on the line has looked like, for telling a Bell 202
/// caller from everything else a caller may send while a call is set up.
#[derive(Debug, Default)]
struct Turn { lead: usize, level: f64, spaced: bool, characters: usize, errors: u64 }

impl Turn {
    fn led(&self, fs: f64) -> bool {
        // +1 is 1200 Hz and a tenth is 50 Hz.
        self.lead as f64 >= timing::MARK_FIRST * fs
            && (0.88..1.12).contains(&(self.level / self.lead as f64))
    }
}

impl Modem {
    /// `answer_tone`: send silence and the answer tone first, as a modem that
    /// has just picked up. Without it the call is already in progress.
    pub fn new(answer_tone: bool, fs: f64) -> Self {
        let mut m = Self {
            tx: Bell103Tx::with_baud(SPACE, MARK, BAUD, fs),
            rx: Bell103Rx::with_baud(SPACE, MARK, BAUD, fs),
            fs, phase: Phase::Listen, left: 0, connected: !answer_tone, quiet: 0,
            since: 0, marked: 0, soft: 0, far: 0.0, stopped: usize::MAX / 2,
            queue: VecDeque::new(), ones: 0, ask: 0.0, tone: 0.0,
            received: Vec::new(), framing: AsyncBits::new(8),
            turn: Turn::default(), clean_turn: false,
        };
        if answer_tone { m.enter(Phase::Silence, timing::ANSWER_SILENCE); }
        m
    }
    fn enter(&mut self, phase: Phase, seconds: f64) {
        self.phase = phase;
        self.left = (seconds * self.fs) as usize;
    }
    pub fn connected(&self) -> bool { self.connected }
    pub fn rates(&self) -> (u32, u32) { (1200, 1200) }
    pub fn sending(&self) -> bool { matches!(self.phase, Phase::Lead | Phase::Send | Phase::SoftOff) }
    pub fn phase(&self) -> &'static str {
        if self.connected { "Bell 202 data / half duplex" } else { "Bell 202 answer tone" }
    }
    pub fn pending_bits(&self) -> usize { self.queue.len() + self.tx.pending_bits() }
    pub fn take_bits(&mut self) -> Vec<bool> { std::mem::take(&mut self.received) }

    /// Whether a whole turn has been heard that nothing but Bell 202 sends:
    /// quiet, a lead of 1200 Hz (not the 1100 Hz of a fax's calling tone, nor
    /// Bell 103's 1270 or V.25's 1300), characters with every stop bit in
    /// its place, and quiet again.
    pub fn clean_turn(&self) -> bool { self.clean_turn }

    /// Whether the signal on the line now, or just gone from it and not yet
    /// judged, began as such a turn does and has gone on as one.
    pub fn in_turn(&self) -> bool { self.turn.led(self.fs) && self.rx.framing_errors() == self.turn.errors }

    fn follow_turn(&mut self, carrier: bool, character: bool) {
        if carrier {
            if self.since == 1 { self.turn = Turn { errors: self.rx.framing_errors(), ..Turn::default() }; }
            let level = self.rx.level();
            // The first 5 ms are the filters filling.
            if self.since as f64 > 0.005 * self.fs {
                self.turn.spaced |= level <= 0.0;
                if !self.turn.spaced {
                    self.turn.lead += 1;
                    self.turn.level += level;
                }
            }
            self.turn.characters += usize::from(character);
        } else if self.quiet == (timing::TURN_OVER * self.fs) as usize {
            let t = std::mem::take(&mut self.turn);
            self.clean_turn |= t.characters > 0 && self.rx.framing_errors() == t.errors
                && t.led(self.fs);
        }
    }

    /// Whether the next bit is wanted from the DTE now. An idle DTE hands
    /// over ones for ever; those are only looked through for a start bit.
    pub fn wants_bit(&self) -> bool {
        if !self.connected { return false; }
        match self.phase {
            Phase::Send => self.pending_bits() < 2,
            _ => self.queue.is_empty() && self.ask >= 1.0,
        }
    }
    pub fn push_bit(&mut self, bit: bool) {
        self.ones = if bit { self.ones + 1 } else { 0 };
        if self.phase == Phase::Send { self.tx.push_bits(&[bit]); return; }
        self.ask -= 1.0;
        if !bit { self.queue.push_back(false); }
    }

    fn sine(&mut self, hz: f64) -> f64 {
        self.tone = (self.tone + hz / self.fs).fract();
        (self.tone * std::f64::consts::TAU).cos()
    }

    pub fn step(&mut self, input: f64) -> f64 {
        // The receiver runs throughout so that its filters stay settled, but
        // what it makes of our own signal goes nowhere.
        let byte = self.rx.feed(input);
        let carrier = self.rx.carrier();
        self.quiet = if carrier { 0 } else { self.quiet + 1 };
        if self.phase != Phase::Send { self.ask = (self.ask + BAUD / self.fs).min(1.0); }
        self.left = self.left.saturating_sub(1);
        self.since = if carrier { self.since + 1 } else { 0 };
        self.stopped = if self.sending() { 0 } else { self.stopped.saturating_add(1) };
        let first = (timing::MARK_FIRST * self.fs) as usize;
        // 900 Hz sits 1.6 deviations out on the mark side, a mark at 1.
        let soft_heard = (timing::SOFT_HEARD * self.fs) as usize;
        if !carrier { self.soft = 0; }
        else if self.soft < soft_heard { self.soft = if self.rx.level() > 1.3 { self.soft + 1 } else { 0 }; }
        if !carrier || self.soft >= soft_heard { self.marked = 0; }
        else if self.marked < first {
            self.marked = if self.rx.level() > 0.5 { self.marked + 1 } else { 0 };
            if self.marked == first { self.rx.reset_framing(); }
        }
        let byte = byte.filter(|_| self.marked >= first);
        self.follow_turn(carrier, byte.is_some());
        let out = match self.phase {
            Phase::Silence => {
                if self.left == 0 { self.enter(Phase::Tone, timing::ANSWER_TONE); }
                0.0
            }
            Phase::Tone => {
                if self.left == 0 { self.connected = true; self.enter(Phase::Squelch, timing::SQUELCH); }
                self.sine(ANSWER_TONE)
            }
            Phase::Listen if self.marked == first && self.since < self.stopped
                && self.stopped - self.since < (timing::ECHO_WITHIN * self.fs) as usize
                && self.rx.amplitude() * timing::ECHO_WEAKER < self.far => {
                self.enter(Phase::Echo, timing::ECHO_MOST);
                0.0
            }
            Phase::Listen => {
                if self.marked >= first {
                    let now = self.rx.amplitude();
                    self.far = if self.far == 0.0 { now } else { self.far + (now - self.far) / 800.0 };
                }
                if let Some(b) = byte { self.received.extend(self.framing.encode(b)); }
                if !self.queue.is_empty() && self.quiet >= (timing::QUIET * self.fs) as usize {
                    self.tx.set_transmitting(true);
                    self.enter(Phase::Lead, timing::LEAD);
                }
                0.0
            }
            Phase::Lead => {
                let s = self.tx.next_sample();
                if self.left == 0 {
                    while let Some(b) = self.queue.pop_front() { self.tx.push_bits(&[b]); }
                    self.phase = Phase::Send;
                }
                s
            }
            Phase::Send => {
                let s = self.tx.next_sample();
                if self.ones >= (timing::HOLD * BAUD) as usize {
                    self.enter(Phase::SoftOff, timing::SOFT_OFF);
                }
                s
            }
            Phase::SoftOff => {
                if self.left == 0 { self.enter(Phase::Squelch, timing::SQUELCH); }
                self.tx.tone(SOFT_TURN_OFF)
            }
            Phase::Squelch => {
                if self.left == 0 {
                    if carrier && self.since > self.stopped { self.enter(Phase::Echo, timing::ECHO_MOST); }
                    else { self.phase = Phase::Listen; }
                }
                0.0
            }
            Phase::Echo => {
                if !carrier || self.left == 0 { self.phase = Phase::Listen; }
                0.0
            }
        };
        out * 0.3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A DTE that idles at one, as the server's does.
    #[derive(Default)]
    struct Dte { tx: VecDeque<bool>, rx: Vec<u8> }
    impl Dte {
        fn say(&mut self, b: &[u8]) { let f = AsyncBits::new(8); for &c in b { self.tx.extend(f.encode(c)); } }
    }
    struct Line { delay: usize, echo: f64, noise: f64, a: VecDeque<f64>, b: VecDeque<f64>, rng: u32, both: usize }
    impl Line {
        fn new(delay: usize, echo: f64, noise: f64) -> Self {
            Self { delay, echo, noise, a: vec![0.0; 2 * delay + 1].into(), b: vec![0.0; 2 * delay + 1].into(), rng: 0x1234_5678, both: 0 }
        }
        fn hiss(&mut self) -> f64 {
            self.rng ^= self.rng << 13; self.rng ^= self.rng >> 17; self.rng ^= self.rng << 5;
            (self.rng as f64 / u32::MAX as f64 - 0.5) * self.noise
        }
        /// One sample each way; each end hears the other after `delay` and
        /// its own echo after twice that.
        fn run(&mut self, x: &mut Modem, y: &mut Modem, dx: &mut Dte, dy: &mut Dte, rx: &mut [AsyncBits; 2]) {
            let (d, e) = (self.delay, self.echo);
            let xi = self.b[d] + e * self.a[2 * d] + self.hiss();
            let yi = self.a[d] + e * self.b[2 * d] + self.hiss();
            let (xo, yo) = (x.step(xi), y.step(yi));
            if x.sending() && y.sending() { self.both += 1; }
            self.a.push_front(xo * 0.5); self.a.pop_back(); self.b.push_front(yo * 0.5); self.b.pop_back();
            for (i, (m, t)) in [(x, dx), (y, dy)].into_iter().enumerate() {
                while m.wants_bit() { m.push_bit(t.tx.pop_front().unwrap_or(true)); }
                for bit in m.take_bits() { if let Some(c) = rx[i].feed(bit) { t.rx.push(c); } }
            }
        }
    }

    #[test]
    fn a_conversation_takes_turns_and_every_byte_arrives() {
        // Clean, and with delay, a 20 dB echo and noise.
        for (delay, echo, noise) in [(0, 0.0, 0.0), (400, 0.1, 0.004), (1600, 0.1, 0.004)] {
            let (mut a, mut b) = (Modem::new(true, 8000.0), Modem::new(false, 8000.0));
            let (mut da, mut db) = (Dte::default(), Dte::default());
            let mut fr = [AsyncBits::new(8), AsyncBits::new(8)];
            let mut line = Line::new(delay, echo, noise);
            for _ in 0..28_000 { line.run(&mut a, &mut b, &mut da, &mut db, &mut fr); }
            assert!(a.connected());
            assert!(db.rx.is_empty(), "the answer tone was read as {:?}", db.rx);
            let every: Vec<u8> = (0..=255).collect();
            for turn in 0..3 {
                da.rx.clear(); db.rx.clear();
                da.say(b"login: "); da.say(&every);
                for _ in 0..32_000 { line.run(&mut a, &mut b, &mut da, &mut db, &mut fr); }
                assert_eq!(db.rx, [b"login: ".as_slice(), &every].concat(), "turn {turn} delay {delay}");
                assert!(da.rx.is_empty(), "echo came back as {:?}", da.rx);
                db.say(b"guest\r"); db.say(&every); db.rx.clear();
                for _ in 0..32_000 { line.run(&mut a, &mut b, &mut da, &mut db, &mut fr); }
                assert_eq!(da.rx, [b"guest\r".as_slice(), &every].concat(), "turn {turn} delay {delay}");
                assert!(db.rx.is_empty(), "echo came back as {:?}", db.rx);
            }
            assert_eq!(line.both, 0);
        }
    }

    #[test]
    fn it_waits_for_the_far_end_to_finish() {
        let mut fr = [AsyncBits::new(8), AsyncBits::new(8)];
        for (delay, echo) in [(0, 0.0), (400, 0.1), (3000, 0.1)] {
            let (mut a, mut b) = (Modem::new(false, 8000.0), Modem::new(false, 8000.0));
            let (mut da, mut db) = (Dte::default(), Dte::default());
            let mut line = Line::new(delay, echo, 0.002);
            db.say(&[0x55; 200]);
            for n in 0..70_000 {
                if n == 6000 { assert!(b.sending()); da.say(b"after you"); }
                line.run(&mut a, &mut b, &mut da, &mut db, &mut fr);
            }
            assert_eq!(da.rx, [0x55; 200], "delay {delay}");
            assert_eq!(db.rx, b"after you", "delay {delay}");
            assert_eq!(line.both, 0);
        }
    }

    #[test]
    fn an_idle_line_is_silent_and_says_nothing() {
        let mut m = Modem::new(false, 8000.0);
        let mut line = Line::new(0, 0.0, 0.002);
        for _ in 0..80_000 {
            let x = line.hiss();
            assert_eq!(m.step(x), 0.0);
            while m.wants_bit() { m.push_bit(true); }
        }
        assert!(m.take_bits().is_empty());
        assert!(m.connected());
    }
}
