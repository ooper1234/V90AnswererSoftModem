//! The digital modem from phase 3 on (9.3.1, 9.4.1): what a V.90 server
//! does, one codeword at a time.
//!
//! Here so that the analogue modem has something to talk to that is not
//! itself, and so that every sequence the Recommendation has the digital
//! modem send is sent by something written from the text. It runs at the
//! network's own rate: one sample in and one level out every 125
//! microseconds, the level always a codeword from phase 3 on.
//!
//! ```text
//! digital  (silent) ........... Sd S'd TRN1d Jd ... Jd J'd DIL ... DIL Ri ... R'i TRN2d MP MP' Ed B1d data
//! analogue S S' PP TRN Ja ...                 S ... S S' (DIL)  S S' CPt ...      CP CP' E B1 data
//! ```
//!
//! And from data mode, a rate renegotiation (9.6), begun by either end:
//!
//! ```text
//! digital  data  Rd ... R'd TRN2d MP ... MP' Ed B1d data
//! analogue data  ... S S'   CP ...  CP' E  B1 data
//! ```

use std::collections::VecDeque;
use std::io::Write;

use crate::v32::{Mode, Scrambler};
use crate::v34::data::{Acquired, Acquirer as UpstreamAcquirer, Decoder as UpstreamDecoder, Params};
use crate::v34::frame::Framing;
use crate::v34::info::{Info1aPcm, Info1c};
use crate::v34::mp::{Mp, Trellis};
use crate::v34::phase2::Role;
use crate::v34::training::{RetrainWatch, SWatch, Watched};
use crate::v34::qam::Band;
use crate::v34::receiver::{self, Heard, Receiver, Reference};
use crate::v34::signals::{self, Reader, Size};
use crate::v90::sequences::{points, rx_dump, tap_dump};
use crate::v34::trellis::Code;

use super::INTERVALS;
use super::encoder::{Encoder, Frame, Mapping};
use super::sequences::{self, Cp, CpFinder, Descriptor, DescriptorFinder, JD_PRIME_BITS, Jd};
use super::ucode::{self, Law};

/// The network's rate.
pub const FS: f64 = 8000.0;

/// S after TRN1d begins: "within 5100 ms plus a round-trip delay" (9.3.1.5).
const S_WITHIN: f64 = 5.1;

/// Ri before CPt can have been answered: "a minimum of 192T" (9.4.1.1).
const RI_SYMBOLS: usize = 192;

/// R-bar: "4 repetitions of the 6-symbol sequence" (8.6.4).
const R_BAR_FRAMES: usize = 4;

/// How long the digital modem waits for a far end to answer an R-bar-i with
/// CP before offering the transition again, and how many times it offers it.
/// 9.4.2.1 has the analogue modem condition its receiver for the R-to-R-bar
/// transition on entering phase 4, and 9.4.2.3 has it answer with CP; a far
/// end still sending CPt is one that has not seen the transition, which six
/// live attempts show in five of them. The one thing this end can do about
/// that is say the transition again -- R, then R-bar-i once more -- which
/// also covers a far end that reads the other of the two polarities as the
/// one it watches for. The wait has to outlast what the far end may spend
/// before its CP: 9.4.2.2 lets it complete the CPt it is sending and then
/// send SCR for up to 4000 ms, so anything much under 4.5 s yanks the
/// transmit away from under a far end that is still allowed to be thinking
/// (and does break the offline calls, which renegotiate through noise). The
/// one call that did answer took 4.4 s over the first R-bar-i, so the tries
/// are 4.5 s apart and there are three of them: with TRN1d a second rather
/// than four (see the FFI's V90_TRN1D) phase 4 has about nine seconds of
/// 9.4.1's 15 s plus five round trips to spend them in.
const R_BAR_ANSWERED: f64 = 4.5;
const R_BAR_TRIES: u32 = 3;

/// The least room phase 4 gets from the moment it starts, in seconds: long
/// enough for the three R-bar-i offers at `R_BAR_ANSWERED` apart and the
/// exchange that answers one. 9.4.1's own 15 s plus five round trips from
/// INFO1a lands near 21 s on a real line, and phase 4 starts at 14 s of it.
const PHASE4_FLOOR: f64 = 12.0;

/// Seconds with no S after a reversal that came too soon to answer J'd, and
/// after a round trip from J'd, that make it the analogue modem's S-bar all
/// the same.
///
/// 9.3.2.7 has S go on until J'd is detected. A PCTel HSP56 sends the 128T
/// and 16T of every other S (heard on 2026-12-24, its S-bar 53 ms after J'd
/// on a line 0.52 s there and back): the reversal was set aside, the one
/// that ended the DIL taken for the first, and the call trained twice for
/// 20 s before V.34. A false reversal has the S it was found in going on
/// after it, and a modem that waits for J'd has answered by then.
const EARLY_S_BAR: f64 = 0.3;

/// How long R is held before each R-bar-i after the first, so that what
/// reaches the far end is the pair of signals and not a longer run of one.
const R_BAR_GUARD: f64 = 0.1;

/// TRN2d: "a minimum of 2040T" (9.4.1.2), in whole frames.
pub(super) const TRN2D_FRAMES: usize = 340;

/// TRN2d's upper bound in a rate renegotiation, 16008T (9.8.1.1.2), in
/// whole frames.
pub(super) const TRN2D_MAX_FRAMES: usize = 16008 / 6;
/// The round trip, in seconds, from which MP' goes out before the analogue
/// modem's CP is heard: a local line is a few hundred milliseconds, the
/// SignalWire route about a second.
const EARLY_MP_ACK_TRIP: f64 = 0.5;
/// The round trip from which Ed goes out ahead of the analogue modem's CP.
/// A CX93001 sends CP' and E 0.18 s after its first CP and gives up 0.8 s
/// after the E (2026-11-15, 1.10 s round trip), so an Ed answering CP' is
/// 1.1 s late. Where the early Ed reached it, in its own time after its first
/// CP: 0.14 s and 0.25 s, data mode; 0.22 s and 0.55 s, tone A at once.
const EARLY_ED_TRIP: f64 = 0.9;
/// The same once a phase 4 of this call has come to nothing after the
/// modem's CP, so that its gap from CPt is known: an Agere and a Broadcom
/// (D-Modem's harness, 2026-12-24) give up 0.8 s after their first CP as the
/// CX93001 does, which no Ed that answers CP' makes in time from here on.
const EARLY_ED_AGAIN_TRIP: f64 = 0.75;
/// When the early Ed is to reach the modem, in its own time. After it sent
/// its CPt: data mode at 3.27, 3.28 and 3.29 s; tone A at 3.19 (twice), 3.24
/// and 3.57 s (2026-11-15, round trips 1.02 to 1.19 s). The Ed leaves this
/// end that less a round trip after the CPt came: path-independent, as the
/// CPt went out a one-way trip before it came and the Ed takes one more.
/// In a rate renegotiation, after this end's Rd, which the modem has the same
/// one-way trip after us as the Ed: 0.75 s three times in data mode, 0.51 s
/// left it without our MP.
/// pcmup55 at 3.30 s: data mode once (CPt to CP 3.11 s, the Ed 0.19 s after
/// the CP), tone A once (CPt to CP 3.15 s, the Ed 0.15 s after the CP, before
/// the modem's E at 0.18 s). The renegotiations' Eds came 0.19 to 0.28 s
/// after the CP, all data mode. So the Ed must reach the modem after its E:
/// 3.40 s keeps it 0.25 to 0.29 s after the CP at the gaps seen.
/// pcmup56 at 3.40 s: CPt to CP 3.06 and 3.02 s on one call, the Ed 0.35
/// and 0.39 s after the CP, tone A just after B1 both times. The window is
/// about 0.17 to 0.30 s after the CP, and the gap varies 3.02 to 3.15 s
/// between calls, so a fixed aim only does for the first try: 3.33 s puts
/// the Ed 0.18 to 0.31 s after the CP over that range. Later tries in the
/// call aim from the gap the modem has shown (see [`ED_AFTER_FIRST_CP`]).
const ED_AT_MODEM_AFTER_CPT: f64 = 3.33;
/// Where the early Ed lands after the modem's first CP once its gap from
/// CPt to CP is known: the middle of what has worked (0.19 to 0.28 s). The
/// gap held within 0.05 s across one call's tries.
const ED_AFTER_FIRST_CP: f64 = 0.23;
const ED_AFTER_RD: f64 = 0.755;
/// How long CP without its acknowledge may go on after an early Ed before
/// the modem is taken not to have our MP, and is offered MP' again.
const EARLY_ED_PATIENCE: f64 = 0.4;
/// After MP' again on a very long trip, when the Ed follows it: once the
/// modem has had an MP' and answered with CP', which it does as it reads
/// one -- so half a round trip on, plus an MP, less the half back.
const ED_AFTER_MP_AGAIN: f64 = 0.3;

/// When the early Ed goes after the CPt was heard, for a round trip and,
/// if an earlier try in the call showed it, the modem's CPt-to-CP gap (as
/// heard, which is the gap as sent).
fn early_ed_after_cpt(trip: f64, cpt_to_cp: Option<f64>) -> f64 {
    match cpt_to_cp {
        Some(gap) => (gap + ED_AFTER_FIRST_CP - trip).max(0.2),
        None => (ED_AT_MODEM_AFTER_CPT - trip).max(0.2),
    }
}

/// How long the Ed waits for the far modem's E before being sent again, in
/// seconds, and how many times it may be sent. 9.4.2.4 makes the Ed a trigger
/// rather than a handshake: the analogue modem "shall continue sending CP
/// sequences until it has sent a CP' and received an MP' or Ed", and then
/// sends its E. An Ed it did not hear is an Ed worth sending twice, and the
/// Ed is two data frames (8.6.2), so nothing here touches the data path --
/// which is what the zeroes did: 0.12 s of them the engine's own pair rides
/// out, 0.4 s and it loses the framing, with the far modem reading them as
/// data all the while (9.4.2.6).
///
/// The wait has to outlast a late E as well as find a missing one. At 0.6 s
/// the second Ed overtook an E that was on its way, and on the engine's own
/// pair over a line with holes that cost a retrain each time; the E arrives
/// 0.12 s after the Ed on a clean line and 0.34 s on hardware, and 1.5 s
/// leaves both alone.
const ED_RETRY: f64 = 1.5;
const ED_TRIES: u32 = 2;

/// B1d: "48 data frames" (8.6.1). Ed: "2 data frames" (8.6.2).
const B1D_FRAMES: usize = 48;
const ED_FRAMES: usize = 2;

/// Rd in a rate renegotiation: "384T" (9.6.1.1.1).
const RD_SYMBOLS: usize = 384;

/// A renegotiation's E: "within 5000 ms plus 2 round-trip delays after
/// transmitting the Rd-to-R-bar-d transition" (9.6.1).
const RENEGOTIATION_E: f64 = 5.0;

/// Whole MPs asking for nothing sent before a cleardown is over.
const CLEARDOWN_MPS: usize = 2;

/// Sd and S-bar-d, in frames (8.4.4).
const SD_FRAMES: usize = 64;
const SD_BAR_FRAMES: usize = 8;

/// How phases 3 and 4 are going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    /// In data mode: downstream and upstream rates in bit/s.
    Connected { downstream: u32, upstream: u32 },
    /// One end or the other asked for a rate of nothing (9.7).
    ClearedDown,
    Failed(&'static str),
}

/// How a digital modem goes about the parts the Recommendation leaves open.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Habits {
    /// TRN1d, in seconds: "a minimum of 2040T", and Jd "within 4000 ms".
    pub trn1d: f64,
    /// Whether 9.3.1.5's wait for S has the round trip added to it.
    pub s_wait_counts_round_trip: bool,
}

impl Habits {
    /// Short TRN1d, and the Recommendation's wait for S.
    pub const PROMPT: Self = Self { trn1d: 0.3, s_wait_counts_round_trip: true };

    /// Long training, within the 4000 ms Jd deadline at a six-sample boundary.
    /// The S deadline includes the measured round trip (9.3.1.4-5).
    pub const LIVE_SERVER: Self = Self { trn1d: 3.996, s_wait_counts_round_trip: true };
}

impl Default for Habits {
    fn default() -> Self {
        Self::PROMPT
    }
}

/// What phase 2 settled, as the digital modem needs it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    pub law: Law,
    pub uinfo: u8,
    /// The analogue modem's transmitter.
    pub upstream: Band,
    /// The analogue modem's MD, in 35 ms steps.
    pub far_md: u8,
    pub round_trip: f64,
    /// What this end's Jd says.
    pub jd: Jd,
    /// Whether both ends have the 1664-point constellation the upstream's
    /// top rates need.
    pub wide: bool,
    pub habits: Habits,
}

/// Advertise only supported PCM data rates up to an optional path ceiling.
/// This constrains the peer's choice during training, not the encoded data
/// after negotiation. Invalid limits leave the normal capability mask intact.
fn downstream_rates(maximum: Option<u32>) -> u32 {
    let Some(maximum) = maximum.filter(|v| (28_000..=56_000).contains(v)) else {
        return Jd::ALL_RATES;
    };
    (1..=super::sequences::DOWNSTREAM_RATES as u8).fold(0, |mask, drn| {
        if super::sequences::data_rate(drn).is_some_and(|bps| bps <= maximum) {
            mask | (1 << (drn - 1))
        } else { mask }
    })
}
impl Settings {
    /// From INFO1d as this end sent it and the analogue modem's V.90 INFO1a.
    pub fn new(law: Law, info1d: &Info1c, asked: &Info1aPcm, round_trip: f64, wide: bool) -> Self {
        let probed = info1d.probed[asked.upstream.index() as usize];
        Self {
            law,
            uinfo: asked.uinfo,
            upstream: Band::new(asked.upstream, probed.high_carrier),
            far_md: asked.md_length,
            round_trip,
            // Every rate, CP on four points, and the one look-ahead a digital
            // modem must have (5.4.5.5: "ld of 0 and 1 are mandatory").
            jd: Jd { rates: downstream_rates(std::env::var("V90_MAX_DOWNSTREAM_BPS").ok().and_then(|v| v.parse().ok())), sixteen_in_training: false, sixteen_in_renegotiation: false, lookahead: 1 },
            wide,
            habits: Habits::default(),
        }
    }
}

/// What goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Out {
    Silence,
    Sd,
    SdBar,
    Trn1d,
    Jd,
    JdPrime,
    Dil,
    /// Scrambled ones in Jd's modulation, where no DIL was asked for (V.92
    /// 9.5.1.1.11).
    Scr,
    Ri,
    RiBar,
    Rd,
    RdBar,
    /// V.92 9.8.1.1.3: the silence of a rate renegotiation, in Ucode 0 with
    /// the data frames still counted, until `pending`.
    Hush,
    /// Rt and R-bar-t, which end it (9.8.1.1.4).
    Rt,
    RtBar,
    Trn2d,
    Mp,
    Ed,
    B1d,
    Data,
}

impl Out {
    /// The signal's own name, for the transcript.
    pub(super) fn name(self) -> &'static str {
        match self {
            Out::Silence => "silence",
            Out::Sd => "Sd",
            Out::SdBar => "S-bar-d",
            Out::Trn1d => "TRN1d",
            Out::Jd => "Jd",
            Out::JdPrime => "Jd'",
            Out::Dil => "DIL",
            Out::Scr => "SCR",
            Out::Ri => "Ri",
            Out::RiBar => "R-bar-i",
            Out::Rd => "Rd",
            Out::RdBar => "R-bar-d",
            Out::Hush => "silence, in step",
            Out::Rt => "Rt",
            Out::RtBar => "R-bar-t",
            Out::Trn2d => "TRN2d",
            Out::Mp => "MP",
            Out::Ed => "Ed",
            Out::B1d => "B1d",
            Out::Data => "data",
        }
    }
}

/// The levels the digital modem sends, one symbol at a time.
#[derive(Debug, Clone)]
pub(super) struct Source {
    pub(super) law: Law,
    pub(super) uinfo: u8,
    pub(super) out: Out,
    /// Symbols since Sd began: where in its data frame each one falls.
    pub(super) symbol: u64,
    /// Symbols of the current signal sent, or for a signal made of data
    /// frames, frames of it mapped.
    pub(super) count: usize,
    pub(super) pending: Option<Out>,
    pub(super) after_jd_prime: Out,
    pub(super) scrambler: Scrambler,
    /// Jd's differential encoder.
    pub(super) sign: bool,
    pub(super) jd: Vec<bool>,
    pub(super) bits: VecDeque<bool>,
    pub(super) dil: Vec<(u8, bool)>,
    /// Where each DIL segment ends, in symbols of a pass.
    pub(super) dil_ends: Vec<usize>,
    pub(super) frame: VecDeque<f64>,
    pub(super) encoder: Option<Encoder>,
    pub(super) training: Option<Mapping>,
    pub(super) data_mode: Option<Mapping>,
    pub(super) mp: Option<Mp>,
    /// Whether MP' is what goes out from the next sequence, and whether the
    /// one going out is; and how many MP' have gone whole.
    pub(super) mp_ack: bool,
    pub(super) sending_acknowledged: bool,
    pub(super) acknowledged: usize,
    /// Whole MPs of either kind sent since MP began.
    pub(super) mps_sent: usize,
    /// Rd's codeword in each interval.
    pub(super) r_codes: [u8; INTERVALS],
    pub(super) data: VecDeque<bool>,
    pub(super) trn1d_symbols: usize,
    /// The last signal `start` moved to, for the transcript to notice.
    pub(super) changed: Option<Out>,
    /// A signal change waiting for the shaper to give up the last frame of
    /// the one before it (see `frame_boundary_change`).
    pub(super) flush_then: Option<Out>,
    /// V.92 PCM upstream: SUVd or CPd, repeated in MP's place in phase 4,
    /// and one CPd to go once before them (9.6.1.1.2).
    pub(super) up_info: Option<Vec<bool>>,
    pub(super) up_once: Option<Vec<bool>>,
    /// V.92 9.6.1.1.1: TRN2d goes on past its minimum until this end is
    /// ready to receive CPu, which is when it has its CPd designed.
    pub(super) hold_trn2d: bool,
    /// The fewest frames TRN2d runs: TRN2D_FRAMES, or more in a rate
    /// renegotiation (pcmup's RENEG_TRN2D_DEFAULT).
    pub(super) trn2d_min: usize,
    /// An Ed sent ahead of the far end's CP goes on, zeros, until the CP
    /// gives B1d its mapping.
    pub(super) hold_ed: bool,
    /// Ed goes on to [`Out::Hush`] and not to B1d.
    pub(super) hush_after_ed: bool,
    /// Rt's codeword in each interval: the training constellation's highest.
    pub(super) rt_codes: [u8; INTERVALS],
}

impl Source {
    pub(super) fn new(law: Law, uinfo: u8, jd: Jd, trn1d: f64) -> Self {
        Self {
            trn1d_symbols: (trn1d * FS) as usize,
            changed: None,
            flush_then: None,
            law,
            uinfo,
            out: Out::Silence,
            symbol: 0,
            count: 0,
            pending: None,
            after_jd_prime: Out::Ri,
            scrambler: Scrambler::new(Mode::Call),
            sign: false,
            jd: jd.to_bits(),
            bits: VecDeque::new(),
            dil: Vec::new(),
            dil_ends: Vec::new(),
            frame: VecDeque::new(),
            encoder: None,
            training: None,
            data_mode: None,
            mp: None,
            mp_ack: false,
            sending_acknowledged: false,
            acknowledged: 0,
            mps_sent: 0,
            r_codes: [0; INTERVALS],
            data: VecDeque::new(),
            up_info: None,
            up_once: None,
            hold_trn2d: false,
            trn2d_min: TRN2D_FRAMES,
            hold_ed: false,
            hush_after_ed: false,
            rt_codes: [0; INTERVALS],
        }
    }

    fn level(&self, ucode: u8, positive: bool) -> f64 {
        ucode::level(self.law, ucode) * if positive { 1.0 } else { -1.0 }
    }

    pub(super) fn start(&mut self, out: Out) {
        let from = self.out;
        if self.out != out {
            self.changed = Some(out);
        }
        self.out = out;
        self.count = 0;
        self.bits.clear();
        self.frame.clear();
        match out {
            // "The first symbol of Sd is defined to be transmitted in data
            // frame interval 0" (8.4.4).
            Out::Sd => self.symbol = 0,
            // "The scrambler is initialized to zero prior to the transmission
            // of TRN1d" (8.4.5).
            Out::Trn1d => self.scrambler.reset(),
            Out::JdPrime => self.bits.extend([false; JD_PRIME_BITS]),
            Out::Trn2d => {
                // "The scrambler, differential encoder and spectral shape
                // filter memory shall be initialized to zero prior to
                // transmitting TRN2d" (8.6.5), and the same for B1d (8.6.1).
                self.scrambler.reset();
                self.encoder = self.training.clone().map(|m| Encoder::new(m, self.law));
            }
            Out::B1d => {
                self.scrambler.reset();
                self.encoder = self.data_mode.clone().map(|m| Encoder::new(m, self.law));
            }
            // MP' again after Ed went unread: it goes in TRN2d's mapping,
            // which B1d replaced (8.6.1).
            Out::Mp if matches!(from, Out::Ed | Out::B1d | Out::Data) => {
                self.encoder = self.training.clone().map(|m| Encoder::new(m, self.law));
            }
            _ => {}
        }
    }

    fn at_frame_boundary(&self) -> bool {
        self.symbol.is_multiple_of(INTERVALS as u64)
    }

    /// Change to `out` at the next place the current signal can end.
    pub(super) fn change(&mut self, out: Out) {
        self.pending = Some(out);
    }

    pub(super) fn next(&mut self) -> f64 {
        let level = self.next_level();
        if self.out != Out::Silence {
            self.symbol += 1;
        }
        level
    }

    fn next_level(&mut self) -> f64 {
        let w = 16 + self.uinfo;
        loop {
            match self.out {
                Out::Silence => {
                    if let Some(next) = self.pending.take() {
                        self.start(next);
                        continue;
                    }
                    return 0.0;
                }
                Out::Sd | Out::SdBar => {
                    let frames = if self.out == Out::Sd { SD_FRAMES } else { SD_BAR_FRAMES };
                    if self.count == frames * INTERVALS {
                        self.start(if self.out == Out::Sd { Out::SdBar } else { Out::Trn1d });
                        continue;
                    }
                    // {+W, +0, +W, -W, -0, -W} (8.4.4), turned over for
                    // S-bar-d.
                    let pattern = [(w, true), (0, true), (w, true), (w, false), (0, false), (w, false)];
                    let (u, positive) = pattern[self.count % INTERVALS];
                    self.count += 1;
                    return self.level(u, positive ^ (self.out == Out::SdBar));
                }
                Out::Trn1d => {
                    if self.count >= self.trn1d_symbols && self.at_frame_boundary() {
                        // 8.4.2: "The differential encoder shall be
                        // initialized with the final symbol of the transmitted
                        // TRN1d" -- which `sign` already is.
                        self.start(Out::Jd);
                        continue;
                    }
                    self.count += 1;
                    self.sign = self.scrambler.scramble(true);
                    return self.level(self.uinfo, self.sign);
                }
                Out::Jd | Out::JdPrime => {
                    if self.bits.is_empty() {
                        if self.out == Out::JdPrime {
                            let next = self.after_jd_prime;
                            self.start(next);
                            continue;
                        }
                        if let Some(next) = self.pending.take() {
                            self.start(next);
                            continue;
                        }
                        self.bits.extend(self.jd.clone());
                    }
                    let bit = self.bits.pop_front().unwrap_or(false);
                    self.sign ^= self.scrambler.scramble(bit);
                    return self.level(self.uinfo, self.sign);
                }
                Out::Dil => {
                    if self.dil.is_empty() {
                        self.start(Out::Ri);
                        continue;
                    }
                    let at = self.count % self.dil.len();
                    // "The sequence shall be terminated on a DIL-segment
                    // boundary."
                    if (at == 0 || self.dil_ends.contains(&at))
                        && let Some(next) = self.pending.take()
                    {
                        self.start(next);
                        continue;
                    }
                    self.count += 1;
                    let (u, positive) = self.dil[at];
                    return self.level(u, positive);
                }
                Out::Scr => {
                    if self.count.is_multiple_of(INTERVALS)
                        && let Some(next) = self.pending.take()
                    {
                        self.start(next);
                        continue;
                    }
                    self.count += 1;
                    self.sign ^= self.scrambler.scramble(true);
                    return self.level(self.uinfo, self.sign);
                }
                Out::Hush => {
                    if self.at_frame_boundary()
                        && let Some(next) = self.pending.take()
                    {
                        self.start(next);
                        continue;
                    }
                    return self.level(0, true);
                }
                Out::Ri | Out::RiBar | Out::Rd | Out::RdBar | Out::Rt | Out::RtBar => {
                    let bar = matches!(self.out, Out::RiBar | Out::RdBar | Out::RtBar);
                    if self.at_frame_boundary() {
                        // Straight to SUVd after R-bar-t: no TRN2d (9.8.1.1.4).
                        if self.out == Out::RtBar && self.count == R_BAR_FRAMES * INTERVALS {
                            self.start(Out::Mp);
                            continue;
                        }
                        if self.out == Out::Rt && self.count >= RD_SYMBOLS {
                            self.start(Out::RtBar);
                            continue;
                        }
                        if bar && self.count == R_BAR_FRAMES * INTERVALS {
                            self.start(Out::Trn2d);
                            continue;
                        }
                        if self.out == Out::Rd && self.count >= RD_SYMBOLS {
                            self.start(Out::RdBar);
                            continue;
                        }
                        if self.out == Out::Ri
                            && self.count >= RI_SYMBOLS
                            && let Some(next) = self.pending.take()
                        {
                            self.start(next);
                            continue;
                        }
                    }
                    // "+ + + - - -", and the other way round for R-bar. Ri is
                    // UINFO throughout; Rd is "the highest power PCM codeword
                    // from the data mode constellation of each data frame
                    // interval" (8.6.4).
                    let interval = (self.symbol % INTERVALS as u64) as usize;
                    let ucode = match self.out {
                        Out::Ri | Out::RiBar => self.uinfo,
                        Out::Rt | Out::RtBar => self.rt_codes[interval],
                        _ => self.r_codes[interval],
                    };
                    self.count += 1;
                    return self.level(ucode, (interval < 3) ^ bar);
                }
                Out::Trn2d | Out::Mp | Out::Ed | Out::B1d | Out::Data => {
                    if self.frame.is_empty() {
                        // A frame goes once the shaper has seen as far past
                        // it as ld asks (5.4.5.5); until then another is
                        // mapped, of this signal or of the one after it.
                        match self.encoder.as_mut().and_then(|e| e.pop(false)) {
                            Some(frame) => self.emit(frame),
                            None => {
                                if !self.frame_boundary_change() {
                                    self.map_frame();
                                }
                                continue;
                            }
                        }
                    }
                    return self.frame.pop_front().unwrap_or(0.0);
                }
            }
        }
    }

    /// Where a signal made of data frames moves on, at a frame boundary: as
    /// the frames are mapped, which with look-ahead is ahead of where they go.
    /// True if it did, or if what the encoder still held went first.
    fn frame_boundary_change(&mut self) -> bool {
        // A change held back last boundary because the shaper still had a
        // frame of the old signal to give up. It goes first, and the match
        // below does not run, so nothing is counted twice.
        if let Some(out) = self.flush_then.take() {
            self.start(out);
            return true;
        }
        let next = match self.out {
            Out::Trn2d if self.count >= self.trn2d_min.max(TRN2D_FRAMES) && !self.hold_trn2d => Some(Out::Mp),
            Out::Mp if self.bits.is_empty() => {
                if self.count > 0 {
                    self.mps_sent += 1;
                    if self.sending_acknowledged {
                        self.acknowledged += 1;
                    }
                }
                let next = self.pending.take();
                if next.is_none() {
                    let frame_bits = self.encoder.as_ref().map_or(1, Encoder::frame_bits);
                    self.sending_acknowledged = self.mp_ack;
                    if let Some(info) = self.up_once.take().or_else(|| self.up_info.clone()) {
                        // V.92: SUVd or CPd, a whole number of frames.
                        let mut info = info;
                        info.resize(info.len().div_ceil(frame_bits.max(1)) * frame_bits.max(1), false);
                        self.bits.extend(info);
                    } else {
                        // A whole MP, or MP' once the far end's CP has come.
                        let mp = self.mp.unwrap_or_default();
                        let mp = if self.mp_ack { mp.acknowledged() } else { mp };
                        self.bits.extend(sequences::mp_bits(&mp, frame_bits));
                    }
                }
                next
            }
            Out::Ed if self.count >= ED_FRAMES && self.hush_after_ed => {
                self.hush_after_ed = false;
                Some(Out::Hush)
            }
            Out::Ed if self.count >= ED_FRAMES && !self.hold_ed && self.data_mode.is_some() => Some(Out::B1d),
            Out::B1d if self.count == B1D_FRAMES => Some(Out::Data),
            // Consume the request before flushing: otherwise it survives into MP.
            Out::Data => self.pending.take(),
            _ => None,
        };
        let Some(out) = next else { return false };
        // B1d starts the coding again and Rd is not coded at all: frames
        // already mapped carry what they were mapped from, and go first --
        // and the change waits for them, rather than being dropped with them.
        let continues = matches!(out, Out::Mp | Out::Ed | Out::Data);
        if !continues && let Some(frame) = self.encoder.as_mut().and_then(|e| e.pop(true)) {
            self.emit(frame);
            self.flush_then = Some(out);
            return true;
        }
        if self.out == Out::Data {
            self.pending = None;
        }
        self.start(out);
        true
    }

    /// Map one data frame of the current signal.
    fn map_frame(&mut self) {
        let Some(d) = self.encoder.as_ref().map(Encoder::frame_bits) else {
            self.frame.extend([0.0; INTERVALS]);
            return;
        };
        let source: Vec<bool> = match self.out {
            Out::Trn2d | Out::B1d => vec![true; d],
            Out::Ed => vec![false; d],
            Out::Mp => (0..d).map(|_| self.bits.pop_front().unwrap_or(false)).collect(),
            _ => (0..d).map(|_| self.data.pop_front().unwrap_or(true)).collect(),
        };
        let bits: Vec<bool> = source.into_iter().map(|b| self.scrambler.scramble(b)).collect();
        if let Some(encoder) = self.encoder.as_mut() {
            encoder.push(&bits);
        }
        self.count += 1;
    }

    /// One data frame out.
    fn emit(&mut self, frame: Frame) {
        let law = self.law;
        self.frame.extend(frame.amplitudes(law).iter().map(|&a| f64::from(a) / 32768.0));
    }
}

/// Where the digital modem has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    AwaitS,
    Training,
    ReadJa,
    SendJd,
    AwaitFirstReversal,
    AwaitSecondReversal,
    Phase4Cpt,
    Phase4Cp,
    Data,
    Finished,
}

/// `V90_DATA_AT` in samples: the point in this modem's own run where data mode
/// starts, whatever E and B1 did.
///
/// An absolute count, not `samples()`, which is a deadline measured from
/// wherever the caller happens to be standing and so can never be compared
/// against `now`. Seconds, not samples: the hook is read by people.
fn data_sample(seconds: f64) -> u64 {
    (seconds * FS).round() as u64
}

/// `V90_DATA_AT`: the second data mode starts at, whatever E and B1 did.
fn data_at() -> Option<f64> {
    static AT: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        std::env::var("V90_DATA_AT")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| *v > 0.0)
    })
}

/// The read positions, in samples, `V90_DATA_BIAS` asks to be tried in turn
/// once data mode starts: the far end begins a superframe of its own for B1
/// (9.4.2.5), so the sampling instant this receiver locked in phase 4 need not
/// be the one its first data symbol falls on, and the slicer's grid is coarse
/// enough that a signal sampled half a symbol out still reads as locked. One
/// call tries them all; each is held for `V90_DATA_BIAS_HOLD` half symbols.
fn data_bias() -> &'static [f64] {
    static BIAS: std::sync::OnceLock<Vec<f64>> = std::sync::OnceLock::new();
    BIAS.get_or_init(|| {
        std::env::var("V90_DATA_BIAS")
            .map(|v| {
                v.split(',')
                    .filter_map(|part| part.trim().parse::<f64>().ok())
                    .collect::<Vec<f64>>()
            })
            .unwrap_or_default()
    })
}

/// Half symbols each read position is held for.
fn data_bias_hold() -> u32 {
    static HOLD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *HOLD.get_or_init(|| {
        std::env::var("V90_DATA_BIAS_HOLD")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(800)
    })
}

/// Where `V90_DATA_POINTS` asks for the equalised points the data-mode decoder
/// is fed to be written, one per line as re im: what the far end's signal looks
/// like before anything decided what it meant.
fn data_points() -> Option<std::fs::File> {
    use std::sync::Mutex;
    static PATH: Mutex<Option<(std::path::PathBuf, Option<std::fs::File>)>> = Mutex::new(None);
    let want = std::env::var_os("V90_DATA_POINTS")?;
    let mut guard = PATH.lock().ok()?;
    if guard.is_none() {
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&want).ok();
        *guard = Some((std::path::PathBuf::from(&want), file));
    }
    guard.as_mut()?.1.as_mut()?.try_clone().ok()
}

/// Where the replay cases' equalised points go, when `V90_ABC_POINTS` names a
/// file. Appended, and every row is tagged `A` or `C` so two calls can share it.
fn abc_points() -> Option<std::fs::File> {
    use std::sync::Mutex;
    static PATH: Mutex<Option<(std::path::PathBuf, Option<std::fs::File>)>> = Mutex::new(None);
    let want = std::env::var_os("V90_ABC_POINTS")?;
    let mut guard = PATH.lock().ok()?;
    if guard.is_none() {
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&want).ok();
        *guard = Some((std::path::PathBuf::from(&want), file));
    }
    guard.as_mut()?.1.as_mut()?.try_clone().ok()
}

/// Two more receivers, and the echo path the third is shown instead of ours.
///
/// This is the decisive test of whether the echo canceller is what is keeping
/// the constellation away, and it is run on the live call rather than offline
/// because the receiver's state is the thing that cannot be reconstructed: it
/// has been adapting its equaliser and its timing loop for the whole call, and a
/// fresh receiver on the same samples is answering a different question.
///
/// The receiver that produces the V.90 data-mode constellation is
/// `v34::receiver::Receiver` -- V.90's upstream is V.34-shaped and reuses it --
/// so that is what is cloned, from the state it had reached at data-mode entry,
/// and all three are fed the same samples from then on. The only difference
/// between them is the echo:
///
///   the live one  what the engine was given: the line less the canceller's echo
///   `a`           the line, uncancelled
///   `c`           the line less a path estimated independently of the engine
///
/// The independent path arrives as taps, from `V90_ABC_PATH`, rather than being
/// estimated here. Estimating it with the code under test could only show that
/// the code agrees with itself.
#[derive(Debug, Clone)]
struct Abc {
    /// The line, uncancelled.
    a: Receiver,
    /// The line less the independent path.
    c: Receiver,
    /// The path, in the echo filter's own frame: tap `k` is the reference sample
    /// `delay - taps / 2 + k` ago.
    path: Vec<f64>,
    delay: usize,
    /// The transmit reference, so the path can be predicted from the same signal
    /// the live filter predicts it from. The echo is a reflection of *our* send,
    /// not of the line, and predicting it from the line would be a different
    /// filter altogether.
    seen: VecDeque<f64>,
    /// The same two series, kept for the estimate, and the estimate's own
    /// verdict. `path` is empty until the window is long enough to fit one.
    fit_x: VecDeque<f64>,
    fit_r: VecDeque<f64>,
    /// Whether the path has been estimated.
    ///
    /// Not tested by whether `path` is empty: the placeholder is a zero-filled
    /// vector of the right length, so it is not empty, and with `is_empty` as
    /// the test the estimate never ran, both replay receivers were fed, and
    /// cases A and C were the same signal.
    fitted: bool,
    /// What the correlation scan found, and what the fit achieved on it.
    scanned: usize,
    scan_corr: f64,
    erle: f64,
}

/// How many data-mode samples the replay's own estimate is taken over. Sixteen
/// per tap, which is what the DIL's own solve is held to.
const ABC_FIT: usize = 8_192;
/// The delay range the scan looks in, in samples, the same 80 ms to 384 ms the
/// canceller's own lock searches.
const ABC_LO: usize = 640;
const ABC_HI: usize = 3_072;

impl Abc {
    /// Find the path, by correlation for the delay and then by least squares.
    fn estimate(&mut self) {
        let x: Vec<f64> = self.fit_x.iter().copied().collect();
        let r: Vec<f64> = self.fit_r.iter().copied().collect();
        let n = x.len();
        let sx = (x.iter().map(|v| v * v).sum::<f64>() / n as f64).sqrt();
        let sr = (r.iter().map(|v| v * v).sum::<f64>() / n as f64).sqrt();
        if sx <= 0.0 || sr <= 0.0 {
            return;
        }
        // The strongest lag our own transmit explains. The far end is talking
        // throughout, so this is the only part of the line that is a reflection
        // of what we sent -- which is exactly the part case C is about.
        let mut best = (0.0f64, ABC_LO);
        let mut lag = ABC_LO;
        while lag < ABC_HI {
            if lag + 64 < n {
                let mut c = 0.0;
                for i in lag..n {
                    c += x[i] * r[i - lag];
                }
                c /= ((n - lag) as f64 * sx * sr);
                if c.abs() > best.0 {
                    best = (c.abs(), lag);
                }
            }
            lag += 8;
        }
        self.scanned = best.1;
        self.scan_corr = best.0;
        let taps = self.path.len();
        let d0 = best.1 as isize - (taps / 2) as isize;
        let Some(w) = dsp::linalg::echo_path(&r, &x, d0, taps, 1.0e-6) else {
            return;
        };
        // What the fit achieved, on the window it was taken over, against no
        // cancellation at all. In sample this is the least flattering place to
        // be measured, and it is the number the log should carry.
        let mut e0 = 0.0f64;
        let mut e1 = 0.0f64;
        for i in 0..n {
            let mut y = 0.0;
            for (k, &wk) in w.iter().enumerate() {
                if wk == 0.0 {
                    continue;
                }
                let j = i as isize - d0 - k as isize;
                if j >= 0 && (j as usize) < n {
                    y += wk * r[j as usize];
                }
            }
            let d = x[i] - y;
            e0 += x[i] * x[i];
            e1 += d * d;
        }
        self.erle = 10.0 * (e0 / e1.max(1e-30)).log10();
        self.path = w;
        self.fitted = true;
        self.delay = best.1;
        self.seen.clear();
        eprintln!(
            "  v90: A/B/C path estimated over {ABC_FIT} data-mode samples: delay {}, \
             correlation {:.3}, in-window ERLE_tx {:.1} dB, norm {:.4}",
            self.delay,
            self.scan_corr,
            self.erle,
            self.path.iter().map(|v| v * v).sum::<f64>().sqrt()
        );
    }

    /// The line less this path's echo.
    fn predicted(&self, line: f64) -> f64 {
        let n = self.seen.len();
        if n == 0 {
            return line;
        }
        // Every tap has to be able to reach its own reference sample, so the
        // ring has to be at least `delay + taps` long. Sized by the tap count
        // alone it was 1024 samples for a 1880-sample delay, every read fell off
        // the end, the prediction was exactly zero, and cases A and C came out
        // byte-identical -- 321 957 points each, E[z^8] of 8.4 for both. The
        // decisive experiment was a no-op and read as "the echo is not the
        // problem", which is the one thing it must never read.
        if n < self.delay + self.path.len() {
            return line;
        }
        let last = n - 1;
        let d0 = self.delay as isize - (self.path.len() / 2) as isize;
        let mut y = 0.0;
        for (k, &w) in self.path.iter().enumerate() {
            if w == 0.0 {
                continue;
            }
            let j = last as isize - d0 - k as isize;
            if j >= 0 && (j as usize) < n {
                y += w * self.seen[j as usize];
            }
        }
        line - y
    }
}

/// The digital modem, phase 3 on.
#[derive(Debug, Clone)]
pub struct Modem {
    settings: Settings,
    pub now: u64,
    stage: Stage,
    status: Status,
    deadline: Option<(u64, &'static str)>,
    source: Source,
    rx: Receiver,
    /// Two more copies of `rx` for the A/B/C replay. See [`Self::abc_arm`].
    abc: Option<Abc>,
    reader: Reader,
    in_trn: bool,
    trn_symbols: usize,
    ja: DescriptorFinder,
    cps: CpFinder,
    ones: usize,
    md_until: Option<u64>,
    md_waited: bool,
    descriptor: Option<Descriptor>,
    /// When the S-bar now awaited in phase 3 was asked for: J'd going
    /// out, then the first S-bar. Neither answer is back sooner than a
    /// round trip.
    dil_asked_at: u64,
    /// The line's round trip from the echo canceller's lock, if it has one.
    line_round_trip: Option<f64>,
    cpt: Option<Cp>,
    cp: Option<Cp>,
    /// The last CP that was accepted, kept past the renegotiation that takes
    /// `cp` away. `V90_DATA_AT` needs one to build data mode from, and on a
    /// recording the renegotiation at 23.5 s has usually taken it by the time
    /// the recorded data mode arrives.
    cp_kept: Option<Cp>,
    far_e: bool,
    decoder: Option<UpstreamDecoder>,
    acquirer: Option<UpstreamAcquirer>,
    /// One deadline spans repeated receive-only searches. They emit no bits,
    /// so the LAPM CRC counter cannot time out a failed search for us.
    acquisition_since: Option<u64>,
    acquisition_rate_recovery: bool,
    blind_acquisition_started: bool,
    b1_left: usize,
    /// How many equalised points `V90_DATA_POINTS` has taken this call.
    points_written: usize,
    /// Which of `data_bias()`'s read positions is in use, and how many half
    /// symbols are left on it.
    bias_at: usize,
    bias_left: u32,
    received: Vec<bool>,
    upstream_rate: u32,
    phase3_snr: Option<f64>,
    /// The analogue modem's tone A, which starts a retrain (9.5.1.2), and
    /// whether one is wanted.
    retrain_watch: RetrainWatch,
    wants_retrain: bool,
    data_lost_since: Option<u64>,
    /// Receive resynchronization restores the grid, but not the data-frame clock.
    data_slips: u32,
    /// What asked for the retrain, for the transcript: the tone, the
    /// deadline's own words, or the modem above.
    retrain_why: Option<&'static str>,
    /// What phases 3 and 4 have done, a line each, for the transcript
    /// (see [`Self::take_trace`]).
    trace: Vec<String>,
    /// The loudest thing to have arrived since phase 4 began: a far end
    /// sending sequences this end cannot parse and a far end that has gone
    /// quiet look the same from the CP tally alone, and do not from this.
    far_peak: f64,
    /// When phase 4 last said what the receiver thought of the signal.
    phase4_note: u64,
    /// The stage the last sample was in, so a change can be said for.
    last_stage: Stage,
    /// When the Ed last went out, and how many times it has been offered.
    ed_at: Option<u64>,
    ed_tries: u32,
    /// When an Ed ahead of the CP is due on a very long round trip, and
    /// whether the one out went that way.
    early_ed_at: Option<u64>,
    ed_early: bool,
    /// When this phase 4's first CP came.
    first_cp_at: Option<u64>,
    /// When this phase 4's CPt came, and the gap from CPt to first CP that
    /// the modem has shown on this call (kept across start-ups by the caller).
    cpt_heard_at: Option<u64>,
    cpt_to_cp: Option<f64>,
    start_failed: bool,
    /// The longest run of ones the E search has come to, when, and how many
    /// E sequences have been read whole.
    e_near: usize,
    e_near_at: u64,
    e_read: u32,
    /// When R-bar-i last went out, whether an answer is still coming, how
    /// many times the transition has been offered, and when R is to be held
    /// before the next R-bar-i.
    rbar_at: Option<u64>,
    rbar_tries: u32,
    retry_at: Option<u64>,
    /// The analogue modem's S after Ja, and when it has to have come by.
    s_heard: bool,
    jd_listening: bool,
    /// When Jd began, and whether an S too soon to answer it was mentioned.
    jd_at: u64,
    early_s_said: bool,
    /// A reversal of the analogue modem's S too soon to answer J'd, while no
    /// S has been heard since: see [`EARLY_S_BAR`].
    early_s_bar: Option<u64>,
    s_deadline: Option<u64>,
    /// The analogue modem's S and S-bar, which begin or answer a rate
    /// renegotiation (9.6.1.2); whether S-bar has been heard in this one.
    s_watch: SWatch,
    far_s_bar: bool,
    /// Whether the analogue modem is still sending, in data mode.
    far_end: super::carrier::Watch,
    far_end_went: bool,
    renegotiating: bool,
    clearing: bool,
    renegotiations: u32,
    /// The upstream no faster than this, as a multiple of 2400, from a
    /// renegotiation this end began.
    upstream_cap: Option<u8>,
    /// V.92 PCM upstream, which takes over everything when INFO1a asked for
    /// it (Table 18).
    pcm: Option<Box<super::pcmup::Machine>>,
    /// Downstream symbols still to leave out (`slip_downstream`).
    down_slips: u32,
}

impl Modem {
    /// Phase 3 for V.92 PCM upstream, from INFO1a's Table 18 request.
    pub fn new_pcm_upstream(settings: Settings, request: crate::v92::PcmUpstreamRequest) -> Self {
        let mut modem = Self::new(settings);
        modem.pcm = Some(Box::new(super::pcmup::Machine::new(&settings, request)));
        modem.deadline = None;
        modem
    }

    /// Whether this is a V.92 PCM upstream start-up.
    pub fn pcm_upstream(&self) -> bool {
        self.pcm.is_some()
    }

    /// Phase 3 from its start: the moment INFO1a has arrived.
    pub fn new(settings: Settings) -> Self {
        let mut rx = Receiver::new(settings.upstream, FS);
        rx.hunt_full_s();
        let mut modem = Self {
            settings,
            now: 0,
            stage: Stage::AwaitS,
            status: Status::Running,
            deadline: None,
            source: Source::new(settings.law, settings.uinfo, settings.jd, settings.habits.trn1d),
            rx,
            abc: None,
            reader: Reader::new(Mode::Answer),
            in_trn: true,
            trn_symbols: 0,
            ja: DescriptorFinder::default(),
            cps: CpFinder::default(),
            ones: 0,
            md_until: None,
            md_waited: false,
            descriptor: None,
            dil_asked_at: 0,
            line_round_trip: None,
            cpt: None,
            cp: None,
            far_e: false,
            decoder: None,
            acquirer: None,
            acquisition_since: None,
            acquisition_rate_recovery: false,
            blind_acquisition_started: false,
            b1_left: 0,
        cp_kept: None,
            points_written: 0,
            bias_at: 0,
            bias_left: 0,
            received: Vec::new(),
            upstream_rate: 0,
            phase3_snr: None,
            retrain_watch: RetrainWatch::new(Role::Answer, FS),
            wants_retrain: false,
            data_lost_since: None,
            data_slips: 0,
            retrain_why: None,
            trace: Vec::new(),
            far_peak: 0.0,
            phase4_note: 0,
            last_stage: Stage::AwaitS,
            ed_at: None,
            ed_tries: 0,
            early_ed_at: None,
            ed_early: false,
            first_cp_at: None,
            cpt_heard_at: None,
            cpt_to_cp: None,
            start_failed: false,
            e_near: 0,
            e_near_at: 0,
            e_read: 0,
            rbar_at: None,
            rbar_tries: 0,
            retry_at: None,
            s_heard: false,
            jd_listening: false,
            jd_at: 0,
            early_s_said: false,
            early_s_bar: None,
            s_deadline: None,
            s_watch: SWatch::default(),
            far_s_bar: false,
            far_end: super::carrier::Watch::new(FS),
            far_end_went: false,
            renegotiating: false,
            clearing: false,
            renegotiations: 0,
            upstream_cap: None,
            pcm: None,
            down_slips: 0,
        };
        // 9.4.1: B1 "within 15 s plus 5 round-trip delays after receiving
        // INFO1a".
        modem.deadline = Some((modem.samples(15.0 + 5.0 * settings.round_trip), "no B1 from the analogue modem"));
        modem
    }

    fn samples(&self, seconds: f64) -> u64 {
        self.now + (seconds * FS).round() as u64
    }

    pub fn status(&self) -> Status {
        if let Some(p) = &self.pcm { return p.status(); }
        self.status
    }

    /// Whether the analogue modem's signal is there: in data mode, or in a
    /// renegotiation begun from it.
    pub fn carrier(&self) -> bool {
        if let Some(p) = &self.pcm { return p.carrier(); }
        self.watching().is_some()
    }

    /// Whether the call ended because the analogue modem stopped sending.
    pub fn far_end_went(&self) -> bool {
        if self.pcm.is_some() { return false; }
        self.far_end_went
    }

    /// Whether the far end's level is being watched, and whether what
    /// arrives is data mode's to learn from: in data mode, and in phase 4
    /// again from it -- a renegotiation, and the moment after one.
    fn watching(&self) -> Option<bool> {
        match self.status {
            Status::Connected { .. } => Some(!self.renegotiating),
            Status::Running if self.renegotiations > 0 => Some(false),
            _ => None,
        }
    }

    pub fn phase(&self) -> &'static str {
        if let Some(p) = &self.pcm { return p.phase(); }
        match self.stage {
            Stage::AwaitS | Stage::Training | Stage::ReadJa => "V.90 phase 3: training",
            Stage::SendJd => "V.90 phase 3: Jd",
            Stage::AwaitFirstReversal | Stage::AwaitSecondReversal => "V.90 phase 3: DIL",
            Stage::Phase4Cp if self.renegotiating => "V.90 rate renegotiation",
            Stage::Phase4Cpt | Stage::Phase4Cp => "V.90 phase 4",
            Stage::Data => "V.90 data",
            Stage::Finished => "V.90 finished",
        }
    }

    /// The DIL the analogue modem asked for.
    pub fn descriptor(&self) -> Option<&Descriptor> {
        if let Some(p) = &self.pcm { return p.descriptor(); }
        self.descriptor.as_ref()
    }

    pub fn cp(&self) -> Option<&Cp> {
        self.cp.as_ref()
    }

    pub fn cpt(&self) -> Option<&Cp> {
        self.cpt.as_ref()
    }

    pub fn phase3_snr(&self) -> Option<f64> {
        if let Some(p) = &self.pcm { return p.phase3_snr(); }
        self.phase3_snr
    }

    /// The analogue modem's last upstream symbol, once phase 3 has trained
    /// the receiver.
    pub fn last_point(&self) -> Option<(f64, f64)> {
        self.rx.last_point().map(Into::into)
    }

    /// The largest coordinate the upstream's points reach, at the unit mean
    /// power [`Self::last_point`] gives them in.
    pub fn upstream_peak(&self) -> f64 {
        match self.decoder.as_ref() {
            Some(decoder) => decoder.peak(),
            None if self.rx.size() == Size::Sixteen => 3.0 / 10f64.sqrt(),
            None => std::f64::consts::FRAC_1_SQRT_2,
        }
    }

    /// Points the upstream is being decided against: four or sixteen in
    /// training, and data mode's L once B1 has begun.
    pub fn upstream_points(&self) -> usize {
        match self.decoder.as_ref() {
            Some(decoder) => decoder.params().framing.l,
            None if self.rx.size() == Size::Sixteen => 16,
            None => 4,
        }
    }

    pub fn take_bits(&mut self) -> Vec<bool> {
        if let Some(p) = self.pcm.as_mut() { return p.take_bits(); }
        std::mem::take(&mut self.received)
    }

    /// Whether V.90's phase 2 should be run again: read once, and cleared.
    /// The line's round trip as the echo canceller measured it, when it has
    /// a confident lock.
    pub fn set_line_round_trip(&mut self, seconds: f64) {
        self.line_round_trip = (seconds > 0.0).then_some(seconds);
    }

    /// The modem's gap from CPt to its first CP, as a start-up of this call
    /// measured it (see [`ED_AFTER_FIRST_CP`]); handed to the next start-up.
    pub fn cpt_to_cp(&self) -> Option<f64> {
        self.cpt_to_cp
    }

    pub fn set_cpt_to_cp(&mut self, seconds: f64) {
        self.cpt_to_cp = (2.5..4.0).contains(&seconds).then_some(seconds);
    }

    pub fn take_retrain(&mut self) -> bool {
        if let Some(p) = self.pcm.as_mut() { return p.take_retrain(); }
        std::mem::take(&mut self.wants_retrain)
    }

    /// Start a retrain (9.5.1.1).
    pub fn start_retrain(&mut self) {
        if let Some(p) = self.pcm.as_mut() { return p.start_retrain(); }
        self.retrain_why = Some("asked for by the modem above");
        self.wants_retrain = true;
    }

    /// What asked for the retrain, once one has been asked for.
    pub fn retrain_why(&self) -> Option<&'static str> {
        if let Some(p) = &self.pcm { return p.retrain_why(); }
        self.retrain_why
    }

    /// What phases 3 and 4 have done, a line each, kept until whoever is
    /// above takes them.
    pub fn take_trace(&mut self) -> Vec<String> {
        if let Some(p) = self.pcm.as_mut() { self.trace.extend(p.take_trace()); }
        std::mem::take(&mut self.trace)
    }

    fn say(&mut self, line: impl Into<String>) {
        self.trace.push(line.into());
    }

    /// How the CP finder has done, for the transcript: candidates the far
    /// end's sequences began, and how many parsed. Zero of many is a far
    /// end talking and this end not hearing; zero of zero is silence.
    /// Whether the far modem is known to be sending nothing at this instant.
    ///
    /// True over the DIL, and only there: 9.3.1.6 has the analogue modem
    /// answer Jd' with S-bar and then leave the line to this end until the
    /// S reversal that ends the DIL. That is the one window in a call where
    /// the far modem is silent *and* this end is transmitting something wide
    /// -- the DIL is four points of 22 666 bit/s -- so it is the one window in
    /// which an echo filter can learn a path that is not one G.711 codeword
    /// turned over. The echo filter is told; it cannot work it out for itself,
    /// because a line loud with this end's own transmission is loud in every
    /// window.
    pub fn far_end_silent(&self) -> bool {
        if let Some(p) = &self.pcm { return p.echo_training_window(); }
        self.stage == Stage::AwaitSecondReversal && self.source.out == Out::Dil
    }

    /// Collect the full transmitted DIL, including its delayed response to Jd'.
    /// Waiting for the first detected reversal lost almost the entire window
    /// in provider captures. The FIR fit discards its delay/tap warm-up rows;
    /// selection is still checked on independent post-DIL samples.
    pub fn echo_training_window(&self) -> bool {
        if let Some(p) = &self.pcm { return p.echo_training_window(); }
        matches!(self.stage, Stage::AwaitFirstReversal | Stage::AwaitSecondReversal)
            && self.source.out == Out::Dil
    }

    /// The analogue modem silent by 9.3.2.4 while this end sends TRN1d and
    /// Jd and listens for its S (9.3.2.7): the line carries only this end's
    /// own transmission coming back.
    pub fn awaiting_s(&self) -> bool {
        self.pcm.is_none()
            && self.stage == Stage::SendJd
            && matches!(self.source.out, Out::Trn1d | Out::Jd)
            && !self.s_heard
    }

    /// From TRN1d to phase 4: the line carries this end's own TRN1d, Jd, J'd
    /// and DIL coming back and, from the analogue modem, silence and then S
    /// and its reversals. A filter that adds to the line here is left out
    /// (the ffi's `Echo::do_no_harm`).
    pub fn echo_judged(&self) -> bool {
        self.pcm.is_none()
            && match self.stage {
                Stage::SendJd => matches!(self.source.out, Out::Trn1d | Out::Jd | Out::JdPrime | Out::Dil),
                Stage::AwaitFirstReversal | Stage::AwaitSecondReversal => true,
                _ => false,
            }
    }

    /// A zero-DIL Quick Connect caller stops Ja upon Sd/S-bar-d and stays
    /// silent until Jd. Wait a round trip plus settling before using TRN1d
    /// to measure echo; that call will not provide the usual DIL window.
    pub fn quick_echo_training_window(&self)->bool {
        if self.pcm.is_some() { return false; }
        self.stage==Stage::SendJd && self.source.out==Out::Trn1d
            && self.descriptor.as_ref().is_some_and(|d| d.is_empty())
            && self.source.count>((self.settings.round_trip+0.080)*FS) as usize
    }
    pub fn received_cp_sequences(&self) -> usize { self.cps.tally().1 }

    fn cp_tally(&self) -> String {
        let (seen, taken) = self.cps.tally();
        format!("CP sequences: {seen} begun, {taken} parsed, loudest arrival {:.4}", self.far_peak)
    }

    /// How close the E search came, and when: the E is twenty unbroken
    /// descrambled ones, so a run of eighteen or more means something shaped
    /// like one went past.
    fn e_run(&self) -> String {
        if self.e_near == 0 {
            return "none".to_string();
        }
        format!("{} at {:.3} s", self.e_near, self.e_near_at as f64 / FS)
    }

    /// Rate renegotiations and cleardowns since the call began, from either
    /// end.
    pub fn renegotiations(&self) -> u32 {
        self.renegotiations
    }

    /// Start a rate renegotiation from data mode (9.6.1.1), asking the
    /// analogue modem to send no faster than `upstream`, a multiple of 2400.
    /// False, and nothing done, outside data mode.
    pub fn renegotiate(&mut self, upstream: u8) -> bool {
        if self.pcm.is_some() { let _ = upstream; return false; }
        if !self.in_data_mode() {
            return false;
        }
        self.upstream_cap = Some(upstream);
        self.begin_renegotiation(true);
        true
    }

    /// Begin a rate renegotiation from this end on a PCM upstream link
    /// (V.92 9.8.1.1; see `pcmup::Machine::renegotiate`). False on any other
    /// link or outside data mode.
    /// Tell PCM upstream whether the echo canceller has locked on a path
    /// back from this end (V92_PCM_ECHO unset or auto decides from it).
    pub fn set_echo_path(&mut self, locked: bool) {
        if let Some(p) = self.pcm.as_mut() {
            p.set_echo_path(locked);
        }
    }

    pub fn renegotiate_pcm_up(&mut self, why: &str) -> bool {
        self.pcm.as_mut().is_some_and(|p| p.renegotiate(why))
    }

    /// The last PCM-upstream rate renegotiation was the analogue modem's.
    pub fn renegotiated_by_peer(&self) -> bool {
        self.pcm.as_ref().is_some_and(|p| p.renegotiated_by_peer())
    }

    /// Leave one downstream symbol out (PCM upstream data mode only; see
    /// `pcmup::Machine::slip_downstream`).
    pub fn slip_downstream(&mut self) -> bool {
        if let Some(p) = self.pcm.as_mut() {
            return p.slip_downstream();
        }
        // The same over V.34 upstream: the analogue modem's downstream data
        // frames are the same 6-symbol frames, kept across a renegotiation.
        if self.stage != Stage::Data || !matches!(self.status, Status::Connected { .. }) {
            return false;
        }
        self.down_slips += 1;
        self.say("downstream slipped by one symbol");
        true
    }

    /// Recover framing using measured duplex quality, not the earlier
    /// half-duplex training peak. A healthy path can retain the same rate.
    pub fn recover_upstream_rate(&mut self, current: u8) -> bool {
        if self.pcm.is_some() { let _ = current; return false; }
        if !self.in_data_mode() { return false; }
        let snr = self.rx.snr_db();
        let target = recovery_upstream_limit(snr, self.settings.upstream.baud(), current);
        self.say(format!("receive recovery: measured SNR {snr:.1}dB, upstream limit {} -> {} bit/s", current as u32*2400, target as u32*2400));
        self.renegotiate(target)
    }
    /// End the call from data mode (9.7): a renegotiation whose MP asks for
    /// nothing. False, and nothing done, outside data mode.
    pub fn clear_down(&mut self) -> bool {
        if self.pcm.is_some() { return false; }
        if !self.in_data_mode() {
            return false;
        }
        self.clearing = true;
        self.begin_renegotiation(true);
        true
    }

    fn in_data_mode(&self) -> bool {
        matches!(self.status, Status::Connected { .. }) && !self.renegotiating
    }

    pub fn send_bits(&mut self, bits: &[bool]) {
        if let Some(p) = self.pcm.as_mut() { return p.send_bits(bits); }
        self.source.data.extend(bits.iter().copied());
    }

    pub fn pending_bits(&self) -> usize {
        if let Some(p) = &self.pcm { return p.pending_bits(); }
        self.source.data.len()
    }

    fn fail(&mut self, why: &'static str) {
        self.status = Status::Failed(why);
        self.stage = Stage::Finished;
        self.source.start(Out::Silence);
        self.source.pending = None;
    }

    /// Arm the A/B/C replay: two more copies of the receiver, from the state it
    /// has reached. The path the third is to be shown is estimated from this
    /// call's own data mode once there are samples enough; an empty `path` means
    /// it is not estimated yet, and until it is neither replay receiver is fed,
    /// so the two never see a window the estimate did not cover.
    ///
    /// Called once, when data mode begins. `path` may carry an externally
    /// estimated path, and `delay` is where the lock is.
    /// `path_len` is the *echo* filter's length, not the receiver's: the two
    /// are unrelated and taking the receiver's gave a 31-tap path, which spans
    /// 31 delays and cannot reach a reflection 1319 samples back.
    pub fn abc_arm(&mut self, path: Vec<f64>, delay: usize, path_len: usize) {
        if path_len < 2 || (!path.is_empty() && path.len() != path_len) {
            return;
        }
        let path = if path.is_empty() { vec![0.0; path_len] } else { path };
        self.abc = Some(Abc {
            a: self.rx.clone(),
            c: self.rx.clone(),
            path: path.clone(),
            delay,
            seen: VecDeque::with_capacity(delay + path.len() + 16),
            fitted: !path.iter().all(|v| *v == 0.0),
            fit_x: VecDeque::with_capacity(ABC_FIT + 16),
            fit_r: VecDeque::with_capacity(ABC_FIT + 16),
            scanned: 0,
            scan_corr: 0.0,
            erle: 0.0,
        });
        eprintln!(
            "  v90: A/B/C armed from the receiver state at data mode: {} taps, \
             path norm {:.4}, lock {delay}",
            self.rx.taps().len(),
            path.iter().map(|v| v * v).sum::<f64>().sqrt()
        );
    }

    /// One data-mode sample for the two replay receivers. `line` is what the
    /// engine's own canceller was given as its input and `reference` is our own
    /// transmit at that moment.
    ///
    /// The path for the third case is estimated here, from this call's own data
    /// mode, once there are enough samples: a delay found by correlating the
    /// line against our own transmit, and then a least-squares fit around it.
    /// The delay cannot be assumed, because the DIL's lock and the data mode's
    /// path have been seen 200-odd samples apart on this line, which is more
    /// than half the tap window reaches.
    pub fn abc_feed(&mut self, line: f64, reference: f64) {
        let Some(abc) = self.abc.as_mut() else { return };
        abc.seen.push_back(reference);
        if abc.seen.len() > abc.delay + abc.path.len() {
            abc.seen.pop_front();
        }
        if !abc.fitted {
            abc.fit_x.push_back(line);
            abc.fit_r.push_back(reference);
            if abc.fit_x.len() >= ABC_FIT {
                abc.estimate();
            }
            return;
        }
        let c = abc.predicted(line);
        abc.a.feed(line);
        abc.c.feed(c);
    }

    /// One network sample in, one out.
    pub fn step(&mut self, input: f64) -> f64 {
        if let Some(p) = self.pcm.as_mut() { self.now += 1; return crate::dprof!("pcm", p.step(input)); }
        self.now += 1;
        if let Some(mut f) = rx_dump() {
            let _ = writeln!(f, "{} {:?} {:.6}", self.now, self.stage, input);
        }
        self.far_peak = self.far_peak.max(input.abs());
        crate::dprof!("rx feed", self.rx.feed(input));
        // V90_DATA_AT, in seconds after this modem's V.90 started, starts data
        // mode on the clock whether or not E and B1 were read. The counterpart
        // of V34_DATA_AT, for the same reason: a replay of a recording gets to
        // phase 4 and then gives up waiting for a B1 the recording does carry,
        // and what is wanted is the data mode after it. Only from phase 4, and
        // only with a CP in hand -- the framing, the trellis and the scrambler
        // all come from the CP and the MP.
        if matches!(self.stage, Stage::Phase4Cpt | Stage::Phase4Cp)
            && self.source.mp.is_some()
            && let Some(at) = data_at()
            && self.now >= data_sample(at)
        {
            // A data-mode CP is what heard_e wants, and a recording of a call
            // that reached data mode has one in it -- but a recording whose
            // phase 4 timed out before the analogue modem's CP arrived has
            // only the CPt, and the CPt names the same shaping and the same
            // carrier. The one thing heard_e takes from a CP is the rate, and
            // V90_UP_RATE overrides that outright, so the CPt serves.
            if self.cp.is_none() {
                self.cp = self.cp_kept.clone().or_else(|| self.cpt.clone());
            }
            self.heard_e();
        }
        // Phase 4's own account of the far end, every half second: what the
        // receiver thinks of the signal, so a live call's transcript says
        // whether sequences that do not parse arrived on a locked receiver
        // or a lost one.
        if self.last_stage != self.stage {
            self.last_stage = self.stage;
            if !matches!(self.stage, Stage::AwaitS | Stage::Training) {
                self.say(format!(
                    "stage {:?}: snr {:.1} dB (trained {:.1}), taps {:.2}, slips {}",
                    self.stage,
                    self.rx.snr_db(),
                    self.rx.trained_snr_db(),
                    self.tap_norm(),
                    self.rx.slips()
                ));
                if let Some(mut f) = tap_dump() {
                    let mut text = format!("@stage {:?} {}\n", self.stage, self.now);
                    self.rx.tap_dump(&mut text);
                    let _ = f.write_all(text.as_bytes());
                }
            }
        }
        if matches!(self.stage, Stage::Phase4Cpt | Stage::Phase4Cp) && self.now - self.phase4_note >= FS as u64 / 2 {
            self.phase4_note = self.now;
            if let Some(mut f) = tap_dump() {
                let mut text = String::new();
                use std::fmt::Write as _;
                let _ = writeln!(text, "@ {}", self.now);
                self.rx.tap_dump(&mut text);
                let _ = f.write_all(text.as_bytes());
            }
            self.say(format!(
                "phase 4: snr {:.1} dB, trained {:.1} dB, drift {:+.0} ppm, {} points, {} slips{}, receiver at {} bit/s on {} Hz, taps {:.2}, turn {:+.4}, {}, {}",
                self.rx.snr_db(),
                self.rx.trained_snr_db(),
                self.rx.drift_ppm(),
                match self.rx.size() {
                    Size::Four => 4,
                    Size::Sixteen => 16,
                },
                self.rx.slips(),
                if self.rx.is_lost() { ", LOST" } else { "" },
                self.rx.band().rate.nominal(),
                self.rx.band().carrier(),
                self.tap_norm(),
                self.rx.carrier_turn(),
                format!("E: {} read, longest run of ones {}", self.e_read, self.e_run()),
                self.cp_tally()
            ));
        }
        // The same note once a second in data mode: there the loops are judged
        // against the data grid, and whether that gate is open is the whole of
        // whether the receiver is following the far end's signal.
        if self.stage == Stage::Data && self.now - self.phase4_note >= FS as u64 {
            self.phase4_note = self.now;
            // The same block phase 4 writes, and for the same reason: what the
            // equaliser is being fed is the only way to tell a filter that
            // cannot invert the path from a signal that is not there. The `h`
            // lines are the half-symbol samples after the receive filter and
            // before the equaliser, so a constellation among them is one the
            // filter is throwing away.
            if let Some(mut f) = tap_dump() {
                use std::fmt::Write as _;
                let mut text = String::new();
                let _ = writeln!(text, "@ {}", self.now);
                self.rx.tap_dump(&mut text);
                let _ = f.write_all(text.as_bytes());
            }
            let (error, level) = self.rx.gate();
            self.say(format!(
                "data mode: snr {:.1} dB, taps {:.2}, drift {:+.0} ppm, turn {:+.4}, {} slips{}, error {:.4} against a gate of {:.4} ({}), {}",
                self.rx.snr_db(),
                self.tap_norm(),
                self.rx.drift_ppm(),
                self.rx.carrier_turn(),
                self.rx.slips(),
                if self.rx.is_lost() { ", LOST" } else { "" },
                error,
                level,
                if error < level { "open" } else { "shut" },
                self.rx.band().carrier()
            ));
        }
        // A jitter-buffer jump can leave a clean constellation with the
        // trellis/shell/inversion frame clocks at the wrong position. Obtain
        // a fresh E/B1 boundary rather than decoding that stream indefinitely.
        if self.in_data_mode() && self.b1_left == 0 && self.rx.slips() != self.data_slips {
            self.data_slips = self.rx.slips();
            self.say("receive resynchronization: searching for upstream data framing");
            self.start_upstream_acquisition();
        }
        // A continuous loss of receive lock cannot deliver PPP data. Give
        // brief disturbances time to settle, then use the existing full
        // retrain path rather than leaving the call connected but unreadable.
        self.check_acquisition_deadline();
        if held_loss(&mut self.data_lost_since, self.now,
            self.stage == Stage::Data && self.rx.is_lost())
            && !self.wants_retrain
        {
            self.retrain_why = Some("receive lock lost continuously for five seconds");
            self.say("receive lock lost continuously for five seconds: retrain");
            self.wants_retrain = true;
        }
        match self.watching() {
            Some(learn) => {
                crate::dprof!("far end", self.far_end.feed(input, learn));
                if self.far_end.gone() {
                    // A far end that has hung up says nothing first. Nothing
                    // more goes to it, and the call is over, as if it had
                    // cleared down: a retrain would only call into silence.
                    self.far_end_went = true;
                    self.cleared_down();
                }
            }
            None => self.far_end.reset(),
        }
        // 9.3.1, 9.4.1 and 9.6.1: tone A is the analogue modem retraining.
        self.retrain_watch.far_peak(self.far_peak);
        if self.stage != Stage::Finished && crate::dprof!("tone A watch", self.retrain_watch.feed(input, FS)) {
            self.retrain_why = Some("Tone A from the analogue modem (9.5.2.1)");
            if let Some((on, off, held)) = self.retrain_watch.took() {
                self.say(format!(
                    "tone A taken for a retrain: {on:.4} on the tone, {off:.4} at 150 Hz either side, held {:.0} ms, at {}. {}",
                    held as f64 / FS * 1e3,
                    self.phase(),
                    self.cp_tally()
                ));
            }
            self.wants_retrain = true;
        }
        while let Some(heard) = crate::dprof!("rx heard", self.rx.heard()) {
            if self.stage != Stage::Finished {
                crate::dprof!("heard", self.heard(heard));
            }
        }
        if let Some(until) = self.md_until
            && self.now >= until
        {
            self.md_until = None;
            // 9.3.1.1: MD, then S and S-bar again.
            self.rx.hunt_full_s();
        }
        if let Some((at, why)) = self.deadline
            && self.now > at
            && self.status == Status::Running
        {
            // 9.4.1 and 9.6.1: a start-up or a renegotiation that goes
            // nowhere is a retrain.
            self.deadline = None;
            self.retrain_why = Some(why);
            self.say(format!("{why}: retrain. {}", self.cp_tally()));
            self.wants_retrain = true;
        }
        crate::dprof!("stage", self.stage_step());
        if self.down_slips > 0 && self.stage == Stage::Data && self.source.out == Out::Data {
            self.down_slips -= 1;
            let _ = self.source.next();
        }
        let out = crate::dprof!("source", self.source.next());
        if let Some(sig) = self.source.changed.take() {
            self.say(format!("going out: {}", sig.name()));
        }
        out
    }

    /// From data mode to Rd (9.6.1.1.1, 9.6.1.2.2), and phase 4 after it.
    ///
    /// A caller-initiated change clamps receive data on S, but Rd begins
    /// only after S-to-S-bar (9.6.1.2.1-2), on a data-frame boundary.
    fn begin_renegotiation(&mut self, initiating: bool) {
        let (Some(cp), Some(cpt)) = (self.cp.take(), self.cpt.as_ref()) else { return };
        let Some(training) = Mapping::for_renegotiation(cpt, &cp) else {
            self.fail("the renegotiation has no mapping to train on");
            return;
        };
        self.renegotiations += 1;
        self.renegotiating = true;
        self.status = Status::Running;
        self.source.r_codes = std::array::from_fn(|i| cp.points(i).last().copied().unwrap_or(0));
        self.source.training = Some(training);
        self.source.mp = Some(self.make_mp());
        self.source.mp_ack = false;
        self.source.sending_acknowledged = false;
        self.source.acknowledged = 0;
        self.source.mps_sent = 0;
        self.early_ed_at = None;
        self.ed_early = false;
        self.first_cp_at = None;
        self.source.hold_ed = false;
        if initiating {
            self.source.change(Out::Rd);
            self.arm_long_trip(ED_AFTER_RD);
        }
        self.far_e = false;
        self.far_s_bar = false;
        self.cps = CpFinder::default();
        self.ones = 0;
        self.acquirer = None;
        self.blind_acquisition_started = false;
        if initiating {
            // The analogue modem's data is data until its S (9.6.1.2.1).
            self.s_watch = SWatch::default();
        } else {
            self.clamp();
        }
        let rd = (RD_SYMBOLS + (R_BAR_FRAMES + 1) * INTERVALS) as f64 / FS;
        let wait = RENEGOTIATION_E + 2.0 * self.settings.round_trip + rd;
        self.deadline = Some((self.samples(wait), "no E in the rate renegotiation"));
        self.stage = Stage::Phase4Cp;
    }

    /// The analogue modem's S: circuit 104 clamped, and CP to be read.
    fn clamp(&mut self) {
        self.decoder = None;
        self.b1_left = 0;
        self.rx.set_size(self.renegotiation_size());
    }

    fn heard_far_s_bar(&mut self) {
        if self.renegotiating && self.source.out == Out::Data && self.source.pending.is_none() {
            self.source.change(Out::Rd);
            self.arm_long_trip(ED_AFTER_RD);
            let rd = (RD_SYMBOLS + (R_BAR_FRAMES + 1) * INTERVALS) as f64 / FS;
            self.deadline = Some((self.samples(RENEGOTIATION_E + 2.0 * self.settings.round_trip + rd),
                "no E in the rate renegotiation"));
            self.say("caller S-to-S-bar heard: Rd at the next data-frame boundary");
        }
        self.far_s_bar = true;
        self.cps = CpFinder::default();
        self.ones = 0;
    }

    fn renegotiation_size(&self) -> Size {
        if self.settings.jd.sixteen_in_renegotiation { Size::Sixteen } else { Size::Four }
    }

    /// One end has asked for nothing: the call is over (9.7).
    fn cleared_down(&mut self) {
        self.status = Status::ClearedDown;
        self.stage = Stage::Finished;
        self.renegotiating = false;
        self.source.start(Out::Silence);
        self.source.pending = None;
    }

    fn stage_step(&mut self) {
        match self.stage {
            Stage::SendJd => {
                if self.source.out == Out::Jd && !self.jd_listening {
                    // 9.3.1.4 starts S detection with Jd. An early indication
                    // during Sd/TRN1d must not latch a false S or consume the
                    // receiver's hunt before the caller's actual response.
                    self.rx.hunt();
                    self.s_heard = false;
                    self.jd_listening = true;
                    self.jd_at = self.now;
                    self.early_s_said = false;
                }
                if self.source.out == Out::Trn1d && self.s_deadline.is_none() {
                    let trip = if self.settings.habits.s_wait_counts_round_trip { self.settings.round_trip } else { 0.0 };
                    self.s_deadline = Some(self.samples(S_WITHIN + trip));
                }
                if self.s_heard && self.source.out == Out::Jd && self.source.pending.is_none() {
                    // 9.3.1.5: "complete the current Jd sequence and then
                    // transmit J'd", and the DIL after it.
                    let dil = self.descriptor.as_ref().is_some_and(|d| !d.is_empty());
                    self.source.after_jd_prime = if dil { Out::Dil } else { Out::Ri };
                    self.source.change(Out::JdPrime);
                    self.say("the analogue modem's S is here: Jd' going out");
                    self.stage = Stage::AwaitFirstReversal;
                    self.dil_asked_at = self.now;
                    self.early_s_bar = None;
                } else if self.s_deadline.is_some_and(|at| self.now > at) {
                    // "... it shall initiate a retrain."
                    self.s_deadline = None;
                    self.retrain_why = Some("no S within 5100 ms of TRN1d (9.3.1.5)");
                    self.say("no S within 5100 ms of TRN1d, Jd repeated over it: retrain");
                    self.wants_retrain = true;
                }
            }
            Stage::AwaitFirstReversal
                if self.early_s_bar.is_some_and(|at| {
                    let since = |from: u64| self.now.saturating_sub(from) as f64 / FS;
                    since(at) > EARLY_S_BAR && since(self.dil_asked_at) > self.settings.round_trip + EARLY_S_BAR
                }) =>
            {
                self.early_s_bar = None;
                self.say("no S since that reversal: it was the analogue modem's S-bar, sent without waiting for Jd'");
                self.stage = Stage::AwaitSecondReversal;
                self.dil_asked_at = self.now;
                self.rx.hunt();
            }
            Stage::Phase4Cp if self.clearing => {
                if self.source.out == Out::Mp && self.source.mps_sent >= CLEARDOWN_MPS {
                    self.cleared_down();
                }
            }
            Stage::Phase4Cp => {
                if !self.far_e && !self.blind_acquisition_started
                    && self.cp.as_ref().is_some_and(|cp| cp.acknowledge)
                    && self.source.out == Out::Data
                    && self.ed_at.is_some_and(|at| self.now > at + ((0.25 + 2.0 * self.settings.round_trip) * FS) as u64)
                {
                    self.blind_acquisition_started = true;
                    self.say("CP acknowledged but E missed: verifying upstream data framing");
                    self.start_upstream_acquisition();
                }
                self.early_ed_due();
                // 9.4.1.4: an MP' sent, and CP' or E heard.
                let heard_back = self.cp.as_ref().is_some_and(|cp| cp.acknowledge) || self.far_e;
                if self.source.out == Out::Mp && self.source.acknowledged >= 1 && heard_back && self.source.pending.is_none() {
                    self.say(if self.far_e { "E heard: Ed going out" } else { "CP' heard: Ed going out" });
                    self.ed_at = Some(self.now);
                    self.ed_tries = 1;
                    self.source.change(Out::Ed);
                }
                // The E did not come, and 9.4.2.4 makes the Ed a trigger
                // rather than a handshake: the far modem is still waiting for
                // an MP' or an Ed, so it is offered one again.
                if self.ed_tries > 0
                    && self.ed_tries < ED_TRIES
                    && !self.far_e
                    && self.acquirer.is_none()
                    && self.source.out == Out::Data
                    && self.source.pending.is_none()
                    && self.now > self.ed_at.unwrap_or(0) + (ED_RETRY * FS) as u64
                {
                    self.ed_tries += 1;
                    self.ed_at = Some(self.now);
                    self.source.change(Out::Ed);
                    self.say(format!("no E: Ed again (try {})", self.ed_tries));
                }

                // The transition answered with CP, or it is offered again: a
                // far end that has not seen it keeps sending CPt, and 9.4.2.3
                // is the only thing it has to say before that stops. Only
                // before the first CP, though: a rate renegotiation is in
                // phase 4 with no CP in hand either, and its CP is a long way
                // off, and Rd then CP are there to be read (9.6.1).
                if self.cp.is_none() && !self.renegotiating && self.source.out != Out::Ed {
                    if let Some(at) = self.retry_at
                        && self.now >= at
                        && self.source.out == Out::Ri
                    {
                        self.retry_at = None;
                        self.rbar_at = Some(self.now);
                        self.rbar_tries += 1;
                        self.source.change(Out::RiBar);
                        self.say(format!("R-bar-i again (try {})", self.rbar_tries));
                    } else if let Some(at) = self.rbar_at
                        && self.now > at + (R_BAR_ANSWERED * FS) as u64
                        && self.rbar_tries < R_BAR_TRIES
                        && self.source.out != Out::Ri
                    {
                        self.rbar_at = None;
                        self.retry_at = Some(self.now + (R_BAR_GUARD * FS) as u64);
                        self.source.change(Out::Ri);
                        self.say("no CP after R-bar-i: R again, then R-bar-i once more");
                    }
                }
            }
            Stage::Data => {
                if self.status == Status::Running
                    && !self.renegotiating
                    && self.source.out == Out::Data
                    && self.b1_left == 0
                    && self.decoder.is_some()
                {
                    let downstream = self.cp.as_ref().and_then(|cp| sequences::data_rate(cp.drn)).unwrap_or(0);
                    self.say(format!("B1 done: data mode, {downstream} down, {} up", self.upstream_rate));
                    self.status = Status::Connected { downstream, upstream: self.upstream_rate };
                    self.deadline = None;
                }
                if self.source.out == Out::Mp && self.source.acknowledged >= 1 && self.source.pending.is_none() {
                    self.source.change(Out::Ed);
                }
            }
            _ => {}
        }
    }

    fn heard(&mut self, heard: Heard) {
        match heard {
            Heard::S if self.stage == Stage::SendJd && self.source.out == Out::Jd => {
                // The S that answers Jd cannot be back sooner than Jd can
                // reach the analogue modem: what the hunt takes for S before
                // then is this end's TRN1d coming back as echo (calls 13 and
                // 15 of 2026-11-15, 34 ms into Jd). Keep hunting; a real S
                // goes on until J'd, so it is found again.
                if !self.s_heard && self.now < self.jd_at + (self.soonest_answer() * FS) as u64 {
                    if !self.early_s_said {
                        self.early_s_said = true;
                        self.say(format!("an S {:.0} ms into Jd, sooner than a round trip: not the answer",
                            self.now.saturating_sub(self.jd_at) as f64 * 1000.0 / FS));
                    }
                    self.rx.hunt();
                    return;
                }
                if !self.s_heard {
                    self.say("the analogue modem's S heard");
                }
                self.s_heard = true;
            }
            // The S is still there: what turned over was not its S-bar.
            Heard::S => self.early_s_bar = None,
            Heard::Reversal { at } => self.reversal(at),
            Heard::Trained { snr_db } => {
                if self.stage == Stage::Training {
                    self.say(format!("trained on the analogue modem's S at {snr_db:.1} dB, taps {:.2}", self.tap_norm()));
                    self.phase3_snr = Some(snr_db);
                    self.stage = Stage::ReadJa;
                    self.in_trn = true;
                    self.trn_symbols = 0;
                }
            }
            Heard::Untrained => {
                self.say("the analogue modem's S and TRN did not train this end");
                self.fail("the analogue modem's training sequence did not train this end")
            }
            Heard::Symbol(symbol) => self.symbol(symbol),
        }
    }

    /// The soonest an answer to something sent just now can be back: half a
    /// round trip, taken at 0.8 of itself since a retrain's phase 2 can
    /// measure the trip short, or 0.9 of the line's echo round trip, never
    /// past 0.9 of phase 2's own figure.
    fn soonest_answer(&self) -> f64 {
        let trip = self.settings.round_trip;
        let line = self.line_round_trip.map_or(0.0, |line| 0.9 * line.min(trip));
        (0.4 * trip).max(line)
    }

    fn reversal(&mut self, at: u64) {
        // The first S-bar answers J'd, so it cannot be sent before J'd has
        // reached the analogue modem: half a round trip, taken at 0.8 of
        // itself since a retrain's phase 2 can measure the trip short. The
        // DIL goes out with J'd, so the S-bar that ends it answers nothing
        // newer: it only follows "S for 128T" (9.3.2.8) after the first.
        let soonest = match self.stage {
            // A line with a measured echo shows its round trip directly: J'd
            // out and S-bar back cannot take less (QC call 3, 2026-11-09,
            // 0.82 s line, a false reversal at 377 ms). Never past 0.9 of
            // phase 2's own figure, so an echo lock on something else cannot
            // hold the DIL back.
            Stage::AwaitFirstReversal => self.soonest_answer(),
            Stage::AwaitSecondReversal => 128.0 / self.settings.upstream.baud(),
            _ => 0.0,
        };
        if matches!(self.stage, Stage::AwaitFirstReversal | Stage::AwaitSecondReversal)
            && self.now < self.dil_asked_at + (soonest * FS) as u64
        {
            // (`at` counts the receiver's half-symbols; the clock here is
            // this end's samples, and the reversal was noticed just now.)
            // Too soon to answer J'd (or to end a DIL that has barely left):
            // the analogue modem's S read as reversing. Keep listening.
            self.say(format!("a reversal {:.0} ms after it was asked for, sooner than a round trip: not the answer",
                self.now.saturating_sub(self.dil_asked_at) as f64 * 1000.0 / FS));
            if self.stage == Stage::AwaitFirstReversal && self.source.after_jd_prime == Out::Dil {
                self.early_s_bar = Some(self.now);
            }
            self.rx.hunt();
            return;
        }
        match self.stage {
            Stage::AwaitS => {
                if self.settings.far_md > 0 && !self.md_waited {
                    // 9.3.1.1: wait out MD, then S and S-bar again.
                    self.md_waited = true;
                    self.md_until = Some(self.samples(0.035 * f64::from(self.settings.far_md)));
                    self.rx.idle();
                    return;
                }
                self.say("the analogue modem's S reversal: training on its PP and TRN");
                self.rx.train(Reference::PpThenTrn, Mode::Answer, at);
                self.stage = Stage::Training;
            }
            Stage::AwaitFirstReversal => {
                if self.source.after_jd_prime == Out::Dil {
                    // The S-bar that answers J'd. The one that ends the DIL is
                    // still to come (9.3.1.6).
                    self.say("S-bar answers Jd': DIL going out");
                    self.stage = Stage::AwaitSecondReversal;
                    self.dil_asked_at = self.now;
                    self.rx.hunt();
                } else {
                    self.begin_phase4(at);
                }
            }
            Stage::AwaitSecondReversal => {
                // 9.3.1.6: "complete sending the current segment of the DIL
                // and proceed to Phase 4".
                self.say("the DIL's S reversal: phase 4");
                self.source.change(Out::Ri);
                self.begin_phase4(at);
            }
            _ => {}
        }
    }

    /// Phase 4: the analogue modem's CPt follows its S-bar straight away,
    /// and is read with the equaliser phase 3 left.
    fn begin_phase4(&mut self, s_bar: u64) {
        self.say(format!("phase 4: Ri for {RI_SYMBOLS}T, waiting for the analogue modem's CPt, taps {:.2}", self.tap_norm()));
        // 9.4.1 has B1 due 15 s plus five round trips after INFO1a, which on a
        // real line arrives with phase 4 barely inside it: the analogue modem
        // answers our Jd 4.4 s after our TRN1d begins -- measured over five
        // calls, and the same 4.4 s whatever TRN1d is given, so it is not
        // ours to shorten -- and it answers an R-bar-i in the same 4.4 s when
        // it answers at all. The deadline must therefore not fall before the
        // R-bar-i has been offered its three goes, or the retry that is there
        // for a far modem in the middle of its 4 s of SCR never gets to run.
        let floor = self.samples(PHASE4_FLOOR);
        if self.deadline.is_none_or(|(at, _)| at < floor) {
            self.deadline = Some((floor, "no B1 from the analogue modem"));
        }
        self.far_peak = 0.0;
        self.phase4_note = 0;
        self.ed_at = None;
        self.ed_tries = 0;
        self.early_ed_at = None;
        self.ed_early = false;
        self.first_cp_at = None;
        self.cpt_heard_at = None;
        self.source.hold_ed = false;
        self.e_near = 0;
        self.e_near_at = 0;
        self.e_read = 0;
        self.rbar_at = None;
        self.rbar_tries = 0;
        self.retry_at = None;
        self.stage = Stage::Phase4Cpt;
        self.acquirer = None;
        self.blind_acquisition_started = false;
        // V90_P4_AT moves where phase 4 starts reading, in half symbols: a
        // bench hook for how far the CPt's grid is from where the S-bar left
        // it, which is what the receiver has to find on a real line.
        let at = std::env::var("V90_P4_AT").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        self.rx.resume((s_bar + 2 * signals::S_BAR_SYMBOLS as u64).saturating_add_signed(at));
        if let Some(hz) = std::env::var("V90_P4_CARRIER").ok().and_then(|v| v.parse::<f64>().ok()) {
            self.rx.set_carrier_offset(hz);
        }
        if let Some(r) = std::env::var("V90_P4_RATE").ok().and_then(|v| v.parse::<f64>().ok()) {
            self.rx.set_rate_ratio(r);
        }
        self.rx.set_size(self.cp_size());
        // V90_P4_16 reads the CPt against sixteen points instead of four,
        // phase 3 untouched: the far end's own "constellations" field says
        // which it is using, and a bench needs to be able to try the other.
        if std::env::var_os("V90_P4_16").is_some() {
            self.rx.set_size(Size::Sixteen);
        }
        self.cps = CpFinder::default();
        self.ones = 0;
    }

    fn cp_size(&self) -> Size {
        if self.settings.jd.sixteen_in_training { Size::Sixteen } else { Size::Four }
    }

    /// How big the receiver's equaliser is, for the transcript: whether the
    /// loops are still where training left them.
    fn tap_norm(&self) -> f64 {
        self.rx.taps().iter().map(|w| w.norm_sqr()).sum::<f64>().sqrt()
    }

    fn symbol(&mut self, symbol: receiver::Symbol) {
        if points().is_some() {
            if let Some(mut f) = points() {
                // The stage is here because the whole point of the dump is to
                // compare one stage's points with another's: phase 3's four
                // tight clusters say what the far end's grid is, and phase 4's
                // say whether the far end is still on it.
                let _ = writeln!(
                    f,
                    "{} {:?} {:.6} {:.6} {:?}",
                    self.now,
                    self.stage,
                    symbol.point.re,
                    symbol.point.im,
                    symbol.decided
                );
            }
        }
        match self.stage {
            Stage::ReadJa => {
                if self.in_trn {
                    let before = self.reader.clone();
                    let bits = self.reader.trn(symbol.decided, Size::Four);
                    self.trn_symbols += 1;
                    // The descrambler fills on TRN's first symbols.
                    if bits.iter().all(|b| *b) || self.trn_symbols < 24 {
                        return;
                    }
                    self.reader = before;
                    self.in_trn = false;
                }
                for bit in self.reader.differential(symbol.decided, Size::Four) {
                    if let Some(descriptor) = self.ja.feed(bit) {
                        self.heard_ja(descriptor);
                        return;
                    }
                }
            }
            Stage::Phase4Cpt | Stage::Phase4Cp | Stage::Data => {
                let watching = self.stage == Stage::Data || self.renegotiating;
                if watching && !self.far_s_bar {
                    match self.s_watch.feed(symbol.point) {
                        Watched::S if self.renegotiating => self.clamp(),
                        Watched::S => self.begin_renegotiation(false),
                        Watched::SBar => self.heard_far_s_bar(),
                        // S-bar missed: CP is surely under way by now.
                        Watched::Nothing if self.s_watch.heard && self.s_watch.since > signals::S_SYMBOLS + 32 => {
                            self.heard_far_s_bar();
                        }
                        Watched::Nothing => {}
                    }
                    if self.renegotiating && !self.far_s_bar && self.decoder.is_none() {
                        return;
                    }
                }
                // V90_DATA_BIAS: move the read, one position at a time, and
                // say so. A half symbol is five samples here, so the whole
                // sweep is a handful of seconds of one call.
                let bias = data_bias();
                if !bias.is_empty() && self.stage == Stage::Data {
                    if self.bias_left == 0 {
                        if self.bias_at < bias.len() {
                            self.rx.shift_read(bias[self.bias_at]);
                            // The sample count goes in the note because the
                            // equalised points it applies to are tagged with
                            // that count and nothing else ties the two together:
                            // without it a sweep is a list of positions and a
                            // file of points, and no way to say which points
                            // came from which position.
                            self.say(format!(
                                "data mode: read position {} of {}: {:+.2} samples at {}",
                                self.bias_at + 1,
                                bias.len(),
                                bias[self.bias_at],
                                self.now
                            ));
                            self.bias_at += 1;
                            self.bias_left = data_bias_hold();
                        }
                    } else {
                        self.bias_left -= 1;
                    }
                }
                if let Some(acquirer) = self.acquirer.as_mut() {
                    match acquirer.feed(symbol.point) {
                        Acquired::Searching => {}
                        Acquired::Found(decoder) => {
                            self.say("upstream data framing acquired from the superframe pattern");
                            self.decoder = Some(*decoder);
                            self.acquirer = None;
                            self.acquisition_since = None;
                            self.data_slips = self.rx.slips();
                            self.stage = Stage::Data;
                            self.far_e = true;
                            self.ed_tries = ED_TRIES;
                            self.renegotiating = false;
                            self.s_watch = SWatch::default();
                            self.far_s_bar = false;
                            self.deadline = None;
                        }
                        Acquired::Nothing => {
                            self.acquirer = None;
                            if self.stage == Stage::Data {
                                self.start_upstream_acquisition();
                            } else {
                                self.rx.set_size(self.cp_size());
                            }
                        }
                    }
                    return;
                }
                if let Some(decoder) = self.decoder.as_mut() {
                    // V90_DATA_POINTS writes the equalised points the data-mode
                    // decoder is fed, one per line, as `now re im`, where `now`
                    // is this modem's own sample count. What the far end's
                    // signal looks like before anything decides what it meant is
                    // the one thing that says whether the receiver is locked:
                    // clusters are a constellation, a smear is not.
                    //
                    // The count is on each line so that every point can be tied
                    // to the line samples it came from, which is what makes it
                    // possible to measure the echo on the same samples the
                    // constellation statistics were taken from. `V90_DATA_ECHO`
                    // writes the line, the transmit reference, the filter's
                    // prediction and the residual on that same clock.
                    if let Some(mut f) = data_points() {
                        if self.points_written < 8192 {
                            let p = symbol.point;
                            let _ = writeln!(f, "{} {:.6} {:.6}", self.now, p.re, p.im);
                            self.points_written += 1;
                        }
                    }
                    // The two replay cases, from the same receiver state on the
                    // same samples, so three E[z^8] figures describe one window
                    // and differ only in the echo.
                    if self.abc.is_some() {
                        let mut syms = Vec::new();
                        if let Some(abc) = self.abc.as_mut() {
                            while let Some(h) = abc.a.heard() {
                                if let Heard::Symbol(s) = h {
                                    syms.push(("A", s));
                                }
                            }
                            while let Some(h) = abc.c.heard() {
                                if let Heard::Symbol(s) = h {
                                    syms.push(("C", s));
                                }
                            }
                        }
                        if let Some(mut f) = abc_points() {
                            for (case, s) in syms {
                                let _ = writeln!(
                                    f,
                                    "{case} {} {:.6} {:.6}",
                                    self.now, s.point.re, s.point.im
                                );
                            }
                        }
                    }
                    decoder.feed(symbol.point);
                    for bit in decoder.take_bits() {
                        if self.b1_left > 0 {
                            self.b1_left -= 1;
                        } else {
                            self.received.push(bit);
                        }
                    }
                    return;
                }
                let size = if self.renegotiating { self.renegotiation_size() } else { self.cp_size() };
                for bit in self.reader.differential(symbol.decided, size) {
                    self.ones = if bit { self.ones + 1 } else { 0 };
                    // "20-bit E": twenty ones, which nothing in CP runs to.
                    // Runs that stop a few short are counted too, and the
                    // count is in the transcript, because the E is twenty
                    // unbroken descrambled ones and one wrong bit loses all
                    // of them: whether the far modem's E arrives and this end
                    // cannot read it, or never arrives, is the whole of what
                    // is left to get right, and only the count tells them
                    // apart.
                    if self.stage == Stage::Phase4Cp && self.ones >= signals::E_BITS - 2 {
                        self.e_near = self.e_near.max(self.ones);
                        self.e_near_at = self.now;
                    }
                    if self.stage == Stage::Phase4Cp && self.ones >= signals::E_BITS && self.cp.is_some() {
                        self.e_read += 1;
                        self.heard_e();
                        return;
                    }
                    if let Some(cp) = self.cps.feed(bit) {
                        // Every sequence that parses is said out loud, not
                        // only the ones acted on: on a live call, whether a
                        // far end's CP is read as CPt or CP, and what it asks
                        // for, is the difference between a phase 4 that goes
                        // on and one that does not.
                        self.say(format!("CP sequence parsed: {}", cp.describe()));
                        self.heard_cp(cp);
                    }
                }
            }
            _ => {}
        }
    }

    fn heard_ja(&mut self, descriptor: Descriptor) {
        // 9.3.1.3: "may wait for up to 500 ms and shall then transmit signal
        // Sd". Not waiting.
        self.say(format!(
            "Ja heard: {} segments of DIL {}",
            descriptor.ucodes.len(),
            if descriptor.is_empty() { "asked for none" } else { "asked for" }
        ));
        self.source.dil = descriptor.symbols().collect();
        let mut end = 0;
        self.source.dil_ends = descriptor
            .ucodes
            .iter()
            .map(|&u| {
                end += descriptor.segment_length(u);
                end
            })
            .collect();
        self.descriptor = Some(descriptor);
        self.source.change(Out::Sd);
        self.stage = Stage::SendJd;
        // The analogue modem goes quiet after S-bar-d. Listen for its new S
        // only when Jd starts, as 9.3.1.4 specifies.
        self.s_heard = false;
        self.jd_listening = false;
        self.rx.idle();
    }

    /// On a long round trip, MP' from the start; on a very long one, an Ed
    /// ahead of the CP as well, `after` seconds from now.
    fn arm_long_trip(&mut self, after: f64) {
        let trip = self.long_trip();
        if trip >= EARLY_MP_ACK_TRIP && std::env::var("V90_EARLY_MP_ACK").as_deref() != Ok("0") {
            self.source.mp_ack = true;
            self.say(format!("round trip {:.2} s: MP' from the start", trip));
        }
        let least = if self.start_failed && self.cpt_to_cp.is_some() && !self.renegotiating { EARLY_ED_AGAIN_TRIP } else { EARLY_ED_TRIP };
        if trip >= least && std::env::var("V90_EARLY_ED").as_deref() != Ok("0") {
            self.early_ed_at = Some(self.samples(after));
        }
    }

    /// The line there and back: what the echo canceller measured, or on a
    /// line that sends nothing back, phase 2's figure once a start-up has
    /// failed. Not before: MP' ahead of the CP is not 9.4.1.3's order, and a
    /// Courier over 0.5 s and this engine's own client over 1.2 s, which wait
    /// for the ordinary one, were the worse for it (2026-12-24).
    fn long_trip(&self) -> f64 {
        self.line_round_trip.unwrap_or(if self.start_failed { self.settings.round_trip } else { 0.0 })
    }

    /// A start-up of this call has come to nothing before data mode.
    pub fn set_start_failed(&mut self) {
        self.start_failed = true;
    }

    /// Ed ahead of the CP on a very long round trip (see
    /// [`EARLY_ED_TRIP`]): held, zeros, until the CP comes.
    fn early_ed_due(&mut self) {
        let Some(at) = self.early_ed_at else { return };
        if self.now < at
            || self.source.out != Out::Mp || self.source.acknowledged < 1 || self.source.pending.is_some()
        {
            return;
        }
        self.early_ed_at = None;
        self.ed_early = true;
        // Held only while the CP that gives B1d its mapping is still to come.
        self.source.hold_ed = self.first_cp_at.is_none();
        self.ed_at = Some(self.now);
        self.ed_tries = 1;
        self.source.change(Out::Ed);
        self.say(format!("round trip {:.2} s: Ed ahead of the CP{}", self.long_trip(),
            if self.source.hold_ed { ", held until it comes" } else { ", B1d straight after" }));
    }

    fn heard_cp(&mut self, cp: Cp) {
        if !cp.data_mode {
            if self.stage == Stage::Phase4Cpt {
                // 9.4.1.2: "send signal R-bar-i for 24T followed by TRN2d".
                let Some(training) = Mapping::from_cp(&cp) else {
                    self.fail("the analogue modem's CPt is not one this end can send");
                    return;
                };
                self.say(format!("CPt heard: {}: R-bar-i then TRN2d going out", cp.describe()));
                self.source.training = Some(training);
                self.source.mp = Some(self.make_mp());
                // 9.4.1.3 has MP' wait for the analogue modem's CP. That CP
                // comes about 3 s after CPt, and on a long round trip the MP'
                // then reaches the modem half a trip later still -- past the
                // point where a CX93001 gives up and sends tone A (calls of
                // 2026-11-15 over SignalWire, 1.0 s round trip). MP' from the
                // start costs nothing: the modem only learns sooner that this
                // end has what it needs, and data mode still waits for CP'.
                let trip = self.long_trip();
                self.cpt_heard_at = Some(self.now);
                self.arm_long_trip(early_ed_after_cpt(trip, self.cpt_to_cp));
                self.source.change(Out::RiBar);
                self.rbar_at = Some(self.now);
                self.rbar_tries += 1;
                self.retry_at = None;
                self.cp_kept = Some(cp.clone());
                self.cpt = Some(cp);
                self.stage = Stage::Phase4Cp;
            }
            return;
        }
        if cp.drn == 0 {
            self.cleared_down();
            return;
        }
        // A renegotiation's CP may ask for another rate, and B1d goes out at
        // whatever the last one asked for.
        let Some(data_mode) = Mapping::from_cp(&cp) else {
            self.fail("the analogue modem's CP is not one this end can send");
            return;
        };
        self.say(format!(
            "CP heard (acknowledge {}): {}: MP' after this MP",
            cp.acknowledge,
            cp.describe()
        ));
        self.source.data_mode = Some(data_mode);
        if self.first_cp_at.is_none() {
            // This phase 4's first CP: an Ed still waiting to go early is
            // the ordinary one now.
            self.first_cp_at = Some(self.now);
            self.early_ed_at = None;
            if let Some(at) = self.cpt_heard_at.take() {
                let gap = (self.now - at) as f64 / FS;
                self.set_cpt_to_cp(gap);
                self.say(format!("the modem's CP came {gap:.3} s after its CPt"));
            }
        }
        let patience_over = self.first_cp_at
            .is_some_and(|at| self.now > at + (EARLY_ED_PATIENCE * FS) as u64);
        if self.source.hold_ed {
            self.source.hold_ed = false;
            self.say("CP heard under the early Ed: B1d going out at its rate");
        }
        // CP without its acknowledge after our Ed: the analogue modem no
        // longer has our MP and is asking for it again (9.4.2.3), and Ed and
        // data say nothing to it. Seen on a renegotiation whose Ed went
        // unread twice; the caller sent tone A two seconds later.
        if !cp.acknowledge
            && self.stage == Stage::Phase4Cp
            && self.ed_tries > 0
            && !self.far_e
            && (!self.ed_early || patience_over)
            && matches!(self.source.out, Out::Ed | Out::B1d | Out::Data)
            && self.source.pending.is_none()
        {
            self.say("CP without acknowledge after Ed: the analogue modem has lost our MP: MP' again");
            self.ed_early = false;
            // On a very long trip the Ed after this MP' goes early too, and
            // the CPs already on their way are given the trip to stop.
            let trip = self.long_trip();
            if trip >= EARLY_ED_TRIP && std::env::var("V90_EARLY_ED").as_deref() != Ok("0") {
                self.early_ed_at = Some(self.samples(ED_AFTER_MP_AGAIN));
                self.first_cp_at = Some(self.samples(trip));
            }
            self.ed_tries = 0;
            self.ed_at = None;
            self.acquirer = None;
            self.blind_acquisition_started = false;
            self.source.sending_acknowledged = false;
            self.source.acknowledged = 0;
            self.source.change(Out::Mp);
            if self.renegotiating {
                self.deadline = Some((self.samples(RENEGOTIATION_E + 2.0 * self.settings.round_trip),
                    "no E in the rate renegotiation"));
            }
        }
        // 9.4.1.3: "After receiving the analogue modem's CP sequence, the
        // digital modem shall complete sending the current MP sequence, and
        // then send MP' sequences."
        self.source.mp_ack = true;
        // The transition was answered, so there is nothing left to offer.
        self.rbar_at = None;
        self.retry_at = None;
        self.cp_kept = Some(cp.clone());
        self.cp = Some(cp);
    }

    fn upstream_params(&mut self) -> Option<Params> {
        let (Some(ours), Some(cp)) = (self.source.mp, self.cp.as_ref()) else { return None };
        let rate = upstream_rate(cp, &ours);
        self.upstream_rate = u32::from(rate) * 2400;
        // V90_UP_RATE, in bit/s, takes the upstream rate the masks give: the
        // rate is the one thing in the CP that both ends work out for
        // themselves rather than being told, so it is where a real modem and
        // this one can differ by a step and hand the receiver noise.
        if let Some(bps) = std::env::var("V90_UP_RATE").ok().and_then(|v| v.parse::<u32>().ok()) {
            self.upstream_rate = self.upstream_rate.min((bps / 2400).clamp(2, 14) * 2400);
        }
        // V90_UP_EXPANDED, like the two below, takes the shaping the MP asks
        // the far end's transmitter to use.
        let expanded = match std::env::var("V90_UP_EXPANDED").ok().as_deref() {
            Some("1") => true,
            _ => ours.expanded_shaping,
        };
        let Some(framing) = Framing::new(self.settings.upstream.rate, self.upstream_rate, false, expanded) else {
            self.fail("no upstream rate both ends allow");
            return None;
        };
        // Decode the same trellis advertised to the caller in our MP.
        let code = upstream_code(ours.trellis);
        let nonlinear = match std::env::var("V90_UP_NONLINEAR").ok().as_deref() {
            Some("1") => true,
            _ => ours.non_linear,
        };
        // V90_UP_SCRAMBLER takes the polynomial the far modem's data is
        // descrambled with. 6.5 names GPA, and `answer` is that; V.34's rule
        // for the same physical direction -- the modem that placed the call --
        // is GPC, and `call` is that. A self-synchronising descrambler with the
        // wrong polynomial never locks, so the two are worth telling apart on a
        // line rather than on the argument.
        let mode = match std::env::var("V90_UP_SCRAMBLER").ok().as_deref() {
            Some("call") => Mode::Call,
            _ => Mode::Answer,
        };
        Some(Params { framing, code, nonlinear, precoding: [(0, 0); 3], mode })
    }

    /// Recover the receive frame clock without resetting LAPM or the far end.
    /// A valid carrier can survive a whole-symbol jump with invalid framing.
    pub fn recover_upstream_framing(&mut self) -> bool {
        if self.pcm.is_some() { return false; }
        if self.in_data_mode() && self.b1_left == 0 && self.decoder.is_some() {
            self.say("receive resynchronization: sustained invalid LAPM framing");
            self.start_upstream_acquisition();
            true
        } else {
            false
        }
    }

    fn start_upstream_acquisition(&mut self) {
        let Some(params) = self.upstream_params() else { return };
        // Recovering only the receive frame clock does not change the far
        // end's downstream decoder. Keep supplying its LAPM stream while
        // upstream symbols are withheld until their framing is validated.
        // Initial acquisition and actual renegotiations still report Running.
        let receive_only = self.stage == Stage::Data
            && self.source.out == Out::Data
            && self.in_data_mode();
        if receive_only {
            self.acquisition_since.get_or_insert(self.now);
        } else {
            self.acquisition_since = None;
        }
        let acquirer = UpstreamAcquirer::new(params);
        self.rx.set_grid(acquirer.grid_scale(), acquirer.extent());
        self.decoder = None;
        self.acquirer = Some(acquirer);
        self.b1_left = 0;
        if !receive_only {
            self.status = Status::Running;
        }
    }

    fn check_acquisition_deadline(&mut self) {
        if self.stage == Stage::Data && self.in_data_mode()
            && self.acquisition_since.is_some_and(|at| self.now.saturating_sub(at) >= 8 * FS as u64)
            && !self.wants_retrain
        {
            // One shorter framing handshake per trained physical path.
            // Renegotiation already has its own E deadline, so an unwilling
            // or undecodable peer still falls back to full retraining.
            if !self.acquisition_rate_recovery {
                self.acquisition_rate_recovery = true;
                let rate = (self.upstream_rate / 2400).clamp(2, 14) as u8;
                if self.recover_upstream_rate(rate) {
                    self.say("upstream frame acquisition timed out: quality-based rate renegotiation, retaining LAPM above");
                    return;
                }
            }
            self.retrain_why = Some("upstream frame acquisition did not recover within eight seconds");
            self.say("upstream frame acquisition timed out: full retrain, retaining LAPM above");
            self.wants_retrain = true;
        }
    }

    fn heard_e(&mut self) {
        self.far_e = true;
        let Some(params) = self.upstream_params() else { return };
        let framing = params.framing;
        let code = params.code;
        let nonlinear = params.nonlinear;
        self.say(format!("E heard: B1d going out at {} bit/s, waiting for B1", self.upstream_rate));
        self.ed_tries = ED_TRIES;
        self.acquirer = None;
        self.acquisition_since = None;
        let decoder = UpstreamDecoder::new(params);
        // What the slicer's grid is, in the numbers that decide it. Every
        // measurement so far has said the receiver is decoding noise, and a
        // grid of the wrong size produces exactly that while reporting itself
        // locked: the phase-4 note reads "receiver at 3200 bit/s" and 3200 is
        // this modem's symbol rate, so a grid built for one bit per symbol
        // would slice a 1280-point constellation into nothing and score well
        // against it, because any point is near *some* point of a small grid.
        self.say(format!(
            "data mode: upstream {} bit/s, framing b={} n={} p={} j={} expanded={}, trellis {code:?}, \
             nonlinear {nonlinear}, grid scale {:.5} over extent {}",
            self.upstream_rate,
            framing.b,
            framing.n,
            framing.p,
            framing.j,
            framing.expanded,
            decoder.grid_scale(),
            decoder.extent()
        ));
        self.rx.set_grid(decoder.grid_scale(), decoder.extent());
        self.b1_left = framing.n;
        self.data_slips = self.rx.slips();
        self.decoder = Some(decoder);
        self.stage = Stage::Data;
        // Listening for the next renegotiation's S.
        self.renegotiating = false;
        self.s_watch = SWatch::default();
        self.far_s_bar = false;
        self.deadline = None;
    }

    /// This end's MP: what the analogue modem's transmitter is to do.
    fn make_mp(&self) -> Mp {
        let rate = self.settings.upstream.rate;

        let most = crate::v34::probe::ceiling(rate);
        let most = if self.settings.wide { most } else { most.min(12) };
        let margin = std::env::var("V90_UP_MARGIN_DB").ok()
            .and_then(|s| s.parse::<f64>().ok()).filter(|v| v.is_finite())
            .unwrap_or(0.0).clamp(0.0, 12.0);
        let upstream = upstream_with_headroom(self.phase3_snr.unwrap_or(20.0), self.settings.upstream.baud(), most, margin);
        let mut upstream = self.upstream_cap.map_or(upstream, |cap| upstream.min(cap.max(2)));
        // V90_UP_RATE, in bit/s, takes the maximum analogue-to-digital rate
        // this end asks for, and with it the rate the receiver takes: the two
        // have to agree, since the far modem picks its transmit rate from this
        // MP and this end then has to read what the MP asked for. A bench hook
        // for the case where the far modem does not follow the MP.
        if let Some(bps) = std::env::var("V90_UP_RATE").ok().and_then(|v| v.parse::<u32>().ok()) {
            upstream = upstream.min((bps / 2400).clamp(2, 14) as u8);
        }
        Mp {
            call_to_answer: 0,
            // 9.7: "drn = 0 indicates cleardown".
            answer_to_call: if self.clearing { 0 } else { upstream },
            auxiliary: false,
            trellis: requested_upstream_trellis(std::env::var("V90_UP_TRELLIS").ok().as_deref()),
            non_linear: false,
            expanded_shaping: false,
            acknowledge: false,
            rates: Mp::rates_up_to(14) & !1,
            asymmetric: false,
            precoding: None,
        }
    }
}

/// Select the transmitter coding before MP negotiation, not only in the decoder.
fn requested_upstream_trellis(setting: Option<&str>) -> Trellis {
    match setting {
        Some("32") => Trellis::States32,
        Some("64") => Trellis::States64,
        _ => Trellis::States16,
    }
}

fn upstream_code(trellis: Trellis) -> Code {
    match trellis {
        Trellis::States16 => Code::States16,
        Trellis::States32 => Code::States32,
        Trellis::States64 => Code::States64,
    }
}

/// The upstream rate, as a multiple of 2400: "the maximum rate enabled in
/// both modems that is less than or equal to the maximum analogue to digital
/// modem data signalling rate specified in the MP sequence" (9.4.2.4).
///
/// CP's mask has 4800 in its bit 0; MP's, read as V.34 reads it, has 2400
/// there and 4800 in bit 1.
pub fn upstream_rate(cp: &Cp, mp: &Mp) -> u8 {
    let enabled = (u32::from(cp.upstream_rates) << 1) & u32::from(mp.rates);
    (2..=mp.answer_to_call.min(14)).rev().find(|r| enabled >> (r - 1) & 1 == 1).unwrap_or(0)
}

// Phase-3 training on the live ATA measured about 35–36 dB while data mode
// settled near 30 dB. Reserve six dB for that difference when offering an
// upstream rate; do not treat the training peak as sustainable data SNR.
// This is a local margin policy, not a protocol-mandated rate limit.
fn upstream_with_headroom(training_snr_db: f64, baud: f64, most: u8, margin_db: f64) -> u8 {
    let data_snr = 10f64.powf((training_snr_db.min(60.0) - margin_db) / 10.0);
    let bits = (1.0 + data_snr / 10f64.powf(0.6)).log2();
    ((bits * baud / 2400.0).floor() as u8).clamp(2, most)
}
fn recovery_upstream_limit(snr_db: f64, baud: f64, current: u8) -> u8 {
    let current = current.clamp(2,14);
    if !snr_db.is_finite() { return current.saturating_sub(1).max(2); }
    upstream_with_headroom(snr_db, baud, current, 1.0)
}
/// Local recovery policy, measured in line samples, not wall-clock time.
fn held_loss(since: &mut Option<u64>, now: u64, lost: bool) -> bool {
    if !lost {
        *since = None;
        return false;
    }
    let start = *since.get_or_insert(now);
    now.saturating_sub(start) >= (5.0 * FS) as u64
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downstream_ceiling_is_negotiated_in_jd_without_disabling_v90() {
        let jd = Jd { rates: downstream_rates(Some(40_000)), ..Jd::default() };
        for drn in 1..=22 {
            assert_eq!(jd.enables(drn), super::super::sequences::data_rate(drn).unwrap() <= 40_000);
        }
        assert_eq!(Jd::from_bits(&jd.to_bits()), Some(jd));
        assert_eq!(downstream_rates(None), Jd::ALL_RATES);
        assert_eq!(downstream_rates(Some(56_000)), Jd::ALL_RATES);
        assert_eq!(downstream_rates(Some(0)), Jd::ALL_RATES);
        assert_eq!(downstream_rates(Some(28_000)), 1);
        assert_eq!(downstream_rates(Some(39_999)), downstream_rates(Some(38_666)));
    }
    #[test]
    fn echo_collection_covers_dil_before_a_delayed_first_reversal() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked = Info1aPcm { md_length:0, uinfo:79, upstream:SymbolRate::S3200, frequency_offset:None };
        let mut m = Modem::new(Settings::new(Law::Mu, &Info1c::default(), &asked, 0.56, true));
        m.stage = Stage::AwaitFirstReversal;
        m.source.start(Out::JdPrime);
        assert!(!m.echo_training_window());
        m.source.start(Out::Dil);
        assert!(m.echo_training_window(), "late reversal must not discard transmitted DIL history");
        assert!(!m.far_end_silent(), "collection is not a claim of immediate peer silence");
        m.stage = Stage::AwaitSecondReversal;
        assert!(m.echo_training_window());
        m.stage = Stage::Phase4Cpt;
        assert!(!m.echo_training_window(), "CP samples must not enter the DIL fit");
    }

    #[test]
    fn quick_connect_without_dil_measures_echo_only_after_peer_silence() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm {md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.300,true));
        m.stage=Stage::SendJd; m.descriptor=Some(Descriptor::none());
        m.source.start(Out::Trn1d); m.source.count=3000;
        assert!(!m.quick_echo_training_window(),"peer Ja may still be returning");
        m.source.count=3041;
        assert!(m.quick_echo_training_window());
        m.source.start(Out::Jd);
        assert!(!m.quick_echo_training_window(),"peer S may answer Jd");
        m.source.start(Out::Trn1d); m.source.count=4000;
        m.descriptor.as_mut().unwrap().ucodes.push(79);
        assert!(!m.quick_echo_training_window(),"ordinary DIL calls retain their existing fit");
    }
    #[test]
    fn long_profile_starts_jd_inside_4000ms() {
        let mut source=Source::new(Law::Mu,79,Jd::default(),Habits::LIVE_SERVER.trn1d);
        source.start(Out::Trn1d);
        let mut samples=0;
        while source.out!=Out::Jd && samples<=4*FS as usize {source.next();samples+=1;}
        assert_eq!(source.out,Out::Jd);
        assert!(samples<=4*FS as usize,"Jd started after the mandatory deadline");
        assert!(Habits::LIVE_SERVER.s_wait_counts_round_trip);
    }

    /// A live call (2026-11-03 13:34, round trip 0.9 s) took a reversal 7 ms
    /// after J'd went out for the S-bar that answers it, and another 20 ms
    /// later for the one that ends the DIL: 26 ms of a 119-segment DIL, then
    /// Ri, and the analogue modem asked for a retrain, twice. The first S-bar
    /// cannot come back sooner than J'd can reach the analogue modem, and the
    /// second not sooner than the S before it.
    #[test]
    fn dil_reversals_sooner_than_a_round_trip_are_not_the_answer() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.9,true));
        m.stage=Stage::SendJd;m.source.start(Out::Jd);m.stage_step();
        m.now+=(m.settings.round_trip*FS) as u64;
        m.heard(Heard::S);m.stage_step();
        assert_eq!(m.stage,Stage::AwaitFirstReversal);
        m.source.after_jd_prime=Out::Dil;
        let jd_prime=m.now;
        m.now=jd_prime+56;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitFirstReversal,"a reversal 7 ms after J'd answered it");
        m.now=jd_prime+(0.88*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitSecondReversal);
        let first=m.now;
        m.now=first+160;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitSecondReversal,"a reversal 20 ms on ended the DIL");
        m.now=first+(1.0*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::Phase4Cpt);
    }

    /// A PCTel sends S-bar without waiting for J'd; the S that goes on says
    /// a reversal was not one.
    #[test]
    fn an_early_s_bar_counts_once_the_s_has_stopped() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        for s_goes_on in [false,true] {
            let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.522,true));
            m.stage=Stage::SendJd;m.source.start(Out::Jd);m.stage_step();
            m.now+=(m.settings.round_trip*FS) as u64;
            m.heard(Heard::S);m.stage_step();
            m.source.after_jd_prime=Out::Dil;
            let jd_prime=m.now;
            m.now=jd_prime+(0.053*FS) as u64;
            m.reversal(m.now);
            if s_goes_on {m.heard(Heard::S);}
            m.now=jd_prime+(0.6*FS) as u64;m.stage_step();
            assert_eq!(m.stage,Stage::AwaitFirstReversal,"before a modem that waits for J'd can have answered");
            m.now=jd_prime+(0.83*FS) as u64;m.stage_step();
            assert_eq!(m.stage,if s_goes_on {Stage::AwaitFirstReversal} else {Stage::AwaitSecondReversal});
        }
    }

    /// The DIL goes out straight after J'd, so the S-bar that ends it answers
    /// nothing that crossed the line since the first: the analogue modem only
    /// has to read the DIL and send S for 128T (9.3.2.8). Over a 1.2 s round
    /// trip the simulated analogue modem ends a short DIL 0.49 s on.
    #[test]
    fn the_s_bar_that_ends_the_dil_needs_only_s_after_the_first() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,1.21,true));
        m.stage=Stage::SendJd;m.source.start(Out::Jd);m.stage_step();
        m.now+=(m.settings.round_trip*FS) as u64;
        m.heard(Heard::S);m.stage_step();
        m.source.after_jd_prime=Out::Dil;
        let jd_prime=m.now;
        m.now=jd_prime+(1.25*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitSecondReversal);
        let first=m.now;
        m.now=first+(0.030*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitSecondReversal,"sooner than 128T of S");
        m.now=first+(0.49*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::Phase4Cpt,"a DIL ended after S, sooner than a round trip");
    }

    /// A retrain's phase 2 over 0.6 s each way measured 0.79 s, and the
    /// analogue modem's S-bar for J'd came back 0.587 s after J'd: past J'd's
    /// one-way trip, short of the measured round trip.
    #[test]
    fn the_first_s_bar_needs_only_j_d_to_have_arrived() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.79,true));
        m.stage=Stage::SendJd;m.source.start(Out::Jd);m.stage_step();
        m.now+=(m.settings.round_trip*FS) as u64;
        m.heard(Heard::S);m.stage_step();
        m.source.after_jd_prime=Out::Dil;
        let jd_prime=m.now;
        m.now=jd_prime+(0.587*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitSecondReversal);
    }

    /// QC call 3 of 2026-11-09 14:46: the line's echo said 0.82 s round
    /// trip and a reversal 377 ms after J'd was taken as its answer; the real
    /// S-bar came 831 ms after J'd and was taken for the DIL's end.
    #[test]
    fn a_far_line_s_bar_waits_for_the_echo_round_trip() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.9,true));
        m.set_line_round_trip(0.82);
        m.stage=Stage::SendJd;m.source.start(Out::Jd);m.stage_step();
        m.now+=(m.settings.round_trip*FS) as u64;
        m.heard(Heard::S);m.stage_step();
        m.source.after_jd_prime=Out::Dil;
        let jd_prime=m.now;
        m.now=jd_prime+(0.377*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitFirstReversal,"377 ms is sooner than the line's round trip");
        m.now=jd_prime+(0.831*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitSecondReversal);
    }

    /// An echo lock on something other than the line cannot stretch the wait
    /// past 0.9 of the round trip phase 2 measured.
    #[test]
    fn an_echo_longer_than_phase_two_does_not_stretch_the_wait() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.79,true));
        m.set_line_round_trip(2.0);
        m.stage=Stage::SendJd;m.source.start(Out::Jd);m.stage_step();
        m.now+=(m.settings.round_trip*FS) as u64;
        m.heard(Heard::S);m.stage_step();
        m.source.after_jd_prime=Out::Dil;
        m.now+=(0.72*FS) as u64;
        m.reversal(m.now);
        assert_eq!(m.stage,Stage::AwaitSecondReversal);
    }

    /// Live calls 13 and 15 of 2026-11-15 (a Conexant CX93001 over a 0.87 s
    /// round trip): the S hunt, started again with Jd, took the echo of
    /// TRN1d for S 34 ms on. One Jd went out, then J'd and the DIL, and the
    /// analogue modem, which never sent S, asked for a retrain 5.6 s later.
    /// An S that answers Jd cannot come back sooner than Jd can reach the
    /// analogue modem; the real one on call 14 came 3 s into Jd.
    #[test]
    fn an_s_sooner_than_a_round_trip_after_jd_is_not_the_answer() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.87,true));
        m.set_line_round_trip(0.874);
        m.stage=Stage::SendJd;m.source.start(Out::Jd);m.stage_step();
        let jd=m.now;
        m.now=jd+(0.034*FS) as u64;
        m.heard(Heard::S);m.stage_step();
        assert_eq!(m.stage,Stage::SendJd,"an S 34 ms into Jd answered it");
        assert_eq!(m.source.pending,None);
        m.now=jd+(3.0*FS) as u64;
        m.heard(Heard::S);m.stage_step();
        assert_eq!(m.source.pending,Some(Out::JdPrime));
        assert_eq!(m.stage,Stage::AwaitFirstReversal);
    }

    /// From TRN1d to phase 4 the line holds this end's own TRN1d, Jd, J'd
    /// and DIL coming back, with nothing from the analogue modem but S and
    /// its reversals: the stretch where a filter left over from phase 2 is
    /// judged against the line (call 24 of 2026-11-15, a 1.12 s SignalWire
    /// line: three reversals inside a round trip of J'd ended a 1.1 s DIL).
    #[test]
    fn the_echo_is_judged_from_trn1d_to_phase_four() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.87,true));
        m.stage=Stage::ReadJa;m.source.start(Out::Silence);
        assert!(!m.echo_judged());
        m.stage=Stage::SendJd;m.source.start(Out::Trn1d);
        assert!(m.echo_judged());
        m.stage=Stage::AwaitFirstReversal;m.source.start(Out::Dil);
        assert!(m.echo_judged());
        m.stage=Stage::AwaitSecondReversal;
        assert!(m.echo_judged());
        m.stage=Stage::Phase4Cpt;m.source.start(Out::Ri);
        assert!(!m.echo_judged(),"phase 4: the far end can be far louder than the echo");
    }

    /// From S-bar-d to the S that answers Jd the analogue modem is silent
    /// (9.3.2.4, 9.3.2.7): what arrives is this end's TRN1d and Jd coming
    /// back, and nothing else.
    #[test]
    fn the_far_end_is_silent_from_trn1d_until_its_s() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.87,true));
        m.stage=Stage::ReadJa;m.source.start(Out::Silence);
        assert!(!m.awaiting_s());
        m.stage=Stage::SendJd;m.source.start(Out::Trn1d);
        assert!(m.awaiting_s());
        m.source.start(Out::Jd);m.stage_step();
        assert!(m.awaiting_s());
        m.now+=(1.0*FS) as u64;
        m.heard(Heard::S);
        assert!(!m.awaiting_s(),"the analogue modem's S is on the line");
    }

    #[test]
    fn phase_three_ignores_s_until_jd_starts() {
        use crate::v34::info::{Info1aPcm,Info1c,SymbolRate};
        let asked=Info1aPcm{md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None};
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.020,true));
        m.stage=Stage::SendJd;m.source.start(Out::Trn1d);
        m.heard(Heard::S);
        assert!(!m.s_heard,"TRN1d indication must not answer a Jd that was not sent");
        m.stage_step();assert!(!m.jd_listening);
        m.source.start(Out::Jd);m.stage_step();assert!(m.jd_listening);
        m.now+=(m.settings.round_trip*FS) as u64;
        m.heard(Heard::S);m.stage_step();
        assert_eq!(m.source.pending,Some(Out::JdPrime));
        assert_eq!(m.stage,Stage::AwaitFirstReversal);
    }

    #[test]
    fn caller_rate_change_waits_for_s_reversal_before_rd() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked=Info1aPcm { md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None };
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.020,true));
        let mask=(1u128<<88)-1;
        let cpt=Cp {drn:1,constellations:vec![mask],..Cp::default()};
        let cp=Cp {data_mode:true,drn:1,constellations:vec![mask],..cpt.clone()};
        m.cpt=Some(cpt);
        m.source.data_mode=Mapping::from_cp(&cp);
        m.cp=Some(cp);
        m.source.start(Out::Data);
        m.stage=Stage::Data;
        m.begin_renegotiation(false);
        assert!(m.source.pending.is_none(),"responding Rd must wait for caller S-to-S-bar transition");
        for _ in 0..64 {m.source.next();}
        assert_eq!(m.source.out,Out::Data);
        m.heard_far_s_bar();
        assert_eq!(m.source.pending,Some(Out::Rd));
    }

    /// Live 2026-11-15, pcmup48, 1.07 s round trip: data mode came up, the
    /// CX93001 asked for a lower rate, and in that renegotiation sent tone A
    /// 0.33 s after its CP' -- MP' and Ed were still waiting on its CP. A
    /// renegotiation on a very long round trip does both early too, timed from
    /// its Rd.
    #[test]
    fn a_very_long_round_trip_renegotiates_with_early_mp_prime_and_ed() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked=Info1aPcm { md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None };
        let mask=(1u128<<88)-1;
        for (trip, early) in [(1.07, true), (0.3, false)] {
            let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,trip,true));
            m.set_line_round_trip(trip);
            let cpt=Cp {drn:9,constellations:vec![mask],..Cp::default()};
            let cp=Cp {data_mode:true,drn:16,acknowledge:true,constellations:vec![mask],..cpt.clone()};
            m.cpt=Some(cpt);
            m.source.data_mode=Mapping::from_cp(&cp);
            m.cp=Some(cp.clone());
            // The first phase 4's early Ed is long over.
            m.ed_early = true;
            m.source.start(Out::Data);
            m.stage=Stage::Data;
            m.begin_renegotiation(false);
            assert!(!m.ed_early, "the first phase 4's early Ed carried into the renegotiation");
            m.heard_far_s_bar();
            assert_eq!(m.source.mp_ack, early, "round trip {trip}: MP' from the start");
            m.source.start(Out::Mp);
            m.source.pending = None;
            m.source.acknowledged = 1;
            m.now += (ED_AFTER_RD * FS) as u64 + 1;
            m.early_ed_due();
            if !early {
                assert_eq!(m.source.pending, None);
                continue;
            }
            assert_eq!(m.source.pending, Some(Out::Ed));
            m.source.start(Out::Ed);
            m.source.pending = None;
            m.heard_cp(Cp { drn:15, acknowledge:false, ..cp.clone() });
            assert!(!m.source.hold_ed);
            assert_ne!(m.source.pending, Some(Out::Mp), "CP before the modem's CP' read as a lost MP");
            // pcmup50 with the Ed landing at 0.27 s: the renegotiation's CPs
            // never took the acknowledge -- the modem had not read our MP --
            // and nothing offered it again. Past the patience, MP' again.
            m.now += (0.2 * FS) as u64;
            m.heard_cp(Cp { drn:15, acknowledge:false, ..cp.clone() });
            assert_ne!(m.source.pending, Some(Out::Mp), "MP' again too soon");
            m.now += (0.3 * FS) as u64;
            m.heard_cp(Cp { drn:15, acknowledge:false, ..cp.clone() });
            assert_eq!(m.source.pending, Some(Out::Mp), "the modem never acknowledged: MP' again");
            // pcmup53 13:15:50: after that MP' the Ed answered the CP', a
            // round trip late, and the modem sent tone A. The Ed goes early
            // again -- with B1d straight after it, the CP being known -- and
            // the CPs already on their way do not ask for MP' a third time.
            m.source.start(Out::Mp);
            m.source.pending = None;
            m.source.acknowledged = 1;
            m.now += (0.31 * FS) as u64;
            m.early_ed_due();
            assert_eq!(m.source.pending, Some(Out::Ed), "no early Ed after MP' again");
            assert!(!m.source.hold_ed, "the CP is known: nothing to hold for");
            m.source.start(Out::Ed);
            m.source.pending = None;
            m.now += (0.5 * FS) as u64;
            m.heard_cp(Cp { drn:15, acknowledge:false, ..cp.clone() });
            assert_ne!(m.source.pending, Some(Out::Mp), "CPs in flight read as a lost MP");
        }
    }

    #[test]
    fn upstream_coding_matches_the_advertised_trellis() {
        for (setting, expected) in [(None, Code::States16), (Some("16"), Code::States16),
            (Some("32"), Code::States32), (Some("64"), Code::States64),
            (Some("invalid"), Code::States16)] {
            assert_eq!(upstream_code(requested_upstream_trellis(setting)), expected);
        }
    }

    /// Live 2026-11-15, CX93001 over SignalWire, about 1.0 s round trip:
    /// its CP reached us 3.0 s after its CPt, so an MP' sent only on
    /// hearing it reached the modem at +3.5 s, and the modem sent tone A at
    /// +3.3 to +3.6 s (calls 3 and 4 after pcmup46). On a long round trip
    /// the MP that follows TRN2d is MP' from the start. With no echo on the
    /// line to measure it by, phase 2's round trip says as much, but only once
    /// the ordinary exchange has failed: an Agere over 0.9 s reached no data
    /// mode by that one, and others need it (2026-12-24).
    #[test]
    fn a_long_round_trip_sends_mp_prime_from_the_start() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked = Info1aPcm { md_length:0, uinfo:79, upstream:SymbolRate::S3200, frequency_offset:None };
        let mask=(1u128<<88)-1;
        let cpt = Cp { data_mode:false, drn:9, upstream_rates:0x1fff, constellations:vec![mask], ..Cp::default() };
        for (trip, measured, failed, early) in [(1.02, true, false, true), (0.35, true, true, false),
            (1.02, false, false, false), (1.02, false, true, true), (0.35, false, true, false)] {
            let mut m = Modem::new(Settings::new(Law::Mu, &Info1c::default(), &asked, trip, true));
            if measured { m.set_line_round_trip(trip); }
            if failed { m.set_start_failed(); }
            m.stage = Stage::Phase4Cpt;
            m.source.start(Out::Ri);
            m.heard_cp(cpt.clone());
            assert_eq!(m.stage, Stage::Phase4Cp);
            assert_eq!(m.source.mp_ack, early, "round trip {trip} s, measured {measured}");
        }
    }

    /// Under [`EARLY_ED_TRIP`] the Ed waits for the CP, until a phase 4 of the
    /// call has failed after one.
    #[test]
    fn a_failed_phase_4_brings_the_early_ed_to_a_shorter_line() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked = Info1aPcm { md_length:0, uinfo:79, upstream:SymbolRate::S3200, frequency_offset:None };
        let cpt = Cp { data_mode:false, drn:9, upstream_rates:0x1fff, constellations:vec![(1u128<<88)-1], ..Cp::default() };
        for (trip, failed, early) in [(0.82, false, false), (0.82, true, true), (0.70, true, false), (0.95, false, false)] {
            let mut m = Modem::new(Settings::new(Law::Mu, &Info1c::default(), &asked, trip, true));
            if failed { m.set_start_failed(); }
            m.set_cpt_to_cp(2.586);
            m.stage = Stage::Phase4Cpt;
            m.source.start(Out::Ri);
            m.heard_cp(cpt.clone());
            assert_eq!(m.early_ed_at.is_some(), early, "{trip} s, failed {failed}");
        }
    }

    /// Live 2026-11-15, pcmup47, CX93001 over SignalWire at 1.10 s: with
    /// MP' from the start the modem sent CP' and E 0.18 s after its first
    /// CP and tone A 0.80 s after the E, both attempts -- before an Ed sent
    /// on hearing CP' could reach it. On a trip that long the Ed goes out
    /// ahead of the CP, and holds until the CP says what B1d goes out at.
    #[test]
    fn a_very_long_round_trip_sends_ed_ahead_of_the_cp() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked = Info1aPcm { md_length:0, uinfo:79, upstream:SymbolRate::S3200, frequency_offset:None };
        let mask=(1u128<<88)-1;
        let cpt = Cp { data_mode:false, drn:9, upstream_rates:0x1fff, constellations:vec![mask], ..Cp::default() };
        let cp = Cp { data_mode:true, drn:15, upstream_rates:0x1fff, constellations:vec![mask], ..Cp::default() };
        for (trip, early) in [(1.10, true), (1.02, true), (1.19, true), (0.65, false)] {
            let mut m = Modem::new(Settings::new(Law::Mu, &Info1c::default(), &asked, trip, true));
            m.set_line_round_trip(trip);
            m.stage = Stage::Phase4Cpt;
            m.source.start(Out::Ri);
            m.heard_cp(cpt.clone());
            // MP' going out, one of them whole.
            m.source.start(Out::Mp);
            m.source.pending = None;
            m.source.acknowledged = 1;
            let after = early_ed_after_cpt(trip, None);
            m.now += (after * FS) as u64 - 1;
            m.early_ed_due();
            assert_eq!(m.source.pending, None, "round trip {trip}: Ed before its time");
            m.now += 2;
            m.early_ed_due();
            if !early {
                assert_eq!(m.source.pending, None, "round trip {trip}: Ed early on a short trip");
                continue;
            }
            assert_eq!(m.source.pending, Some(Out::Ed));
            assert!(m.source.hold_ed);
            // In the modem's time: after its CP' (0.18 s after its first CP)
            // and before 0.8 s after its E.
            // In the modem's time, after it sent its CPt: data mode at 3.27,
            // 3.28 and 3.29 s; tone A at 3.19, 3.24 and 3.57 s.
            let lands = after + trip;
            assert!(lands > 3.28 && lands < 3.38, "round trip {trip}: the Ed lands {lands:.2} s after the CPt");
            m.source.start(Out::Ed);
            m.source.pending = None;
            // The modem's first CP, without its acknowledge: B1d at its rate,
            // and not "the modem has lost our MP".
            m.heard_cp(Cp { acknowledge:false, ..cp.clone() });
            assert!(!m.source.hold_ed);
            assert!(m.source.data_mode.is_some());
            assert_eq!(m.source.out, Out::Ed);
            assert_ne!(m.source.pending, Some(Out::Mp));
        }
    }

    /// A held Ed is zeros for as long as it is held, and B1d follows it the
    /// frame it is let go.
    #[test]
    fn a_retry_aims_its_early_ed_from_the_gap_the_modem_showed() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked = Info1aPcm { md_length:0, uinfo:79, upstream:SymbolRate::S3200, frequency_offset:None };
        let mask=(1u128<<88)-1;
        let cpt = Cp { data_mode:false, drn:9, upstream_rates:0x1fff, constellations:vec![mask], ..Cp::default() };
        let cp = Cp { data_mode:true, drn:14, upstream_rates:0x1fff, constellations:vec![mask], ..Cp::default() };
        let trip = 1.05;
        // First try: the fixed aim, and the gap is measured from what comes.
        let mut m = Modem::new(Settings::new(Law::Mu, &Info1c::default(), &asked, trip, true));
        m.set_line_round_trip(trip);
        assert_eq!(m.cpt_to_cp(), None);
        m.stage = Stage::Phase4Cpt;
        m.source.start(Out::Ri);
        m.heard_cp(cpt.clone());
        assert_eq!(m.early_ed_at, Some(m.now + (early_ed_after_cpt(trip, None) * FS) as u64));
        m.now += (3.062 * FS) as u64;
        m.heard_cp(cp.clone());
        let gap = m.cpt_to_cp().expect("the gap from CPt to CP");
        assert!((gap - 3.062).abs() < 0.001, "gap {gap}");
        // A CP in a renegotiation (no CPt this phase 4) measures nothing.
        m.now += FS as u64;
        m.heard_cp(cp.clone());
        assert!((m.cpt_to_cp().unwrap() - 3.062).abs() < 0.001);
        // The retry, a new modem told the gap: its Ed lands 0.23 s after the
        // modem's first CP when the gap repeats (3.019 s on the live call).
        let mut r = Modem::new(Settings::new(Law::Mu, &Info1c::default(), &asked, trip, true));
        r.set_line_round_trip(trip);
        r.set_cpt_to_cp(gap);
        r.stage = Stage::Phase4Cpt;
        r.source.start(Out::Ri);
        let t0 = r.now;
        r.heard_cp(cpt.clone());
        let after = (r.early_ed_at.unwrap() - t0) as f64 / FS;
        for (next_gap, lo, hi) in [(3.062, 0.22, 0.24), (3.019, 0.26, 0.28)] {
            let lands_after_cp = after + trip - next_gap;
            assert!(lands_after_cp > lo && lands_after_cp < hi, "gap {next_gap}: Ed {lands_after_cp:.3} s after the CP");
        }
        // Gaps that are not a CPt-to-CP gap are not kept.
        r.set_cpt_to_cp(0.5);
        assert_eq!(r.cpt_to_cp(), None);
    }

    #[test]
    fn a_held_ed_goes_on_until_it_is_let_go() {
        let mut source = Source::new(Law::Mu, 79, Jd::default(), 0.3);
        source.training = Some(shaped());
        source.mp = Some(Mp::default());
        source.start(Out::Trn2d);
        let mut decoder = Decoder::new(shaped());
        let mut descrambler = Scrambler::new(Mode::Call);
        let _ = read(&mut source, TRN2D_FRAMES + 40, &mut decoder, &mut descrambler);
        source.hold_ed = true;
        source.change(Out::Ed);
        let mut zeros = 0;
        for _ in 0..200 {
            let frame = read(&mut source, 1, &mut decoder, &mut descrambler).remove(0);
            zeros = if frame.iter().all(|&b| !b) { zeros + 1 } else { 0 };
        }
        assert!(zeros >= 150, "a held Ed stopped: {zeros} zero frames at the end");
        assert_eq!(source.out, Out::Ed);
        source.data_mode = Some(shaped());
        source.hold_ed = false;
        let mut decoder = Decoder::new(shaped());
        let mut descrambler = Scrambler::new(Mode::Call);
        let mut ones = 0;
        for _ in 0..(B1D_FRAMES + 10) {
            let frame = read(&mut source, 1, &mut decoder, &mut descrambler).remove(0);
            if frame.iter().all(|&b| b) { ones += 1; }
        }
        assert!(ones >= B1D_FRAMES - 2, "B1d did not follow the held Ed: {ones} frames of ones");
    }

    #[test]
    fn repeated_receive_searches_cannot_extend_the_recovery_deadline() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked = Info1aPcm { md_length:0, uinfo:79, upstream:SymbolRate::S3200, frequency_offset:None };
        let mut m = Modem::new(Settings::new(Law::Mu, &Info1c::default(), &asked, 0.7, true));
        m.cp = Some(Cp { data_mode:true, drn:1, upstream_rates:0x1fff, ..Cp::default() });
        m.source.mp = Some(Mp { answer_to_call:10, rates:Mp::rates_up_to(10), ..Mp::default() });
        let mask=(1u128<<88)-1;
        m.cpt=Some(Cp {drn:1,constellations:vec![mask],..Cp::default()});
        m.cp.as_mut().unwrap().constellations=vec![mask];
        m.source.data_mode=Mapping::from_cp(m.cp.as_ref().unwrap());
        m.source.start(Out::Data);
        m.stage = Stage::Data;
        m.status = Status::Connected { downstream:28000, upstream:24000 };
        m.now = FS as u64;
        m.start_upstream_acquisition();
        assert!(m.acquirer.is_some());
        assert!(matches!(m.status, Status::Connected {..}), "receive-only recovery must keep feeding downstream");
        for seconds in 2..9 {
            m.now = seconds * FS as u64;
            // A failed acquisition restarts the search without producing new
            // LAPM frames or increasing the CRC counter, as in the capture.
            m.start_upstream_acquisition();
            m.check_acquisition_deadline();
            assert!(!m.wants_retrain);
        }
        m.now = 9 * FS as u64;
        m.check_acquisition_deadline();
        assert!(m.renegotiating, "a healthy-looking PLL must not strand PPP in an endless framing search");
        assert!(!m.take_retrain(), "try the shorter framing handshake before full retraining");
        assert!(m.deadline.is_some(), "rate recovery must retain a bounded E deadline");
        // If the newly framed data fails too, do not loop rate recovery.
        m.renegotiating=false;
        m.status=Status::Connected {downstream:28000,upstream:24000};
        m.stage=Stage::Data;
        m.acquisition_since=Some(m.now);
        m.now+=8*FS as u64;
        m.check_acquisition_deadline();
        assert!(m.take_retrain(), "an unsuccessful shorter recovery must fall back to full retraining");
    }

    #[test]
    fn framing_recovery_uses_duplex_quality_without_capping_healthy_calls() {
        assert_eq!(recovery_upstream_limit(24.0,3200.0,10),7);
        assert_eq!(recovery_upstream_limit(40.0,3200.0,12),12);
        assert_eq!(recovery_upstream_limit(40.0,3200.0,8),8);
        assert_eq!(recovery_upstream_limit(f64::NAN,3200.0,10),9);
        assert_eq!(recovery_upstream_limit(-10.0,3200.0,10),2);
    }
    #[test]
    fn training_snr_reserves_margin_for_the_data_path() {
        // The real ATA's 35 dB training / 30 dB data must not offer 28,800.
        assert_eq!(upstream_with_headroom(35.0, 3200.0, 14, 6.0), 10);
        // A clean line can still offer full upstream rate.
        assert_eq!(upstream_with_headroom(45.0, 3200.0, 14, 6.0), 14);
        // Respect the negotiated symbol-rate ceiling too.
        assert_eq!(upstream_with_headroom(45.0, 3200.0, 12, 6.0), 12);
    }

    #[test]
    fn continuous_receive_loss_requires_five_seconds() {
        let mut since = None;
        assert!(!held_loss(&mut since, 100, true));
        assert!(!held_loss(&mut since, 40099, true));
        assert!(held_loss(&mut since, 40100, true));
    }

    #[test]
    fn recovered_lock_does_not_accumulate_old_loss() {
        let mut since = None;
        assert!(!held_loss(&mut since, 0, true));
        assert!(!held_loss(&mut since, 39999, true));
        assert!(!held_loss(&mut since, 40000, false));
        assert!(!held_loss(&mut since, 80000, true));
        assert!(!held_loss(&mut since, 119999, true));
        assert!(held_loss(&mut since, 120000, true));
    }
    use crate::v90::encoder::Decoder;
    use crate::v90::modulus::Constellation;
    use crate::v90::sign::Redundancy;

    /// A mapping with shaping on: Sr one, ld one, a zero at 4 kHz.
    fn shaped() -> Mapping {
        let sets: [Constellation; INTERVALS] = std::array::from_fn(|_| Constellation::new((40..100).collect()));
        let mut mapping = Mapping::best(sets, Redundancy::One);
        mapping.k = 30;
        mapping.lookahead = 1;
        mapping.shaping = [-64, 0, -32, 0];
        mapping
    }

    /// The data frames coming out of `source`, read back as the analogue
    /// modem reads them: 5.4's decoder, and the scrambler undone.
    fn read(source: &mut Source, frames: usize, decoder: &mut Decoder, descrambler: &mut Scrambler) -> Vec<Vec<bool>> {
        (0..frames)
            .map(|_| {
                let mut ucodes = [0u8; INTERVALS];
                let mut positive = [false; INTERVALS];
                for i in 0..INTERVALS {
                    let (u, negative) = ucode::nearest(Law::Mu, (source.next() * 32768.0).round() as i32);
                    ucodes[i] = u;
                    positive[i] = !negative;
                }
                let frame = Frame { ucodes, positive };
                decoder.frame(frame).into_iter().map(|b| descrambler.descramble(b)).collect()
            })
            .collect()
    }

    /// 5.4.5.5: with look-ahead, a frame's bits are taken ld shaping frames
    /// before it can go. TRN2d, MP and Ed are one run of the coding and B1d
    /// starts another (8.6.1, 8.6.5), so Ed's two frames of zeros have to be
    /// out before B1d's first -- which, with the next frame's bits made up
    /// where they were not known, they were not: one frame of Ed went, and
    /// the analogue modem never saw Ed at all.
    #[test]
    fn a_look_ahead_leaves_every_frame_where_it_belongs() {
        let mut source = Source::new(Law::Mu, 79, Jd::default(), 0.3);
        source.training = Some(shaped());
        source.data_mode = Some(shaped());
        source.mp = Some(Mp::default());
        source.start(Out::Trn2d);
        let mut decoder = Decoder::new(shaped());
        let mut descrambler = Scrambler::new(Mode::Call);
        // TRN2d: scrambled ones, every frame of it.
        let trn2d = read(&mut source, TRN2D_FRAMES, &mut decoder, &mut descrambler);
        assert!(trn2d.iter().all(|f| f.iter().all(|&b| b)), "TRN2d did not come back as ones");
        // A few MPs, and then Ed.
        let _ = read(&mut source, 40, &mut decoder, &mut descrambler);
        source.change(Out::Ed);
        let mut zeros = 0;
        let mut frames = 0;
        while zeros < ED_FRAMES {
            let frame = read(&mut source, 1, &mut decoder, &mut descrambler).remove(0);
            zeros = if frame.iter().all(|&b| !b) { zeros + 1 } else { 0 };
            frames += 1;
            assert!(frames < 100, "Ed never came whole");
        }
        // B1d, with the coding started afresh, and data after it: in order,
        // and from its first bit.
        let sent: Vec<bool> = (0..3000).map(|n| n % 7 < 3).collect();
        source.data.extend(sent.iter().copied());
        let mut decoder = Decoder::new(shaped());
        let mut descrambler = Scrambler::new(Mode::Call);
        let b1d = read(&mut source, B1D_FRAMES, &mut decoder, &mut descrambler);
        assert!(b1d.iter().all(|f| f.iter().all(|&b| b)), "B1d did not follow Ed");
        let d = shaped().frame_bits();
        let got: Vec<bool> = read(&mut source, sent.len() / d, &mut decoder, &mut descrambler).concat();
        assert_eq!(got[..], sent[..got.len()]);
    }
    #[test]
    fn a_v34_upstream_link_slips_its_downstream_by_one_symbol() {
        // Call 2 on 2026-11-14: playout moved +640 samples (4 mod 6), the
        // analogue modem stopped answering, and with no slip on a V.34
        // upstream link only a full retrain was left.
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked=Info1aPcm { md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None };
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.87,true));
        m.source.data_mode=Some(shaped());
        m.source.start(Out::B1d);
        m.stage=Stage::Phase4Cp;
        assert!(!m.slip_downstream(),"nothing to slip before data mode");
        m.stage=Stage::Data;
        m.status=Status::Connected { downstream:46666, upstream:24000 };
        for _ in 0..(B1D_FRAMES+2)*INTERVALS {m.source.next();}
        assert_eq!(m.source.out,Out::Data);
        let before=m.source.symbol;
        assert!(m.slip_downstream());
        for _ in 0..12 {m.step(0.0);}
        assert_eq!(m.source.symbol-before,13,"twelve samples out, thirteen symbols spent");
        for _ in 0..12 {m.step(0.0);}
        assert_eq!(m.source.symbol-before,25,"one slip per request");
    }

    #[test]
    fn an_mp_after_data_goes_out_in_the_training_mapping() {
        let mut source = Source::new(Law::Mu, 79, Jd::default(), 0.3);
        let mut data = shaped();
        data.k = 20;
        source.training = Some(shaped());
        source.data_mode = Some(data.clone());
        source.mp = Some(Mp::default());
        source.start(Out::B1d);
        for _ in 0..(B1D_FRAMES + 8) * INTERVALS { source.next(); }
        assert_eq!(source.out, Out::Data);
        assert_eq!(source.encoder.as_ref().map(|e| e.mapping().clone()), Some(data));
        source.change(Out::Mp);
        for _ in 0..64 * INTERVALS {
            source.next();
            if source.out == Out::Mp { break; }
        }
        assert_eq!(source.out, Out::Mp);
        assert_eq!(source.encoder.as_ref().map(|e| e.mapping().clone()), Some(shaped()),
            "MP' is read in TRN2d's mapping, not the data mode's");
    }

    /// Call 9 on 2026-11-14: the caller's CP' answered our MP', our Ed and
    /// its repeat went unread, and the caller went back to CP without the
    /// acknowledge bit -- it no longer had our MP -- for two seconds before
    /// tone A. Data mode was all it heard from us in that time.
    #[test]
    fn a_cp_without_acknowledge_after_ed_brings_mp_prime_back() {
        use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};
        let asked=Info1aPcm { md_length:0,uinfo:79,upstream:SymbolRate::S3200,frequency_offset:None };
        let mut m=Modem::new(Settings::new(Law::Mu,&Info1c::default(),&asked,0.87,true));
        let mask=(1u128<<88)-1;
        let cpt=Cp {drn:1,constellations:vec![mask],..Cp::default()};
        let cp=Cp {data_mode:true,acknowledge:true,drn:1,constellations:vec![mask],..cpt.clone()};
        m.cpt=Some(cpt);
        m.source.training=Some(shaped());
        m.source.data_mode=Mapping::from_cp(&cp);
        m.source.mp=Some(Mp::default());
        m.source.mp_ack=true;
        m.cp=Some(cp.clone());
        m.stage=Stage::Phase4Cp;
        m.renegotiating=true;
        m.source.start(Out::Data);
        m.ed_tries=ED_TRIES;
        m.ed_at=Some(m.now);
        m.now+=(0.25*FS) as u64;
        m.heard_cp(Cp {acknowledge:false,..cp.clone()});
        assert_eq!(m.source.pending,Some(Out::Mp),"the caller lost our MP: send it MP' again");
        assert_eq!(m.ed_tries,0);
        assert!(m.deadline.is_some_and(|(at,_)| at>m.now+(2.0*FS) as u64),"a fresh round gets a fresh E deadline");
        for _ in 0..64*INTERVALS {
            m.source.next();
            if m.source.out==Out::Mp {break;}
        }
        assert_eq!(m.source.out,Out::Mp);
        // A second CP without acknowledge changes nothing more.
        m.heard_cp(Cp {acknowledge:false,..cp.clone()});
        assert!(m.source.pending.is_none());
        while m.source.acknowledged==0 {m.source.next();}
        m.heard_cp(cp);
        m.stage_step();
        assert_eq!(m.source.pending,Some(Out::Ed),"its CP' answers the MP': Ed again");
        assert_eq!(m.ed_tries,1);
    }

    #[test]
    fn data_renegotiation_consumes_the_request_before_flushing() {
        let mut source = Source::new(Law::Mu, 79, Jd::default(), 0.3);
        source.training = Some(shaped());
        source.data_mode = Some(shaped());
        source.mp = Some(Mp::default());
        source.start(Out::B1d);
        for _ in 0..(B1D_FRAMES + 8) * INTERVALS {
            source.next();
        }
        assert_eq!(source.out, Out::Data);
        source.change(Out::Rd);
        for _ in 0..20000 {
            source.next();
            if source.out == Out::Mp {
                assert!(source.pending.is_none(), "stale Rd request would restart renegotiation after MP");
                for _ in 0..2000 {
                    source.next();
                    assert_eq!(source.out, Out::Mp);
                }
                return;
            }
        }
        panic!("renegotiation never reached MP");
    }

}
