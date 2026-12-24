//! Phase 2 of the start-up (11.2): probing and ranging.
//!
//! What happens, from the end that dialled (Figure 16):
//!
//! 1. Both ends send an INFO0 and follow it with a tone, the call modem
//!    tone B at 1200 Hz and the answer modem tone A at 2400 (11.2.1.1.1,
//!    11.2.1.2.1).
//! 2. The answer modem, hearing tone B, reverses tone A. The call modem
//!    answers with a reversal of tone B exactly 40 ms after hearing that one,
//!    and the answer modem answers that with another, again 40 ms on. Each
//!    end now has a reversal of its own and the far end's answer to it, and
//!    the time between them less the 40 ms is the round trip (11.2.1.1.4,
//!    11.2.1.2.4).
//! 3. The answer modem sends L1 and L2 and the call modem measures the line
//!    with them; then the other way round, after one more pair of reversals
//!    (11.2.1.1.5 to 11.2.1.1.7, 11.2.1.2.5 to 11.2.1.2.8).
//! 4. The call modem sends INFO1c, what it found; the answer modem answers
//!    with INFO1a, what the two of them will use (11.2.1.1.8, 11.2.1.2.9).
//!
//! Each end listens on the other's frequency throughout -- tone A and INFO
//! from the answer modem are on 2400 Hz, tone B and INFO from the call modem
//! on 1200 -- and the probing signal leaves out 1200 and 2400 Hz, so that
//! each end can hear the other's tone over the echo of its own L2.

use dsp::{ReversalDetector, ToneDetector};

use super::dpsk::{self, Side};
use super::info::{Info, Info0, Info0d, Info1a, Info1aPcm, Info1c, Probed, SymbolRate, X2Marker};
use crate::v90;
use super::probe::{self, Analyzer, Reading};

/// Which end of the call this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Call,
    Answer,
}

impl Role {
    fn side(self) -> Side {
        match self {
            Self::Call => Side::Call,
            Self::Answer => Side::Answer,
        }
    }

    fn far(self) -> Side {
        match self {
            Self::Call => Side::Answer,
            Self::Answer => Side::Call,
        }
    }
}

/// V.90's part in phase 2 (9.2/V.90), where there is one.
///
/// V.90 runs V.34's phase 2 with its own INFO sequences, and gives the two
/// sides by what the modems are rather than by who dialled: "INFO sequences
/// are transmitted by the analogue modem with a carrier frequency of 2400 Hz
/// ... by the digital modem with a carrier frequency of 1200 Hz" (8.2.3.1).
/// So the analogue modem is V.34's answer modem here even though it placed
/// the call, and the digital modem V.34's call modem.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pcm {
    /// The analogue modem: it asks for V.90 in INFO1a when the far end's
    /// INFO0 was an INFO0d.
    Analogue,
    /// The digital modem, whose INFO0 is this INFO0d. Its bits 12 to 28 are
    /// filled in from this end's own capabilities.
    Digital(Info0d),
}

impl Pcm {
    /// The V.34 side this takes in phase 2.
    pub fn role(self) -> Role {
        match self {
            Self::Analogue => Role::Answer,
            Self::Digital(_) => Role::Call,
        }
    }
}

/// How phase 2 is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    /// INFO1a is across, and phase 3 is next.
    Done,
    /// It went wrong, and why. Where the recommendation would retrain, this
    /// stops: a retrain starts phase 2 again from its top, and nothing after
    /// phase 2 exists here to make going round again worth it.
    Failed(&'static str),
}

/// "40 ± 1 ms" from a far reversal arriving to the answering one leaving
/// (11.2.1.1.3, 11.2.1.1.6 and 11.2.1.2.5).
/// How long after this end's L1 an x2 client's marker is taken: D-Modem's
/// server's 800 ms (x2-facts, "Phase 2 marker"); the latest seen came 100 ms
/// after.
const X2_MARKER_WAIT: f64 = 0.800;

/// INFO1's frequency offset field when it says K56flex: 1, one step of
/// 0.02 Hz (libv90modem's `docs/history/k56-facts.md`, "Phase 2").
pub const K56_OFFSET: f64 = 0.02;

const TURN: f64 = 0.040;

/// A tone goes on "for another 10 ms after the phase reversal".
const AFTER_REVERSAL: f64 = 0.010;

/// The answer modem's tone A before its reversals: "at least 50 ms" in
/// 11.2.1.2.3 and exactly 50 in 11.2.1.2.6.
const TONE_A_FIRST: f64 = 0.050;

/// How long L2 is read for: "a period of time not to exceed 500 ms", and
/// well short of that.
///
/// The limit is a comparison with the far end's clock, not a target. The end
/// sending L2 gives the other's tone "600 ms plus a round trip delay from the
/// beginning of L2" (11.2.2.2.3; 650 for the call modem's wait, 11.2.2.1.5),
/// and the round trips cancel: a tone started after 500 ms of L2 reaches the
/// far end with 100 ms left for its detector to hear it over the echo of its
/// own L2. A real modem called on 2026-09-17, with a line that echoed us back
/// only 25 dB down, used all of it: in each of three attempts its tone A came
/// 92 to 103 ms after ours arrived, a few milliseconds either side of that
/// deadline. Each time it then ignored our reversal and probe, and retrained
/// 2 s and two round trips later. The modems that get through answer 20 to
/// 50 ms after our tone arrives, and dialup.world reads only about 250 ms of
/// our L2. Three hundred is fourteen of the analyzer's windows, which its
/// median still reads a jitter-buffer slip or two past.
const L2_READ: f64 = 0.300;

/// Silence before the tone that starts or answers a retrain: "70 ± 5 ms"
/// (11.5.1.1, 11.5.1.2, 11.5.2.1, 11.5.2.2).
const RETRAIN_SILENCE: f64 = 0.070;

/// Allowed on top of the recommendation's waits for the far end's tone after
/// this end's L2 (11.2.2.1.5, 11.2.2.2.3). The far end may read the whole
/// 500 ms, which leaves 150 and 100 ms of those waits, and a jitter-buffer
/// slip can take twenty of them. Waiting longer costs nothing: the far end's
/// own wait for what follows has seconds in it.
const TONE_AFTER_PROBE_SLACK: f64 = 0.300;

/// What is let go past before reading L2, so the windows see the line settled
/// on it rather than the step from L1.
const L2_SETTLE: f64 = 0.020;

/// 11.2.2.1.3 and 11.2.2.2.2: a reversal expected back within 2000 ms.
const REVERSAL_WAIT: f64 = 2.0;

/// Amplitude a tone has to reach before it counts as there, as V.32's start-up
/// uses.
const AUDIBLE: f64 = 0.008;

/// Bandwidth of the reversal detector, which V.32's start-up has measured the
/// latency of against real calls.
const REVERSAL_BANDWIDTH: f64 = 60.0;

/// How much of what is 150 Hz either side a tone has to reach to count as the
/// far end's tone rather than this end's own L2 leaking into its detector.
///
/// L2 has tones 150 Hz either side of both 1200 and 2400 Hz, and the echo of
/// this end's own L2 can be far louder than the far end's tone -- on a line
/// that loses 30 dB and reflects 15, by fifteen decibels. So the far tone is
/// not asked to stand above its neighbours, only above what they leak. The
/// detectors are 10 Hz wide, which lets a tone 150 Hz away through at about
/// one per cent; a twentieth is five times that.
const OVER_LEAKAGE: f64 = 0.05;

/// Width of the presence detectors.
const PRESENCE_BANDWIDTH: f64 = 10.0;

/// How long a tone has to be there before it is believed.
const TONE_HELD: f64 = 0.020;

/// How far below the level V.90's analogue modem heard the digital modem's
/// tone B at in phase 2 a tone B can arrive later in the same call and still
/// be the digital modem's: half, 6 dB down.
///
/// The digital modem sends everything in phase 2 but L1 "at the nominal
/// transmit power level", and a retrain brings it back to that power
/// (8.2/V.90): a power INFO0d names once for the whole call (Table 7/V.90,
/// bits 29:32). So a retrain's tone B comes over the same line as loud as the
/// tone B phase 2 heard, give or take what a softphone's gain control has
/// done since. A softphone's own beep at the end of a call need not: one at
/// exactly 1200 Hz, clean and 200 ms long, came as the server hung up on four
/// live calls (live-1790032877, live-1790031913, live-1789986037,
/// live-1789986211), 10 dB below the server's tone B, and was taken for tone
/// B -- in data mode on the first, which then retrained into a dead call,
/// and by the phase 2 of a retrain already under way on the second. The
/// server's own retrain in live-1789986211 arrived at the level its phase 2
/// tone B had.
pub(crate) const TONE_B_FLOOR: f64 = 0.5;

/// No part of phase 2 takes this long, round trips and all.
const GIVE_UP: f64 = 20.0;

/// 11.2.2.2.1: tone B, for an answer modem still without INFO0c, is a tone
/// held longer than a whole INFO0 (45 bits at 600 bit/s, 75 ms). Runs of
/// zeros inside INFO0c itself are a steady tone for a while, and taking one
/// of those for tone B repeated INFO0a in the middle of a good INFO0c.
const INFO0_TONE_B: f64 = 0.100;

/// Where phase 2 has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    // The call modem.
    CallInfo0,
    CallFirstReversal,
    CallRanging,
    CallReadProbe,
    CallAwaitTone,
    CallSendProbe,
    CallInfo1,
    CallInfoRecovery,
    QuickTone,
    QuickRanging,
    QuickInfo1,
    // The answer modem.
    AnswerInfo0,
    AnswerAwaitTone,
    AnswerRanging,
    AnswerSendProbe,
    AnswerProbeReversal,
    AnswerReadProbe,
    AnswerInfo1,
    // Both.
    Finished,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::CallInfo0 | Self::AnswerInfo0 => "V.34 INFO0",
            Self::CallFirstReversal | Self::AnswerAwaitTone => "V.34 tones",
            Self::CallRanging | Self::AnswerRanging => "V.34 ranging",
            Self::CallReadProbe | Self::AnswerReadProbe => "V.34 reading the probe",
            Self::CallAwaitTone | Self::AnswerProbeReversal => "V.34 tones again",
            Self::CallSendProbe | Self::AnswerSendProbe => "V.34 sending the probe",
            Self::CallInfo1 | Self::AnswerInfo1 => "V.34 INFO1",
            Self::CallInfoRecovery => "V.34 INFO1 recovery",
            Self::Finished => "V.34 phase 2 done",
            Self::QuickTone=>"V.92 short phase 2 tones",
            Self::QuickRanging=>"V.92 short phase 2 ranging",
            Self::QuickInfo1=>"V.92 short phase 2 INFO1a",
        }
    }
}

/// What is on the line from this end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Speaking {
    Silent,
    /// An INFO sequence or a tone, through the DPSK modulator.
    Carrier,
    /// L1 until the sample given, and L2 after it.
    Probe { l1_until: u64 },
}

/// A tone that is there and standing clear of what is either side of it.
#[derive(Debug, Clone)]
struct Presence {
    tone: ToneDetector,
    below: ToneDetector,
    above: ToneDetector,
    held: u64,
    /// The most the tone has read since this was last cleared.
    peak: f64,
    /// How loud a tone that has been there long enough has to be to be the
    /// far end's: [`AUDIBLE`], unless the far end's tone has been heard
    /// before (see [`TONE_B_FLOOR`]).
    floor: f64,
}

impl Presence {
    fn new(freq: f64, fs: f64) -> Self {
        Self {
            tone: ToneDetector::new(freq, PRESENCE_BANDWIDTH, fs),
            below: ToneDetector::new(freq - 150.0, PRESENCE_BANDWIDTH, fs),
            above: ToneDetector::new(freq + 150.0, PRESENCE_BANDWIDTH, fs),
            held: 0,
            peak: 0.0,
            floor: AUDIBLE,
        }
    }

    /// Whether the tone has been there for `n` samples and is loud enough
    /// now to be the far end's.
    ///
    /// The time runs from when the tone is first audible, and the level is
    /// judged when it is up, by which time the detector has come most of the
    /// way to the tone's: timed from when it passed the floor, the wait would
    /// grow by however long the detector took to rise that far. With no level
    /// heard before, the floor is [`AUDIBLE`], which a tone that has been
    /// there at all is already above, and this is `held >= n` as it was.
    fn stood(&self, n: u64) -> bool {
        self.held >= n && self.tone.amplitude() > self.floor
    }

    /// Whether what is either side of the tone is louder than the tone, which
    /// is what a probing signal looks like from here: L2 has tones 150 Hz
    /// either side of 1200 and 2400 Hz and nothing at either.
    fn probing(&self) -> bool {
        self.below.amplitude().max(self.above.amplitude()) > self.tone.amplitude()
    }

    fn feed(&mut self, x: f64) {
        self.tone.feed(x);
        self.below.feed(x);
        self.above.feed(x);
        let there = self.tone.amplitude() > AUDIBLE
            && self.tone.amplitude() > OVER_LEAKAGE * self.below.amplitude().max(self.above.amplitude());
        self.held = if there { self.held + 1 } else { 0 };
        self.peak = self.peak.max(self.tone.amplitude());
    }
}

/// Trainings unanswered at a symbol rate before another is chosen.
const UNANSWERED: u8 = 2;

/// Phase 2, one end of it.
#[derive(Debug, Clone)]
pub struct Modem {
    role: Role,
    fs: f64,
    /// Samples since phase 2 began.
    now: u64,
    stage: Stage,
    status: Status,
    /// When the stage began, and a deadline for it where it has one.
    since: u64,
    deadline: Option<u64>,

    tx: dpsk::Transmitter,
    probe: probe::Generator,
    speaking: Speaking,
    /// A reversal of this end's tone, due at this sample.
    reverse_at: Option<u64>,
    /// When this end's last reversal went out.
    reversed_at: Option<u64>,
    /// This end's tone stops at this sample.
    silence_at: Option<u64>,
    /// L1 starts at this sample.
    probe_at: Option<u64>,
    /// This end's tone starts at this sample, after a retrain's silence.
    tone_at: Option<u64>,

    rx: dpsk::Receiver,
    reversals: ReversalDetector,
    presence: Presence,
    /// Reversals detected before this sample are not tone reversals but the
    /// tail of an INFO sequence, which is DPSK and full of them.
    ignore_reversals_until: u64,
    /// V.8's handover silence belongs to the transmitter: the receiver is
    /// listening, but nothing is sent until it ends.
    silent_until: u64,
    analyzer: Analyzer,
    /// The stretch of L2 being read.
    read_from: u64,
    read_until: u64,

    ours: Info0,
    far: Option<Info0>,
    /// How often this end (the answer modem) sent its training at each symbol
    /// rate and the call modem never answered, by index: after
    /// [`UNANSWERED`], not asked for again while another will do (see
    /// [`Modem::training_unanswered`]).
    unanswered: [u8; 6],
    /// When the far end's INFO0 was last received, for noticing it come again.
    far_info0_count: u32,
    first_reversal_at: Option<u64>,
    round_trip: Option<u64>,
    reading: Option<Reading>,
    info1c: Option<Info1c>,
    info1a: Option<Info1a>,
    /// Times a timeout of 11.2.2 was taken instead of the signal it waited for.
    recoveries: u32,
    /// Where tone B began, after this end's INFO0 or a retrain's silence.
    tone_b_from: Option<u64>,
    info1_repeats: u8,
    recovery_tone_held: u64,
    /// Set when the failure is one to retrain from.
    retrain_instead: bool,
    /// V.90's part, if this is V.90's phase 2.
    pcm: Option<Pcm>,
    /// Whether an analogue modem that meets a digital one asks for V.34
    /// anyway, having found the line will not carry PCM.
    pcm_declined: bool,
    /// The far end's INFO0d, if it sent one.
    far_info0d: Option<Info0d>,
    /// An INFO1a asking for V.90, sent or received.
    info1a_pcm: Option<Info1aPcm>,
    /// V.92: whether INFO1d offers PCM upstream (bit 70), and the INFO1a
    /// that took the offer (Table 18).
    pcm_upstream_offer: bool,
    pcm_upstream: Option<crate::v92::PcmUpstreamRequest>,
    /// V.90's analogue modem: the level a digital modem's tone B stood at
    /// just before the reversal that answered this end's (9.2.2.1.4), in the
    /// call's first phase 2 to get that far. A retrain's phase 2 is given it,
    /// and takes nothing much quieter for tone B (see [`TONE_B_FLOOR`]).
    tone_b_level: Option<f64>,
    v92: bool,
    short_phase2: bool,
    /// V.92 9.10: listening for the analogue modem's MH sequences in a
    /// retrain, and answering them. Only a digital modem's retrain has it.
    hold: Option<Box<HoldState>>,
    held: Option<crate::v92::Held>,
    /// Whether this answering modem offers U.S. Robotics x2.
    x2: bool,
    /// The x2 client's marker, if one came in place of its L2 and INFO1c.
    x2_marker: Option<X2Marker>,
    /// The last sample a marker is taken at: 800 ms after this end's L1.
    x2_until: Option<u64>,
    /// Whether this answering modem offers K56flex, which V.8 bis agreed.
    k56: bool,
    /// K56flex offered no more: see [`Self::decline_k56`].
    k56_declined: bool,
    /// Whether the client's INFO1c accepted K56flex and our INFO1a said so.
    k56_flagged: bool,
    /// A call modem whose INFO1c says it takes K56flex: a K56flex client
    /// after V.8 bis agreed it.
    k56_client: bool,
}

/// The held end's half of 9.10.
#[derive(Debug, Clone)]
struct HoldState {
    rx: dpsk::Receiver,
    t1: crate::v92::HoldTimeout,
    /// The initiating sequence being answered, and the answer, if any yet.
    answering: Option<(crate::v92::HoldMessage, Option<crate::v92::HoldMessage>)>,
    /// When the initiating sequence was last received, and when the
    /// answering began.
    last_heard: u64,
    began: u64,
}

/// Longest a modem-on-hold exchange may go on: MHreq may be held for 30 s
/// after MHack (9.10.2.1), and a little over that is allowed for.
const HOLD_EXCHANGE_LIMIT: f64 = 35.0;

impl Modem {
    /// Every field at rest: silent, at the finished stage, nothing heard. The
    /// two ways in fill in the rest.
    fn blank(role: Role, fs: f64) -> Self {
        let far_tone = role.far().carrier();
        Self {
            role,
            fs,
            now: 0,
            stage: Stage::Finished,
            status: Status::Running,
            since: 0,
            deadline: None,
            tx: dpsk::Transmitter::new(role.side(), fs),
            probe: probe::Generator::new(fs),
            speaking: Speaking::Silent,
            reverse_at: None,
            reversed_at: None,
            silence_at: None,
            probe_at: None,
            tone_at: None,
            rx: dpsk::Receiver::new(role.far(), fs),
            reversals: ReversalDetector::new(far_tone, REVERSAL_BANDWIDTH, AUDIBLE, fs),
            presence: Presence::new(far_tone, fs),
            ignore_reversals_until: 0,
            silent_until: 0,
            analyzer: Analyzer::new(fs),
            read_from: u64::MAX,
            read_until: u64::MAX,
            ours: Self::capabilities(),
            far: None,
            unanswered: [0; 6],
            far_info0_count: 0,
            first_reversal_at: None,
            round_trip: None,
            reading: None,
            info1c: None,
            info1a: None,
            recoveries: 0,
            tone_b_from: None,
            info1_repeats: 0,
            recovery_tone_held: 0,
            retrain_instead: false,
            pcm: None,
            pcm_declined: false,
            far_info0d: None,
            info1a_pcm: None,
            pcm_upstream_offer: std::env::var("V92_PCM_UPSTREAM").is_ok_and(|v| v == "1"),
            pcm_upstream: None,
            tone_b_level: None,
            v92: false,
            hold: None,
            held: None,
            short_phase2: false,
            x2: false,
            x2_marker: None,
            x2_until: None,
            k56: false,
            k56_declined: false,
            k56_flagged: false,
            k56_client: false,
        }
    }

    /// Phase 2 from its start: the 75 ms of silence that end phase 1 have
    /// already gone.
    pub fn new(role: Role, fs: f64) -> Self {
        let mut modem = Self::blank(role, fs);
        modem.stage = match role {
            Role::Call => Stage::CallInfo0,
            Role::Answer => Stage::AnswerInfo0,
        };
        modem.speaking = Speaking::Carrier;
        // 11.2.1.1.1 and 11.2.1.2.1: INFO0 "with bit 28 set to 0, followed by"
        // this end's tone -- which the modulator carries on into by itself.
        let bits = modem.info0_bits();
        modem.tx.send(&bits);
        modem
    }

    /// The answering modem's phase 2, offering U.S. Robotics x2 as well.
    ///
    /// libv90modem's `docs/history/x2-facts.md`, "Phase 2 marker": a Courier
    /// knows an x2 server by bit 23 or bit 24 of its INFO0a (ITU numbering),
    /// so INFO0a says `max_sr_diff` 4, bit 23 alone of 21:23, and CME, bit
    /// 24. An x2 client then sends no L1, L2 or INFO1c: one marker frame 10 to
    /// 100 ms after this end's L1, and is quiet until phase 3. A marker is
    /// taken up to 800 ms after L1 ends, as D-Modem's server does; with none,
    /// phase 2 goes on as V.34's, and a V.34 caller sees nothing but the two
    /// INFO0a bits, both of which V.34 allows.
    pub fn answering_x2(fs: f64) -> Self {
        let mut modem = Self::blank(Role::Answer, fs);
        modem.x2 = true;
        modem.ours.asymmetry = 4;
        modem.ours.cme = true;
        modem.rx = dpsk::Receiver::new(Role::Answer.far(), fs).with_x2();
        modem.stage = Stage::AnswerInfo0;
        modem.speaking = Speaking::Carrier;
        let bits = modem.info0_bits();
        modem.tx.send(&bits);
        modem
    }

    /// The answering modem's phase 2 after V.8 bis agreed K56flex: V.34's,
    /// with INFO1a's frequency offset field saying K56flex when the client's
    /// INFO1c accepts it (libv90modem's `docs/history/k56-facts.md`,
    /// "Phase 2"). The client's upstream is at 3200 baud, since its codec
    /// runs at 9600 Hz.
    pub fn answering_k56(fs: f64, lead_in: f64) -> Self {
        let mut modem = Self::blank(Role::Answer, fs);
        modem.silent_until = (lead_in * fs).round() as u64;
        modem.k56 = true;
        modem.stage = Stage::AnswerInfo0;
        modem.speaking = Speaking::Carrier;
        let bits = modem.info0_bits();
        modem.tx.send(&bits);
        modem
    }

    /// The call modem's phase 2 after V.8 bis agreed K56flex: INFO1c's
    /// frequency offset field says this end takes K56flex.
    pub fn calling_k56(fs: f64) -> Self {
        let mut modem = Self::new(Role::Call, fs);
        modem.k56_client = true;
        modem
    }

    /// Whether phase 2 ended with INFO1a saying K56flex: the call is
    /// K56flex's, and phase 3 is not V.34's.
    pub fn k56_flagged(&self) -> bool {
        self.k56_flagged
    }

    /// The x2 client's marker, when phase 2 ended on one: the call is x2's.
    pub fn x2_marker(&self) -> Option<X2Marker> {
        self.x2_marker
    }

    /// V.90's phase 2 from its start (9.2.1.1.1, 9.2.2.1.1).
    pub fn v90(pcm: Pcm, fs: f64) -> Self {
        let mut modem = Self::blank(pcm.role(), fs);
        modem.pcm = Some(pcm);
        modem.stage = match pcm.role() {
            Role::Call => Stage::CallInfo0,
            Role::Answer => Stage::AnswerInfo0,
        };
        modem.speaking = Speaking::Carrier;
        let bits = modem.info0_bits();
        modem.tx.send(&bits);
        modem
    }

    /// V.92 negotiation with V.90/QAM data mode. PCM upstream is not offered.
    pub fn v92_digital(info0d: Info0d, fs: f64) -> Self {
        let mut modem=Self::blank(Role::Call,fs);
        modem.pcm=Some(Pcm::Digital(info0d)); modem.v92=true;
        modem.stage=Stage::CallInfo0; modem.speaking=Speaking::Carrier;
        modem.tx.send(&modem.info0_bits()); modem
    }

    /// V.90's phase 2 as a retrain: "Any subsequent retrains shall use Phase
    /// 2 of V.90 regardless of the analogue modem's choice of operating mode"
    /// (9.2.1.1.8, 9.2.2.1.9).
    pub fn v90_retrain(pcm: Pcm, fs: f64, far: Info0, far_info0d: Option<Info0d>) -> Self {
        let mut modem = Self::retrain(pcm.role(), fs, far);
        modem.pcm = Some(pcm);
        modem.far_info0d = far_info0d;
        modem
    }

    /// A retrain of this phase 2 (11.5): the same end, the same far end, and
    /// V.90's part kept if there is one.
    pub fn again(&self) -> Self {
        let far = self.far.unwrap_or_default();
        let mut modem = match self.pcm {
            Some(pcm) => Self::v90_retrain(pcm, self.fs, far, self.far_info0d),
            None => Self::retrain(self.role, self.fs, far),
        };
        modem.unanswered = self.unanswered;
        modem.pcm_declined = self.pcm_declined;
        modem.pcm_upstream_offer = self.pcm_upstream_offer;
        modem.v92 = self.v92;
        modem.k56 = self.k56;
        modem.k56_declined = self.k56_declined;
        modem.k56_client = self.k56_client;
        if modem.v92_negotiated() && modem.role == Role::Call {
            modem.allow_hold();
        }
        // The digital modem's tone B comes back at the power it had the
        // first time (8.2/V.90), so what the first time heard stands, and
        // anything much quieter is something else.
        modem.tone_b_level = self.tone_b_level;
        if let Some(level) = self.tone_b_level {
            modem.presence.floor = level * TONE_B_FLOOR;
        }
        modem
    }

    /// The call modem sent no S after this end's TRN and J: it did not train
    /// on them at the symbol rate INFO1a chose. The probe reads the line the
    /// same way each time, so the retrain would choose the same rate and fail
    /// the same way (2026-12-22, a U.S. caller: 3429 three times, then hung
    /// up; the same line took 3200). Once can be a lost INFO1a, which says
    /// nothing about the rate; after twice INFO1a chooses among the rest.
    pub fn training_unanswered(&mut self) {
        if let (Role::Answer, Some(info1a)) = (self.role, self.info1a) {
            let count = &mut self.unanswered[info1a.answer_to_call.index() as usize];
            *count = count.saturating_add(1);
        }
    }

    /// The answer modem's time from this end's tone B starting to its tone A
    /// reversal, as the line delays left it: its reversal's arrival less tone
    /// B's start less the round trip. For diagnosis only: the U.S. Robotics
    /// Sportster's reads 0.099 s in this end's clock (0.087-0.090 s on the line).
    pub fn far_turn(&self) -> Option<f64> {
        let (first, from, rt) = (self.first_reversal_at?, self.tone_b_from?, self.round_trip?);
        Some((first as f64 - from as f64 - rt as f64) / self.fs)
    }

    /// Ask for V.34 in INFO1a from now on, even of a V.90 digital modem
    /// (9.2.2.1.9 leaves the choice to the analogue modem).
    pub fn decline_pcm(&mut self) {
        self.pcm_declined = true;
    }

    /// K56flex's trainings came to nothing: V.34's INFO1a from here on, which
    /// a K56flex client goes on with V.34 after (the facts, "Phase 2").
    pub fn decline_k56(&mut self) {
        self.k56_declined = true;
    }

    /// This end's INFO0 as it goes out: INFO0d from a digital modem.
    fn info0_bits(&self) -> Vec<bool> {
        match self.pcm {
            Some(Pcm::Digital(d)) if self.v92 => crate::v92::DigitalCapabilities {
                legacy: Info0d { v34:self.ours, ..d }, v92:true, short_phase2:true
            }.to_bits(),
            Some(Pcm::Digital(d)) => Info0d { v34: self.ours, ..d }.to_bits(),
            _ => self.ours.to_bits(),
        }
    }

    /// V.90's part, if this is V.90's phase 2.
    pub fn pcm(&self) -> Option<Pcm> {
        self.pcm
    }

    pub fn v92_negotiated(&self)->bool { self.v92 && self.far.is_some_and(|f| f.clock & 1 != 0) }
    pub fn short_phase2(&self)->bool {self.short_phase2}

    /// The far end's INFO0d, if it sent one: a V.90 digital modem.
    pub fn far_info0d(&self) -> Option<Info0d> {
        self.far_info0d
    }

    /// Offer PCM upstream in INFO1d no more: a start-up with it failed.
    pub fn decline_pcm_upstream(&mut self) {
        self.pcm_upstream_offer = false;
    }

    /// Whether this phase 2 offers PCM upstream.
    pub fn offers_pcm_upstream(&self) -> bool {
        self.pcm_upstream_offer
    }

    /// The INFO1a that took the PCM upstream offer (V.92 Table 18).
    pub fn pcm_upstream_request(&self) -> Option<crate::v92::PcmUpstreamRequest> {
        self.pcm_upstream
    }

    /// The INFO1a asking for V.90, if one went or came.
    pub fn info1a_pcm(&self) -> Option<Info1aPcm> {
        self.info1a_pcm
    }

    /// V.90's analogue modem: the amplitude the digital modem's tone B
    /// arrived at in the call's first phase 2, on the line's own scale, once
    /// its reversal has been heard. A retrain's tone B comes at the same, and
    /// the analogue modem takes nothing much quieter for one in a retrain's
    /// phase 2, in phases 3 and 4, or in data mode (see [`TONE_B_FLOOR`]).
    pub fn tone_b_level(&self) -> Option<f64> {
        self.tone_b_level
    }

    /// The fastest V.34 the far end's line probe says this end could
    /// receive, in bit/s: what a V.90 analogue modem gives up by choosing
    /// V.90. None before the probe has been read.
    pub fn v34_receive_rate(&self) -> Option<u32> {
        let (reading, far) = (self.reading.as_ref()?, self.far?);
        let wide = far.constellation_1664 && self.ours.constellation_1664;
        SymbolRate::ALL.iter().map(|&r| u32::from(reading.probed(r, &far, wide).max_rate) * 2400).max()
    }

    /// Phase 2 as a retrain (11.5): the capabilities were settled the first
    /// time and are not exchanged again, so INFO0 is skipped and this end goes
    /// straight to its tone and the reversal handshake. `far` is what the far
    /// end's INFO0 said the first time round, kept so INFO1 has it.
    ///
    /// 11.5.1.2 has the responding call modem "transmit Tone B ... and proceed
    /// in accordance with 11.2.1.1.3", which is the reversal this end waits for
    /// in [`Stage::CallFirstReversal`]. 11.5.2.2 has the responding answer
    /// modem "transmit Tone A and proceed in accordance with 11.2.1.2.3", which
    /// is [`Stage::AnswerAwaitTone`]. An end initiating (11.5.1.1, 11.5.2.1)
    /// starts its tone first and waits for the far end's; from the reversal on
    /// the two are the same, so both enter the same way.
    pub fn retrain(role: Role, fs: f64, far: Info0) -> Self {
        let mut modem = Self::blank(role, fs);
        modem.far = Some(far);
        modem.far_info0_count = 1;
        modem.ours.acknowledge = true;
        // Silence first, then the tone. Going straight from data or L2 into
        // the tone left a far end one retrain handled late and another it
        // began itself.
        modem.speaking = Speaking::Silent;
        modem.tone_at = Some(modem.ms(RETRAIN_SILENCE));
        // The step from data or a renegotiation tone into this one is not a
        // reversal, however it reads.
        modem.ignore_reversals_until = modem.ms(RETRAIN_SILENCE + 0.050);
        modem.stage = match role {
            Role::Call => Stage::CallFirstReversal,
            Role::Answer => Stage::AnswerAwaitTone,
        };
        modem
    }

    /// What this end says it can do.
    ///
    /// Everything V.34 has, since everything V.34 has is what is being
    /// built: phase 2 asks for the far end's honest projections, and a modem
    /// that said less would only be told less.
    fn capabilities() -> Info0 {
        Info0 {
            rate_2743: true,
            rate_2800: true,
            rate_3429: true,
            low_carrier_3000: true,
            high_carrier_3000: true,
            low_carrier_3200: true,
            high_carrier_3200: true,
            transmit_3429: true,
            // The call modem's INFO1c says how much this transmitter is to be
            // reduced, and `Settings::new` hands that to `qam::Transmitter`,
            // so this end can go below the nominal power level.
            can_reduce_power: true,
            asymmetry: 5,
            cme: false,
            constellation_1664: true,
            clock: 0,
            acknowledge: false,
        }
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn phase(&self) -> &'static str {
        match self.status {
            Status::Failed(_) => "V.34 phase 2 failed",
            _ => self.stage.name(),
        }
    }

    /// The far end's INFO0, once it has arrived.
    pub fn far_capabilities(&self) -> Option<Info0> {
        self.far
    }

    /// The round trip, in seconds, once it has been measured.
    pub fn round_trip(&self) -> Option<f64> {
        self.round_trip.map(|n| n as f64 / self.fs)
    }

    /// What this end made of the far end's L2.
    pub fn reading(&self) -> Option<&Reading> {
        self.reading.as_ref()
    }

    /// How many times a timeout of 11.2.2 was taken instead of the signal
    /// it was waiting for. Phase 2 survives them, and a clean line should
    /// need none.
    pub fn recoveries(&self) -> u32 {
        self.recoveries
    }

    pub fn info1c(&self) -> Option<Info1c> {
        self.info1c
    }

    pub fn info1a(&self) -> Option<Info1a> {
        self.info1a
    }

    /// Preserve the receive filter across the V.8 handover. Only initial
    /// capability messages are accepted here; transmit and ranging clocks
    /// must start at the actual phase-2 boundary.
    pub fn prime_initial_receiver(&mut self, history: impl IntoIterator<Item = f64>) {
        if self.now != 0 { return; }
        let mut initial = None;
        for line in history {
            if let Some(info @ (Info::Info0(_) | Info::Info0d(_))) = self.rx.feed(line) {
                initial = Some(info);
            }
        }
        // Historical repeats must not enqueue additional transmissions.
        if let Some(info) = initial { self.heard(info); }
    }

    fn ms(&self, seconds: f64) -> u64 {
        (seconds * self.fs).round() as u64
    }

    fn enter(&mut self, stage: Stage) {
        self.stage = stage;
        self.since = self.now;
        self.deadline = None;
    }

    fn fail(&mut self, why: &'static str) {
        eprintln!("phase-2 failure: {why}; stage={:?}, role={:?}, pcm={:?}, elapsed={:.3}s, stage_elapsed={:.3}s",
            self.stage, self.role, self.pcm, self.now as f64 / self.fs,
            self.now.saturating_sub(self.since) as f64 / self.fs);
        self.status = Status::Failed(why);
        self.stage = Stage::Finished;
        self.tx.stop();
        self.speaking = Speaking::Silent;
    }

    /// Stop here, the way [`Self::fail`] does, for a lapse that 11.2.2 has
    /// answered with a retrain rather than the end of the call.
    fn fail_for_a_retrain(&mut self, why: &'static str) {
        self.fail(why);
        self.retrain_instead = true;
    }

    /// Whether the failure is one the recommendation recovers from by
    /// retraining (11.5.1.1, 11.5.2.1). What that retrain is belongs to
    /// whatever owns this: phase 2 knows only that it has lost its place.
    pub fn asks_for_retrain(&self) -> bool {
        self.retrain_instead
    }

    /// V.92 9.10: listen for MH sequences in this retrain and answer them.
    /// "If an MH sequence is received, the appropriate MH sequence shall be
    /// sent in response" -- every V.92 modem must, whether or not it ever asks
    /// for a hold itself. This end grants MHreq (MHack with T1).
    pub fn allow_hold(&mut self) {
        self.hold = Some(Box::new(HoldState {
            rx: dpsk::Receiver::hold_sequences(self.role.far(), self.fs),
            t1: crate::v92::HoldTimeout::granted(),
            answering: None,
            last_heard: 0,
            began: 0,
        }));
    }

    /// What a modem-on-hold exchange settled, once it has.
    pub fn held(&self) -> Option<crate::v92::Held> {
        self.held
    }

    /// The MH sequence being sent in answer, while one is.
    pub fn hold_answer(&self) -> Option<crate::v92::HoldMessage> {
        self.hold.as_ref()?.answering?.1
    }

    /// Whether a modem-on-hold exchange has this phase 2 (from the first
    /// initiating MH sequence to the end of the answer).
    pub fn holding(&self) -> bool {
        self.hold.as_ref().is_some_and(|h| h.answering.is_some()) || self.held.is_some()
    }

    fn hold_heard(&mut self, message: crate::v92::HoldMessage) {
        use crate::v92::HoldMessage as M;
        let now = self.now;
        let Some(hold) = self.hold.as_mut() else { return };
        let response = match message {
            M::Request => Some(M::Acknowledge(hold.t1)),
            M::Clear(_) => Some(M::ClearAcknowledge),
            M::FastReconnect => None,
            // Answers to sequences this end never sends.
            M::Acknowledge(_) | M::Deny | M::ClearAcknowledge => return,
        };
        let same = |a: M, b: M| std::mem::discriminant(&a) == std::mem::discriminant(&b);
        match hold.answering {
            Some((initiator, _)) if same(initiator, message) => {}
            // A different initiating sequence: answer that one from the next
            // sequence boundary on (9.10.1: nothing is cut short).
            Some(_) => hold.answering = Some((message, response)),
            None => {
                // A retrain's tones until now. An MH sequence "may be
                // impossible to tell apart from the start of a retrain"
                // (9.10.1.1); a validated one says which this is.
                hold.answering = Some((message, response));
                hold.began = now;
                self.reverse_at = None;
                self.silence_at = None;
                self.probe_at = None;
                self.tone_at = None;
                self.deadline = None;
                self.tx.stop();
                self.speaking = Speaking::Carrier;
            }
        }
        if let Some(hold) = self.hold.as_mut() {
            hold.last_heard = now;
        }
    }

    /// One sample of answering an MH sequence. A sequence once begun is
    /// completed (9.10.1); the answer goes on until the initiating sequence
    /// has not been heard for 200 ms (9.10.1.2).
    fn hold_step(&mut self) {
        use crate::v92::{Held, HoldMessage as M};
        let Some(hold) = self.hold.as_ref() else { return };
        let Some((initiator, response)) = hold.answering else { return };
        if self.tx.pending() > 0 {
            return;
        }
        if self.now - hold.began > self.ms(HOLD_EXCHANGE_LIMIT) {
            self.fail("V.92 modem-on-hold exchange went on too long");
            return;
        }
        let absent = self.now - hold.last_heard >= self.ms(0.200);
        match response {
            Some(answer) if !absent => {
                let bits = answer.to_bits().expect("this end's own MH sequences are valid");
                self.tx.send(&bits);
            }
            _ => {
                self.held = Some(match initiator {
                    M::Request => Held::OnHold { seconds: hold.t1.seconds() },
                    M::FastReconnect => Held::FastReconnect,
                    _ => Held::ClearedDown,
                });
                self.tx.stop();
                self.speaking = Speaking::Silent;
                self.stage = Stage::Finished;
            }
        }
    }

    /// Carry phase 2 one sample further: hear `line`, and say what goes on it.
    pub fn step(&mut self, line: f64) -> f64 {
        self.now += 1;
        let info = self.rx.feed(line);
        self.presence.feed(line);
        // V.90 9.2.1.1.1: the digital modem listens through V.8's handover
        // silence, but its transmitter stays quiet until it is over.
        if self.now <= self.silent_until {
            return 0.0;
        }
        // A probing signal -- the far end's, or the echo of this end's own --
        // leaves the reversal detector sure the tone after it is far off
        // frequency, and it refuses that tone's reversal. Tone A reverses 50 ms
        // after the far end's L2 ends (11.2.1.2.6), so the detector starts
        // again for as long as probing is what it hears.
        if self.presence.probing() {
            self.reversals.restart();
        }
        let reversed = self.reversals.feed(line) && self.now >= self.ignore_reversals_until;
        // Where the reversal was on the line, as against where it was noticed.
        let reversal = reversed.then(|| self.now.saturating_sub(u64::from(self.reversals.latency())));
        if (self.read_from..self.read_until).contains(&self.now) {
            self.analyzer.feed(line);
        }

        if self.held.is_none() && self.status == Status::Running
            && let Some(hold) = self.hold.as_mut()
            && (hold.answering.is_some() || matches!(self.stage, Stage::CallFirstReversal | Stage::CallRanging))
        {
            if let Some(message) = hold.rx.feed_hold(line) {
                self.hold_heard(message);
            }
            if self.hold.as_ref().is_some_and(|h| h.answering.is_some()) {
                self.hold_step();
                return self.speak();
            }
        }
        if self.held.is_some() {
            return 0.0;
        }
        if self.status == Status::Running {
            if self.now > self.ms(GIVE_UP) {
                self.fail("phase 2 went on for twenty seconds");
            } else {
                self.timers();
                if let Some(info) = info {
                    self.heard(info);
                }
                if let Some(at) = reversal {
                    self.reversal(at);
                }
                self.stage_step();
            }
        }
        self.speak()
    }

    /// Everything scheduled for this sample.
    fn timers(&mut self) {
        if self.tone_at == Some(self.now) {
            self.tone_at = None;
            self.start_tone();
            // A retrain's phase 2 has no INFO0: its tone B starts here.
            if self.stage == Stage::CallFirstReversal {
                self.tone_b_from = Some(self.now);
            }
            // The stage's own clock -- tone A's 50 ms before its reversal --
            // starts with the tone.
            self.since = self.now;
        }
        if self.reverse_at == Some(self.now) {
            self.reverse_at = None;
            self.tx.reverse();
            self.reversed_at = Some(self.now);
            self.silence_at = Some(self.now + self.ms(AFTER_REVERSAL));
        }
        if self.silence_at == Some(self.now) {
            self.silence_at = None;
            self.tx.stop();
            self.speaking = Speaking::Silent;
            if let Some(at) = self.probe_at.take() {
                // The tone's ten milliseconds are up and L1 follows at once.
                debug_assert!(at <= self.now + 1);
                self.speaking = Speaking::Probe { l1_until: self.now + self.ms(probe::L1_SECONDS) };
            }
        }
    }

    fn speak(&mut self) -> f64 {
        match self.speaking {
            Speaking::Silent => 0.0,
            Speaking::Carrier => self.tx.next_sample(),
            Speaking::Probe { l1_until } => self.probe.next_sample(self.now < l1_until),
        }
    }

    fn start_tone(&mut self) {
        self.tx.send(&[]);
        self.speaking = Speaking::Carrier;
    }

    fn heard(&mut self, info: Info) {
        match (self.role, info) {
            // A V.90 digital modem's INFO0 carries INFO0a's bits, and is heard
            // as one -- by a V.34 modem too, which has no use for the rest.
            (_, Info::Info0d(far)) => {
                self.far_info0d = Some(far);
                self.heard(Info::Info0(far.v34));
            }
            (_, Info::Info0(far)) => {
                self.far = Some(far);
                self.far_info0_count += 1;
                // Its tail is fill bits, which are reversals.
                self.ignore_reversals_until = self.now + self.ms(0.040);
                // "The call modem shall set bit 28 of sequence INFO0c to 1
                // after correctly receiving INFO0a", and the answer modem the
                // same of INFO0a.
                self.ours.acknowledge = true;
                if self.far_info0_count > 1 && matches!(self.stage, Stage::CallInfo0 | Stage::AnswerInfo0 | Stage::QuickTone) {
                    // 11.2.2.1.1 and 11.2.2.2.1: the far end is repeating its
                    // INFO0, so it did not get ours. Once more, now saying
                    // that its own arrived. "Repeatedly" (9.2.1.2.1/V.90) is
                    // back to back, so one waits behind the one going out and
                    // no more: INFO0d is longer than INFO0a, and one for each
                    // heard would still be going long after bit 28 said that
                    // it had arrived. Once it says so, "complete sending the
                    // current INFO0d sequence, and then transmit Tone B".
                    let bits = self.info0_bits();
                    if far.acknowledge {
                        self.tx.finish_current(bits.len());
                    } else if self.tx.pending() < bits.len() {
                        self.tx.send(&bits);
                    }
                    if self.stage==Stage::QuickTone { self.enter(Stage::CallInfo0); }
                } else if self.far_info0_count > 1
                    && !far.acknowledge
                    && matches!(self.stage, Stage::CallFirstReversal | Stage::CallRanging | Stage::CallReadProbe | Stage::CallAwaitTone)
                {
                    // The same, heard after this end went on to the
                    // reversals: the INFO0c went unheard, and what looked
                    // like tone A's reversal was the repeat's start (or its
                    // DPSK, read as the reversals of ranging). Send it
                    // again and begin the reversals over, or the answer modem
                    // repeats INFO0a until the twenty seconds run out.
                    self.recoveries += 1;
                    self.round_trip = None;
                    self.reading = None;
                    self.first_reversal_at = None;
                    self.reversed_at = None;
                    self.reverse_at = None;
                    self.silence_at = None;
                    self.probe_at = None;
                    self.tone_at = None;
                    self.deadline = None;
                    self.reversals.restart();
                    let bits = self.info0_bits();
                    self.tx.send(&bits);
                    self.speaking = Speaking::Carrier;
                    self.enter(Stage::CallInfo0);
                }
            }
            // An x2 client's marker, in place of its L2: this end goes quiet
            // and phase 2 is over. Its first index has to be the PCM
            // direction's; anything else, or too late, is not x2's, and the
            // wait for tone B goes on. The marker is on the call modem's
            // carrier, where tone B is, so the stages that follow hearing
            // tone B may already have begun when its CRC comes in.
            (Role::Answer, Info::X2Marker(marker))
                if matches!(
                    self.stage,
                    Stage::AnswerSendProbe | Stage::AnswerProbeReversal | Stage::AnswerReadProbe | Stage::AnswerAwaitTone
                ) =>
            {
                if marker.is_x2() && marker.symbol_rate().is_some() && self.x2_until.is_some_and(|t| self.now <= t) {
                    self.x2_marker = Some(marker);
                    self.tx.stop();
                    self.speaking = Speaking::Silent;
                    self.status = Status::Done;
                    self.enter(Stage::Finished);
                }
            }
            (Role::Answer, Info::Info1c(info1c)) if self.stage == Stage::AnswerInfo1 => {
                self.info1c = Some(info1c);
                // An analogue modem that heard an INFO0d asks for V.90
                // (9.2.2.1.9); anything else is V.34's INFO1a.
                let bits = match (self.pcm, self.far_info0d) {
                    (Some(Pcm::Analogue), Some(far)) if !self.pcm_declined => {
                        let bits = self.settle_pcm(&info1c, &far).to_bits();
                        self.info1a_pcm = Info1aPcm::from_bits(&bits);
                        bits
                    }
                    _ if self.k56 && !self.k56_declined && info1c.frequency_offset.is_some_and(|f| (f - K56_OFFSET).abs() < 0.001) => {
                        let mut info1a = self.settle(&info1c);
                        if info1c.probed[SymbolRate::S3200.index() as usize].max_rate > 0 {
                            info1a.call_to_answer = SymbolRate::S3200;
                            let far = self.far.unwrap_or_default();
                            if let Some(reading) = self.reading.as_ref() {
                                info1a.probed = reading.probed(SymbolRate::S3200, &far, false);
                            }
                        }
                        info1a.frequency_offset = Some(K56_OFFSET);
                        let bits = info1a.to_bits();
                        self.info1a = Info1a::from_bits(&bits);
                        self.k56_flagged = true;
                        bits
                    }
                    _ => {
                        let mut info1a = self.settle(&info1c);
                        if self.k56 {
                            // A field of 1 or 9 says K56flex to the client
                            // (bits 0 and 1 of it "01"); a measured offset
                            // that happens to look so goes one step over.
                            info1a.frequency_offset = info1a.frequency_offset.map(|f| {
                                let steps = (f / 0.02).round() as i32;
                                if steps & 3 == 1 { f + 0.02 } else { f }
                            });
                        }
                        let bits = info1a.to_bits();
                        // Kept as it went, which is to the field's own
                        // resolution.
                        self.info1a = Info1a::from_bits(&bits);
                        bits
                    }
                };
                // Straight on from tone A, as one group with it.
                self.tx.send(&bits);
                self.tx.silence();
                self.speaking = Speaking::Carrier;
            }
            (Role::Call, Info::Info1a(info1a)) if matches!(self.stage, Stage::CallInfo1 | Stage::CallInfoRecovery) => {
                self.info1a = Some(info1a);
                self.status = Status::Done;
                self.enter(Stage::Finished);
            }
            // 9.2.1.1.8: "the digital modem shall proceed to Phase 3 of the
            // start-up procedure if bits 37:39 of INFO1a indicate the integer
            // 6". A V.34 modem never gets one, since it never sent INFO0d.
            (Role::Call, Info::Info1aPcm(asked)) if matches!(self.stage, Stage::CallInfo1 | Stage::CallInfoRecovery) && self.pcm.is_some() => {
                self.info1a_pcm = Some(asked);
                self.status = Status::Done;
                self.enter(Stage::Finished);
            }
            // Table 18: the analogue modem took INFO1d's PCM upstream offer
            // (V.92 9.2.1.1.8 with bits 37:39 of 6 both ways).
            (Role::Call, Info::Info1aPcmUpstream(request)) if matches!(self.stage, Stage::CallInfo1 | Stage::CallInfoRecovery) && self.pcm_upstream_offer => {
                self.pcm_upstream = Some(request);
                self.status = Status::Done;
                self.enter(Stage::Finished);
            }
            // V.92 9.4.1.1.5: in short Phase 2, INFO1a laid out as Table 18
            // sends the digital modem to the PCM upstream Phase 3 (9.5.1).
            // Short Phase 2 probes nothing, so INFO1c is a blank report; the
            // round trip is RTDEd from the single ranging (9.4.1.1.4).
            (Role::Call,Info::Info1aPcmUpstream(request)) if self.stage==Stage::QuickInfo1 && self.pcm_upstream_offer => {
                self.info1c=Some(Info1c::default());
                self.pcm_upstream=Some(request);
                self.status=Status::Done; self.enter(Stage::Finished);
            }
            // Table 18: PCM upstream, which this end does not offer. Short
            // Phase 2 had no INFO1d to say so; full Phase 2's INFO1d bit 70
            // does, so go there now rather than at the ranging deadline.
            (Role::Call,Info::Info1aPcmUpstream(_)) if matches!(self.stage, Stage::QuickRanging|Stage::QuickInfo1) => {
                self.leave_short_phase2();
            }
            (Role::Call,Info::Info1aShortQam(request)) if self.stage==Stage::QuickInfo1 => {
                let mut report=Info1c::default();
                report.probed[request.legacy.upstream.index() as usize].high_carrier=request.high_carrier;
                report.frequency_offset=request.legacy.frequency_offset;
                self.info1c=Some(report);
                self.info1a_pcm=Some(request.legacy);
                self.status=Status::Done; self.enter(Stage::Finished);
            }
            _ => {}
        }
    }

    fn reversal(&mut self, at: u64) {
        match self.stage {
            Stage::QuickRanging if self.reversed_at.is_some_and(|ours| at>ours) => {
                self.round_trip=Some((at-self.reversed_at.unwrap()).saturating_sub(self.ms(TURN)));
                self.enter(Stage::QuickInfo1);
                self.deadline=self.reversed_at.map(|at| at+self.ms(2.5));
            }
            // 11.2.1.1.3: the answer modem's first reversal, answered 40 ms
            // later.
            Stage::CallFirstReversal => {
                self.first_reversal_at = Some(at);
                self.reverse_at = Some((at + self.ms(TURN)).max(self.now + 1));
                self.enter(Stage::CallRanging);
                self.deadline = Some(at + self.ms(REVERSAL_WAIT));
            }
            // 11.2.1.1.4: its second, and the round trip.
            Stage::CallRanging if self.reversed_at.is_some_and(|ours| at > ours) => {
                let ours = self.reversed_at.expect("checked");
                self.round_trip = Some((at - ours).saturating_sub(self.ms(TURN)));
                // L1 begins 10 ms after that reversal and runs 160 ms, and L2
                // is read for L2_READ after it.
                let l2 = at + self.ms(AFTER_REVERSAL + probe::L1_SECONDS);
                self.read_from = l2 + self.ms(L2_SETTLE);
                self.read_until = l2 + self.ms(L2_READ);
                self.analyzer.reset();
                self.enter(Stage::CallReadProbe);
            }
            // 11.2.1.1.6: the answer modem's reversal after its L2, answered
            // 40 ms later with tone B's, then L1 and L2.
            Stage::CallAwaitTone if self.presence.held > 0 || self.now - self.since > self.ms(0.1) => {
                self.reverse_at = Some((at + self.ms(TURN)).max(self.now + 1));
                self.probe_at = self.reverse_at.map(|r| r + self.ms(AFTER_REVERSAL));
                self.enter(Stage::CallSendProbe);
            }
            // 11.2.1.2.4: the call modem's answer to ours, and the round trip.
            Stage::AnswerRanging if self.reversed_at.is_some_and(|ours| at > ours) => {
                let ours = self.reversed_at.expect("checked");
                self.round_trip = Some((at - ours).saturating_sub(self.ms(TURN)));
                // 9.2.2.1.4: and how loud a V.90 digital modem's tone B was
                // before it reversed, steady since this end's own reversal:
                // the level a retrain's tone B will come at.
                if self.pcm == Some(Pcm::Analogue) && self.far_info0d.is_some() && self.tone_b_level.is_none() {
                    self.tone_b_level = Some(self.presence.peak);
                }
                // 11.2.1.2.5: tone A's reversal 40 ms on, then L1 and L2.
                self.reverse_at = Some((at + self.ms(TURN)).max(self.now + 1));
                self.probe_at = self.reverse_at.map(|r| r + self.ms(AFTER_REVERSAL));
                self.enter(Stage::AnswerSendProbe);
            }
            // 11.2.1.2.7: the call modem's reversal before its L1 and L2.
            Stage::AnswerProbeReversal => {
                let l2 = at + self.ms(AFTER_REVERSAL + probe::L1_SECONDS);
                self.read_from = l2 + self.ms(L2_SETTLE);
                self.read_until = l2 + self.ms(L2_READ);
                self.analyzer.reset();
                self.enter(Stage::AnswerReadProbe);
            }
            _ => {}
        }
    }

    /// Short Phase 2 has failed or asked for what this end cannot do: go on
    /// with full Phase 2 from the first reversal (9.4 error recovery).
    fn leave_short_phase2(&mut self) {
        let now = self.now;
        self.short_phase2=false;
        self.recoveries+=1; self.rx.set_short_qam(false);
        self.reverse_at=None; self.silence_at=None; self.reversed_at=None;
        self.reversals.restart();
        self.ignore_reversals_until=now+self.ms(0.050);
        self.start_tone(); self.enter(Stage::CallFirstReversal);
    }

    fn rtd(&self) -> u64 {
        self.round_trip.unwrap_or(0)
    }

    fn stage_step(&mut self) {
        let now = self.now;
        match self.stage {
            Stage::CallInfo0 => {
                if self.tx.pending() > 0 {
                    self.tone_b_from = None;
                } else if self.tone_b_from.is_none() {
                    self.tone_b_from = Some(now);
                }
                // 11.2.1.1.2: INFO0a received, and INFO0c gone, so on to the
                // reversals.
                if self.far.is_some() && self.tx.pending() == 0 {
                    if self.v92 && self.far.is_some_and(|f| f.clock & 3==3) {
                        self.short_phase2=true;
                        self.rx.set_short_qam(true);
                        self.enter(Stage::QuickTone);
                    } else {self.enter(Stage::CallFirstReversal);}
                } else if self.far.is_none() && self.tx.pending() == 0
                    && self.presence.stood(self.ms(INFO0_TONE_B))
                {
                    // 9.2.1.2.1/V.90 (11.2.2.1.1 is V.34's): "If ... the
                    // digital modem detects Tone A before receiving INFO0a
                    // ... the digital modem shall repeatedly send INFO0d".
                    // Bit 28 is still 0, and the far end answers with INFO0a.
                    self.recoveries += 1;
                    let bits = self.info0_bits();
                    self.tx.send(&bits);
                }
            }
            Stage::QuickTone => {
                if self.tx.pending()==0 && self.presence.held>=self.ms(TONE_HELD)
                    && now-self.since>=self.ms(0.050) {
                    self.reverse_at=Some(now+1);
                    self.enter(Stage::QuickRanging);
                    self.deadline=Some(now+1+self.ms(2.5));
                }
            }
            Stage::QuickRanging|Stage::QuickInfo1 => {
                if self.deadline.is_some_and(|deadline| now>deadline) {
                    self.leave_short_phase2();
                }
            }
            Stage::CallFirstReversal => {
                // 11.2.2.1.2: tone B until the reversal comes, however long.
                //
                // Silent here means 11.2.2.1.3 sent us back, and that clause
                // says how to come back from it: "the call modem shall
                // transmit silence and condition its receiver to detect Tone
                // A. After detecting Tone A, the call modem shall transmit
                // Tone B." Without the second half of that sentence this end
                // says nothing for the rest of phase 2, while the answer modem
                // waits in 11.2.1.2.3 for the tone B that would start it.
                //
                // Not while a tone is already due: a retrain opens with a
                // deliberate silence before its own tone (11.5.1.2), and tone
                // A is on the line all through it.
                if matches!(self.speaking, Speaking::Silent)
                    && self.tone_at.is_none()
                    && self.presence.held >= self.ms(TONE_HELD)
                {
                    self.start_tone();
                }
            }
            Stage::CallRanging => {
                if self.deadline.is_some_and(|d| now > d) {
                    // 11.2.2.1.3: silence, and tone B again once tone A is
                    // heard, back to waiting for its reversal.
                    self.recoveries += 1;
                    self.first_reversal_at = None;
                    self.reversed_at = None;
                    self.enter(Stage::CallFirstReversal);
                }
            }
            Stage::CallReadProbe => {
                if now >= self.read_until {
                    self.reading = self.analyzer.reading();
                    // 11.2.1.1.5: "The call modem shall then transmit Tone B".
                    self.start_tone();
                    self.enter(Stage::CallAwaitTone);
                    self.deadline = Some(now + self.ms(0.900) + self.rtd());
                    self.ignore_reversals_until = now + self.ms(0.050);
                }
            }
            Stage::CallAwaitTone => {
                if self.deadline.is_some_and(|d| now > d) && self.reverse_at.is_none() {
                    // 11.2.2.1.4: no reversal, so wait 40 ms and go on as
                    // though there had been one.
                    self.recoveries += 1;
                    self.reverse_at = Some(now + self.ms(TURN));
                    self.probe_at = self.reverse_at.map(|r| r + self.ms(AFTER_REVERSAL));
                    self.enter(Stage::CallSendProbe);
                }
            }
            Stage::CallSendProbe => {
                let Speaking::Probe { l1_until } = self.speaking else { return };
                if self.deadline.is_none() {
                    // Measured from the beginning of L2.
                    self.deadline = Some(l1_until + self.ms(0.650 + TONE_AFTER_PROBE_SLACK) + self.rtd());
                }
                // 11.2.1.1.7: tone A, heard over the echo of L2, and INFO1c.
                if now > l1_until && self.presence.held >= self.ms(TONE_HELD) {
                    let reading = self.reading.clone();
                    let far = self.far.unwrap_or_default();
                    let wide = far.constellation_1664 && self.ours.constellation_1664;
                    let mut probed = [Probed::default(); 6];
                    if let Some(reading) = reading.as_ref() {
                        for (slot, rate) in probed.iter_mut().zip(SymbolRate::ALL) {
                            *slot = reading.probed(rate, &far, wide);
                        }
                    }
                    if matches!(self.pcm, Some(Pcm::Digital(_))) {
                        high_carrier_upstream(&mut probed);
                    }
                    let mut info1c = Info1c {
                        min_power_reduction: 0,
                        additional_power_reduction: 0,
                        md_length: 0,
                        probed,
                        frequency_offset: reading.and_then(|r| r.frequency_offset),
                    };
                    // A K56flex client's word that it takes K56flex (the
                    // facts' "Phase 2"): frequency offset field 1.
                    if self.k56_client {
                        info1c.frequency_offset = Some(K56_OFFSET);
                    }
                    let bits = if self.v92 && self.far.is_some_and(|f| f.clock & 1 != 0) {
                        crate::v92::DigitalProbe {legacy:info1c,pcm_upstream:self.pcm_upstream_offer}.to_bits()
                    } else {info1c.to_bits()};
                    self.info1c = Info1c::from_bits(&bits);
                    self.speaking = Speaking::Carrier;
                    self.tx.stop();
                    self.tx.send(&bits);
                    // 11.2.1.1.8: "After sending INFO1c, the call modem shall
                    // transmit silence".
                    self.tx.silence();
                    self.enter(Stage::CallInfo1);
                } else if self.deadline.is_some_and(|d| now > d) {
                    // 11.2.2.1.5: "the call modem shall initiate a retrain".
                    self.fail_for_a_retrain("no tone A after this end's probing");
                }
            }
            Stage::CallInfo1 => {
                if self.deadline.is_none() && self.tx.pending() == 0 {
                    // 11.2.2.1.6: INFO1a within 700 ms and a round trip.
                    self.deadline = Some(now + self.ms(0.700) + self.rtd() + self.ms(0.3));
                }
                if self.deadline.is_some_and(|d| now > d) {
                    // 11.2.2.1.6: first listen for the peer's recovery signal.
                    // It may already be training after sending a lost INFO1a.
                    self.enter(Stage::CallInfoRecovery);
                    self.recovery_tone_held = 0;
                    self.deadline = Some(now + self.ms(4.5) + self.rtd());
                }
            }
            Stage::CallInfoRecovery => {
                // The probing detector deliberately admits a quiet tone over
                // loud L2. Recovery also sees broadband training, so require
                // a clearly isolated tone A for a full 50 ms here.
                let tone = self.presence.tone.amplitude();
                let neighbours = self.presence.below.amplitude().max(self.presence.above.amplitude());
                self.recovery_tone_held = if tone > AUDIBLE && tone > 4.0 * neighbours {
                    self.recovery_tone_held + 1
                } else { 0 };
                if self.rx.marks() {
                    if let Some(info) = self.info1c.filter(|_| self.info1_repeats < 2) {
                        self.info1_repeats += 1;
                        self.recoveries += 1;
                        self.tx.stop();
                        self.tx.send(&info.to_bits());
                        self.tx.silence();
                        self.speaking = Speaking::Carrier;
                        self.enter(Stage::CallInfo1);
                    } else {
                        self.fail_for_a_retrain("INFO1 recovery exhausted");
                    }
                } else if self.recovery_tone_held >= self.ms(0.050) {
                    self.fail_for_a_retrain("peer tone A after missing INFO1a");
                } else if self.deadline.is_some_and(|d| now > d) {
                    self.fail_for_a_retrain("no INFO1 recovery signal");
                }
            }

            Stage::AnswerInfo0 => {
                if self.far.is_some() && self.tx.pending() == 0 {
                    self.enter(Stage::AnswerAwaitTone);
                } else if self.far.is_none() && self.tx.pending() == 0
                    && self.presence.stood(self.ms(INFO0_TONE_B))
                {
                    // 11.2.2.2.1: "If ... the answer modem detects Tone B
                    // before correctly receiving INFO0c ... the modem shall
                    // repeatedly send INFO0a", back to back, and 11.2.2.1.1
                    // has the call modem answer repeated INFO0a by repeatedly
                    // sending INFO0c. A call modem sends INFO0c once; one
                    // damaged on the way (2026-12-20 call 31, an 11 ms gap in
                    // the audio) had left both ends on their tones for the
                    // twenty seconds.
                    self.recoveries += 1;
                    let bits = self.info0_bits();
                    self.tx.send(&bits);
                }
            }
            Stage::AnswerAwaitTone => {
                // 11.2.1.2.3: tone B heard, and tone A on for 50 ms. In a V.90
                // retrain the analogue modem began, what it hears first is
                // the digital modem's data, until tone A has been heard for
                // 50 ms and 70 ms of silence gone (9.5.1.2/V.90); only a tone
                // as loud as the first phase 2's tone B, or nearly, is taken
                // for tone B then.
                if self.tone_at.is_none()
                    && self.presence.stood(self.ms(TONE_HELD))
                    && now - self.since >= self.ms(TONE_A_FIRST)
                {
                    self.reverse_at = Some(now + 1);
                    self.enter(Stage::AnswerRanging);
                    self.deadline = Some(now + self.ms(REVERSAL_WAIT));
                    // The reversal is this end's, and the call modem's answer
                    // cannot be back before a round trip and 40 ms.
                    self.ignore_reversals_until = now + self.ms(TURN);
                    // Its tone from here to that answer is steady, and what
                    // it rises to is its level.
                    self.presence.peak = 0.0;
                }
            }
            Stage::AnswerRanging => {
                // The reversal just scheduled should not also stop the tone.
                if self.reversed_at.is_some() && self.silence_at.is_some() && self.probe_at.is_none() {
                    self.silence_at = None;
                }
                if self.deadline.is_some_and(|d| now > d) {
                    // 11.2.2.2.2: listen for tone B again and reverse again.
                    self.recoveries += 1;
                    self.reversed_at = None;
                    self.enter(Stage::AnswerAwaitTone);
                }
            }
            Stage::AnswerSendProbe => {
                let Speaking::Probe { l1_until } = self.speaking else { return };
                if self.x2 && self.x2_until.is_none() {
                    // The client times its marker from the L1 it hears, so
                    // the marker is back a round trip after that: on a line
                    // of a second or more (a SIP call through a carrier) a
                    // wait counted from L1 alone has closed before it lands.
                    self.x2_until = Some(l1_until + self.ms(X2_MARKER_WAIT) + self.rtd());
                }
                if self.deadline.is_none() {
                    self.deadline = Some(l1_until + self.ms(0.600 + TONE_AFTER_PROBE_SLACK) + self.rtd());
                }
                // 11.2.1.2.6: tone B over the echo of L2, then tone A for 50 ms,
                // its reversal, 10 ms more and silence.
                // A standing tone can be the remote tone from ranging. On a
                // delayed circuit it remains at the receiver while our L1 is
                // still travelling. Do not cut L2 off before its echo can
                // return (11.2.1.2.6), even if that old tone passes the gate.
                if now > l1_until + self.rtd() && self.presence.stood(self.ms(TONE_HELD)) {
                    self.tx.stop();
                    self.start_tone();
                    self.reverse_at = Some(now + self.ms(TONE_A_FIRST));
                    self.enter(Stage::AnswerProbeReversal);
                    self.ignore_reversals_until = now + self.ms(TONE_A_FIRST + AFTER_REVERSAL);
                } else if self.deadline.is_some_and(|d| now > d) {
                    // 11.2.2.2.3: tone A, and back to 11.2.1.2.3.
                    self.recoveries += 1;
                    self.tx.stop();
                    self.start_tone();
                    self.reversed_at = None;
                    self.enter(Stage::AnswerAwaitTone);
                }
            }
            Stage::AnswerProbeReversal => {
                // 11.2.1.2.7: the call modem's reversal comes a round trip
                // and 40 ms after ours. Missed, nothing here would ever move
                // on, and the far end gives up on our silence and starts
                // again; 11.2.2.2.3: tone A, and back to 11.2.1.2.3.
                if self.deadline.is_none() {
                    self.deadline = Some(now + self.ms(TONE_A_FIRST + TURN + 1.0) + self.rtd());
                }
                if self.deadline.is_some_and(|d| now > d) {
                    self.recoveries += 1;
                    self.start_tone();
                    self.reversed_at = None;
                    self.enter(Stage::AnswerAwaitTone);
                }
            }
            Stage::AnswerReadProbe => {
                if now >= self.read_until {
                    self.reading = self.analyzer.reading();
                    // 11.2.1.2.8: tone A, and listen for INFO1c.
                    self.start_tone();
                    self.enter(Stage::AnswerInfo1);
                    self.deadline = Some(now + self.ms(2.0) + 2 * self.rtd());
                }
            }
            Stage::AnswerInfo1 => {
                if self.info1a.is_some() || self.info1a_pcm.is_some() {
                    if !self.tx.is_sending() {
                        self.status = Status::Done;
                        self.enter(Stage::Finished);
                    }
                } else if self.deadline.is_some_and(|d| now > d) {
                    // 11.2.2.2.4: "initiate a retrain according to 11.5.2.1
                    // or send INFOMARKSa".
                    self.fail_for_a_retrain("no INFO1c");
                }
            }
            Stage::Finished => {}
        }
    }

    /// V.90's INFO1a (Table 10/V.90): the upstream symbol rate, and the
    /// codeword the digital modem is to train with.
    fn settle_pcm(&self, info1d: &Info1c, far: &Info0d) -> Info1aPcm {
        // "An integer between 3 and 5 ... consistent with information in
        // INFO1d": the fastest the digital modem projected, the lower symbol
        // rate on a tie; 3429 only where both ends allow it upstream.
        let allowed = |r: SymbolRate| match r {
            SymbolRate::S3000 | SymbolRate::S3200 => true,
            SymbolRate::S3429 => far.upstream_3429 && self.ours.transmit_3429,
            _ => false,
        };
        let upstream = SymbolRate::ALL
            .iter()
            .copied()
            .filter(|&r| allowed(r) && info1d.probed[r.index() as usize].max_rate > 0)
            .max_by(|a, b| {
                let rate = |r: &SymbolRate| info1d.probed[r.index() as usize].max_rate;
                rate(a).cmp(&rate(b)).then(b.index().cmp(&a.index()))
            })
            // 6.2: 3200 is the one every analogue modem has.
            .unwrap_or(SymbolRate::S3200);
        Info1aPcm {
            md_length: 0,
            uinfo: v90::training_codeword(far),
            upstream,
            frequency_offset: self.reading.as_ref().and_then(|r| r.frequency_offset),
        }
    }

    /// INFO1a: the symbol rates both ways, and what the call modem's
    /// transmitter is to use (11.2.1.2.9, Table 16).
    fn settle(&self, info1c: &Info1c) -> Info1a {
        let far = self.far.unwrap_or_default();
        let wide = far.constellation_1664 && self.ours.constellation_1664;
        // Towards the call modem: the fastest the call modem projected, the
        // lower symbol rate on a tie, since that is the one with the margin.
        let best = |rates: &[(SymbolRate, u8)]| {
            rates
                .iter()
                .copied()
                .filter(|(_, r)| *r > 0)
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.index().cmp(&a.0.index())))
        };
        let towards_call: Vec<(SymbolRate, u8)> =
            SymbolRate::ALL.iter().map(|&r| (r, info1c.probed[r.index() as usize].max_rate)).collect();
        let untried: Vec<(SymbolRate, u8)> =
            towards_call.iter().copied().filter(|(r, _)| self.unanswered[r.index() as usize] < UNANSWERED).collect();
        let answer_to_call = best(&untried).or_else(|| best(&towards_call)).map_or(SymbolRate::S2400, |b| b.0);
        // Towards this end: what this end read of the call modem's L2, within
        // the asymmetry both ends allow.
        let steps = u32::from(far.asymmetry.min(self.ours.asymmetry));
        let towards_answer: Vec<(SymbolRate, u8, Probed)> = SymbolRate::ALL
            .iter()
            .filter(|r| r.index().abs_diff(answer_to_call.index()) <= steps)
            .map(|&r| {
                let probed = self.reading.as_ref().map_or_else(Probed::default, |x| x.probed(r, &far, wide));
                (r, probed.max_rate, probed)
            })
            .collect();
        let (call_to_answer, probed) = best(&towards_answer.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>())
            .and_then(|(r, _)| towards_answer.iter().find(|x| x.0 == r).map(|x| (x.0, x.2)))
            .unwrap_or((answer_to_call, Probed::default()));
        Info1a {
            min_power_reduction: 0,
            additional_power_reduction: 0,
            md_length: 0,
            probed,
            answer_to_call,
            call_to_answer,
            frequency_offset: self.reading.as_ref().and_then(|r| r.frequency_offset),
        }
    }
}

/// What a V.90 digital modem's INFO1d asks of the analogue modem's
/// upstream carrier: the high one, at both rates V.90 allows that have two
/// (6.2: 3000 and 3200).
///
/// V.90's INFO1a has no carrier bit, so the analogue modem never says which
/// it used, and a live V.92 modem sent 3200 on the high carrier when INFO1d
/// asked for the low: the phase 3 receiver sat 91 Hz off its S and failed to
/// train, twice, and the call died. Asking for the high carrier is what that
/// modem does anyway and what one that obeys INFO1d then does too. Over a
/// G.711 line it costs nothing: 3200 on 1920 Hz spans 320 to 3520 Hz.
fn high_carrier_upstream(probed: &mut [Probed; 6]) {
    for rate in [SymbolRate::S3000, SymbolRate::S3200] {
        probed[rate.index() as usize].high_carrier = true;
    }
}

#[cfg(test)]
mod tests {
    use crate::v92::{ClearReason, Held, HoldMessage, HoldTimeout};

    /// A V.92 analogue modem in a digital modem's retrain (9.10, Figure 20):
    /// its RT (tone A) first, then `sequence` back to back for `seconds`,
    /// then silence. Returns what the digital modem's phase 2 sent back, read
    /// as MH sequences, and what it settled on.
    fn hold_exchange(sequence: HoldMessage, seconds: f64) -> (Vec<HoldMessage>, Option<Held>) {
        let fs = 8000.0;
        let mut ours = super::Modem::retrain(super::Role::Call, fs, super::Info0::default());
        ours.allow_hold();
        let mut far = super::dpsk::Transmitter::new(super::Side::Answer, fs);
        far.send(&[]);
        let mut heard = super::dpsk::Receiver::hold_sequences(super::Side::Call, fs);
        let mut replies = Vec::new();
        let bits = sequence.to_bits().unwrap();
        let (rt_end, mh_end) = ((0.3 * fs) as usize, ((0.3 + seconds) * fs) as usize);
        let mut back = 0.0;
        for n in 0..(8.0 * fs) as usize {
            if n >= rt_end && n < mh_end && far.pending() < bits.len() {
                far.send(&bits);
            }
            if n == mh_end {
                far.silence();
            }
            let line = 0.3 * far.next_sample() + 0.25 * back;
            let out = ours.step(line);
            back = 0.0;
            if let Some(m) = heard.feed_hold(out) {
                replies.push(m);
            }
            if ours.held().is_some() {
                break;
            }
        }
        (replies, ours.held())
    }

    #[test]
    fn a_hold_request_in_a_retrain_is_granted_with_mhack() {
        let (replies, held) = hold_exchange(HoldMessage::Request, 1.0);
        assert!(replies.contains(&HoldMessage::Acknowledge(HoldTimeout::Seconds(240))), "{replies:?}");
        assert!(replies.iter().all(|m| matches!(m, HoldMessage::Acknowledge(_))), "{replies:?}");
        assert_eq!(held, Some(Held::OnHold { seconds: 240.0 }));
    }

    #[test]
    fn a_cleardown_request_in_a_retrain_is_acknowledged_and_ends_the_call() {
        let (replies, held) = hold_exchange(HoldMessage::Clear(ClearReason::IncomingCall), 0.6);
        assert!(replies.contains(&HoldMessage::ClearAcknowledge), "{replies:?}");
        assert_eq!(held, Some(Held::ClearedDown));
    }

    #[test]
    fn a_fast_reconnect_request_goes_straight_back_to_phase_1() {
        let (replies, held) = hold_exchange(HoldMessage::FastReconnect, 0.6);
        assert!(replies.is_empty(), "MHfrr is answered with ANSam, not an MH sequence: {replies:?}");
        assert_eq!(held, Some(Held::FastReconnect));
    }

    #[test]
    fn a_retrain_without_hold_support_ignores_mh_sequences() {
        let fs = 8000.0;
        let mut ours = super::Modem::retrain(super::Role::Call, fs, super::Info0::default());
        let mut far = super::dpsk::Transmitter::new(super::Side::Answer, fs);
        let bits = HoldMessage::Request.to_bits().unwrap();
        for _ in 0..(2.0 * fs) as usize {
            if far.pending() < bits.len() { far.send(&bits); }
            ours.step(0.3 * far.next_sample());
        }
        assert_eq!(ours.held(), None);
    }

    #[test]
    fn initial_info_spanning_handover_is_received_without_advancing_transmit_time() {
        let fs = 8000.0;
        let mut tx = super::dpsk::Transmitter::new(super::Side::Answer, fs);
        tx.send(&super::Info0::default().to_bits());
        let line: Vec<_> = (0..1600).map(|_| 0.3 * tx.next_sample()).collect();
        let mut warm = super::Modem::v90(super::Pcm::Digital(super::Info0d::default()), fs);
        let mut cold = warm.clone();
        let pending = warm.tx.pending();
        warm.prime_initial_receiver(line[..320].iter().copied());
        assert_eq!(warm.now, 0);
        assert_eq!(warm.tx.pending(), pending);
        for &sample in &line[320..] {
            warm.step(sample);
            cold.step(sample);
        }
        assert!(warm.far.is_some(), "handover lost the first capability frame");
        assert!(cold.far.is_none(), "fixture must expose a truncated initial frame");
        let mut repeated = super::Modem::v90(super::Pcm::Digital(super::Info0d::default()), fs);
        let pending = repeated.tx.pending();
        repeated.prime_initial_receiver(line.iter().chain(line.iter()).copied());
        assert!(repeated.far.is_some());
        assert_eq!(repeated.far_info0_count, 1);
        assert_eq!(repeated.tx.pending(), pending, "historical repeats changed transmit timing");
        assert_eq!(repeated.now, 0);
    }

    use super::*;

    #[test]
    fn answer_probe_waits_for_delayed_l2_echo_despite_old_tone_b() {
        let mut m=Modem::new(Role::Answer,8000.0);
        m.stage=Stage::AnswerSendProbe;
        m.speaking=Speaking::Probe {l1_until:1280};
        m.round_trip=Some(7600);
        for n in 0..4000 {m.presence.tone.feed(0.1*(std::f64::consts::TAU*1200.0*n as f64/8000.0).cos());}
        m.presence.held=m.ms(TONE_HELD)+1;
        m.now=1800;
        m.stage_step();
        assert_eq!(m.stage,Stage::AnswerSendProbe,"old ranging tone stopped the probe early");
        m.now=8881;
        m.stage_step();
        assert_eq!(m.stage,Stage::AnswerProbeReversal);
    }

    /// 11.2.1.2.7 waits, silent, for the call modem's reversal before its
    /// L1 and L2. A live V.34 retrain missed it and sat there silent for 18 s
    /// until the twenty-second limit failed the call; it must go back to
    /// listening for tone B, sending tone A, as the stages either side do.
    #[test]
    fn a_missed_probe_reversal_goes_back_for_tone_b_instead_of_waiting_forever() {
        let mut m=Modem::new(Role::Answer,8000.0);
        m.round_trip=Some(800);
        m.enter(Stage::AnswerProbeReversal);
        m.speaking=Speaking::Silent;
        let start=m.now;
        let mut back=None;
        for t in 1..(8000*4) {
            m.now=start+t;
            m.stage_step();
            if m.stage==Stage::AnswerAwaitTone {back=Some(t);break;}
            assert_eq!(m.stage,Stage::AnswerProbeReversal);
        }
        let t=back.expect("still waiting for the reversal after 4 s");
        assert!(t > m.ms(TONE_A_FIRST + TURN) + 800, "gave up before the reversal could arrive");
        assert!(matches!(m.speaking,Speaking::Carrier),"tone A not restarted");
    }

    fn missing_info_reply() -> Modem {
        let mut m = Modem::v90(Pcm::Digital(Info0d::default()), 8000.0);
        m.tx.stop();
        m.speaking = Speaking::Silent;
        m.info1c = Some(Info1c::default());
        m.stage = Stage::CallInfo1;
        m.deadline = Some(0);
        m.round_trip = Some(5600);
        m.step(0.0);
        assert_eq!(m.stage, Stage::CallInfoRecovery);
        m
    }

    #[test]
    fn missing_info1a_waits_and_accepts_a_late_crc_valid_reply() {
        let mut m = missing_info_reply();
        for _ in 0..1600 { m.step(0.0); }
        assert_eq!(m.status(), Status::Running);
        let asked = Info1aPcm { md_length: 0, uinfo: 73,
            upstream: SymbolRate::S3200, frequency_offset: None };
        let mut peer = dpsk::Transmitter::new(Side::Answer, 8000.0);
        peer.send(&asked.to_bits()); peer.silence();
        for _ in 0..1600 { m.step(0.1 * peer.next_sample()); }
        assert_eq!(m.status(), Status::Done);
        assert_eq!(m.info1a_pcm(), Some(asked));
    }

    #[test]
    fn infomarks_resends_the_probe_report_instead_of_restarting_training() {
        let mut m = missing_info_reply();
        let mut peer = dpsk::Transmitter::new(Side::Answer, 8000.0);
        peer.send(&vec![true; 600]);
        let mut report = dpsk::Receiver::new(Side::Call, 8000.0);
        let mut received = None;
        for _ in 0..3200 {
            let input = if m.info1_repeats == 0 { 0.1 * peer.next_sample() } else { 0.0 };
            if let Some(info) = report.feed(m.step(input)) { received = Some(info); }
        }
        assert_eq!(m.info1_repeats, 1);
        assert_eq!(m.status(), Status::Running);
        assert_eq!(received, Some(Info::Info1c(Info1c::default())));
        assert!(!m.asks_for_retrain());
    }

    #[test]
    fn info_recovery_takes_a_peer_retrain_tone_but_not_broadband_training() {
        let mut m = missing_info_reply();
        let mut seed = 0x93fe0b17u32;
        for _ in 0..8000 {
            seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
            m.step((seed as f64 / u32::MAX as f64 - 0.5) * 0.2);
        }
        assert_eq!(m.status(), Status::Running);
        let mut peer = dpsk::Transmitter::new(Side::Answer, 8000.0);
        peer.send(&vec![false; 600]);
        for _ in 0..2400 { m.step(0.1 * peer.next_sample()); }
        assert_eq!(m.status(), Status::Failed("peer tone A after missing INFO1a"));
        assert!(m.asks_for_retrain());
        assert_eq!(m.info1_repeats, 0);
    }

    #[test]
    fn absent_info_recovery_is_bounded() {
        let mut m = missing_info_reply();
        for _ in 0..48000 { m.step(0.0); }
        assert_eq!(m.status(), Status::Failed("no INFO1 recovery signal"));
        assert!(m.asks_for_retrain());
    }

    #[test]
    fn v92_short_ranging_preserves_the_callers_carrier_and_recovers_missing_reply() {
        for delay in [0.020,0.150] {
            let fs=8000.0;
            let mut digital=Modem::v92_digital(Info0d::default(),fs);
            let mut analogue=dpsk::Transmitter::new(Side::Answer,fs);
            analogue.send(&Info0 {clock:3,..Info0::default()}.to_bits());
            let mut rx=dpsk::Receiver::new(Side::Call,fs);
            let mut reversal=dsp::ReversalDetector::new(1200.0,60.0,0.008,fs);
            let mut to_digital=std::collections::VecDeque::from(vec![0.0;(delay*fs) as usize]);
            let mut to_analogue=to_digital.clone();
            let request=crate::v92::ShortQamRequest {legacy:Info1aPcm {
                md_length:0,uinfo:95,upstream:SymbolRate::S3200,frequency_offset:None
            },high_carrier:false};
            let mut ignore_until=u64::MAX;
            let mut reverse_at=None; let mut info_at=None;
            for n in 0..32000u64 {
                let d_in=to_digital.pop_front().unwrap();
                let a_in=to_analogue.pop_front().unwrap();
                if matches!(rx.feed(a_in),Some(Info::Info0d(_))) {ignore_until=n+320;}
                if reversal.feed(a_in) && n>=ignore_until && reverse_at.is_none() {
                    reverse_at=Some(n.saturating_sub(u64::from(reversal.latency()))+320);
                }
                if reverse_at==Some(n) {analogue.reverse();info_at=Some(n+80);}
                if info_at==Some(n) {analogue.send(&request.to_bits());analogue.silence();}
                let d_out=digital.step(d_in);
                let a_out=analogue.next_sample();
                to_analogue.push_back(0.3*d_out); to_digital.push_back(0.3*a_out);
                if digital.status()==Status::Done {break;}
            }
            assert_eq!(digital.status(),Status::Done,"short ranging failed with {delay}s one-way delay at {}",digital.phase());
            assert_eq!(digital.info1a_pcm(),Some(request.legacy));
            assert!(!digital.info1c().unwrap().probed[SymbolRate::S3200.index() as usize].high_carrier);
            assert!((digital.round_trip().unwrap()-2.0*delay).abs()<0.025);
        }
        let mut digital=Modem::v92_digital(Info0d::default(),8000.0);
        digital.stage=Stage::QuickInfo1; digital.deadline=Some(100);
        digital.rx.set_short_qam(true);
        for _ in 0..101 {digital.step(0.0);}
        assert_eq!(digital.stage,Stage::CallFirstReversal);
        assert_eq!(digital.recoveries(),1);
        assert_eq!(digital.status(),Status::Running);
    }

    /// V.92 9.2.1.1.8 with Table 18: INFO1d offered PCM upstream, and the
    /// INFO1a that takes it ends phase 2 with the request kept. Without the
    /// offer it is not taken.
    #[test]
    fn table_18_after_an_offer_ends_phase_2_with_the_request() {
        let request = crate::v92::PcmUpstreamRequest { filter_sections: 1, total_coefficient_limit: 256,
            section_coefficient_limit: 128, md_units: 0, uinfo: 95 };
        for offer in [true, false] {
            let mut digital = Modem::v92_digital(Info0d::default(), 8000.0);
            digital.pcm_upstream_offer = offer;
            digital.stage = Stage::CallInfo1;
            digital.heard(Info::Info1aPcmUpstream(request));
            if offer {
                assert_eq!(digital.status(), Status::Done);
                assert_eq!(digital.pcm_upstream_request(), Some(request));
                assert_eq!(digital.info1a_pcm(), None);
            } else {
                assert_ne!(digital.status(), Status::Done);
                assert_eq!(digital.pcm_upstream_request(), None);
            }
        }
        // A retrain keeps the offer; a declined one stays declined.
        let mut digital = Modem::v92_digital(Info0d::default(), 8000.0);
        digital.pcm_upstream_offer = true;
        assert!(digital.again().offers_pcm_upstream());
        digital.decline_pcm_upstream();
        assert!(!digital.again().offers_pcm_upstream());
    }

    /// V.92 9.4.1.1.5 (SD-5): in short Phase 2 an INFO1a laid out as Table 18
    /// sends the digital modem to the PCM upstream Phase 3 of 9.5.1. When
    /// this end offers PCM upstream, Phase 2 ends there with the request
    /// kept, still short, with RTDEd from the single ranging (9.4.1.1.4) and
    /// no recovery into full Phase 2.
    #[test]
    fn table_18_in_short_phase_2_goes_to_pcm_upstream_when_offered() {
        let fs=8000.0;
        let delay=0.020;
        let mut digital=Modem::v92_digital(Info0d::default(),fs);
        digital.pcm_upstream_offer=true;
        let mut analogue=dpsk::Transmitter::new(Side::Answer,fs);
        analogue.send(&Info0 {clock:3,..Info0::default()}.to_bits());
        let mut rx=dpsk::Receiver::new(Side::Call,fs);
        let mut reversal=dsp::ReversalDetector::new(1200.0,60.0,0.008,fs);
        let mut to_digital=std::collections::VecDeque::from(vec![0.0;(delay*fs) as usize]);
        let mut to_analogue=to_digital.clone();
        let request=crate::v92::PcmUpstreamRequest {filter_sections:1,total_coefficient_limit:256,
            section_coefficient_limit:128,md_units:0,uinfo:95};
        let mut ignore_until=u64::MAX;
        let mut reverse_at=None; let mut info_at=None;
        for n in 0..32000u64 {
            let d_in=to_digital.pop_front().unwrap();
            let a_in=to_analogue.pop_front().unwrap();
            if matches!(rx.feed(a_in),Some(Info::Info0d(_))) {ignore_until=n+320;}
            if reversal.feed(a_in) && n>=ignore_until && reverse_at.is_none() {
                reverse_at=Some(n.saturating_sub(u64::from(reversal.latency()))+320);
            }
            if reverse_at==Some(n) {analogue.reverse();info_at=Some(n+80);}
            if info_at==Some(n) {analogue.send(&request.to_bits().unwrap());analogue.silence();}
            let d_out=digital.step(d_in);
            let a_out=analogue.next_sample();
            to_analogue.push_back(0.3*d_out); to_digital.push_back(0.3*a_out);
            if digital.status()==Status::Done {break;}
        }
        info_at.expect("INFO1a never sent");
        assert_eq!(digital.status(),Status::Done,"stuck at {}",digital.phase());
        assert_eq!(digital.recoveries(),0,"fell back to full Phase 2");
        assert!(digital.short_phase2());
        assert_eq!(digital.pcm_upstream_request(),Some(request));
        assert_eq!(digital.info1a_pcm(),None);
        // No probing in short Phase 2: a blank report, so the PCM upstream
        // start-up (which reads INFO1c) can be built.
        assert!(digital.info1c().is_some());
        assert!((digital.round_trip().unwrap()-2.0*delay).abs()<0.025);
    }

    /// Short Phase 2 sends no INFO1d, so a V.92 modem with PCM upstream on
    /// may answer it with Table 18. This end does not run PCM upstream: it
    /// must not go on as V.90 or wait out the ranging deadline, but recover
    /// into full Phase 2 at once, where INFO1d bit 70 says no.
    #[test]
    fn table_18_in_short_phase_2_recovers_into_full_phase_2_at_once() {
        let fs=8000.0;
        let delay=0.020;
        let mut digital=Modem::v92_digital(Info0d::default(),fs);
        digital.pcm_upstream_offer=false;
        let mut analogue=dpsk::Transmitter::new(Side::Answer,fs);
        analogue.send(&Info0 {clock:3,..Info0::default()}.to_bits());
        let mut rx=dpsk::Receiver::new(Side::Call,fs);
        let mut reversal=dsp::ReversalDetector::new(1200.0,60.0,0.008,fs);
        let mut to_digital=std::collections::VecDeque::from(vec![0.0;(delay*fs) as usize]);
        let mut to_analogue=to_digital.clone();
        let request=crate::v92::PcmUpstreamRequest {filter_sections:1,total_coefficient_limit:256,
            section_coefficient_limit:128,md_units:0,uinfo:95};
        let mut ignore_until=u64::MAX;
        let mut reverse_at=None; let mut info_at=None; let mut recovered_at=None;
        for n in 0..32000u64 {
            let d_in=to_digital.pop_front().unwrap();
            let a_in=to_analogue.pop_front().unwrap();
            if matches!(rx.feed(a_in),Some(Info::Info0d(_))) {ignore_until=n+320;}
            if reversal.feed(a_in) && n>=ignore_until && reverse_at.is_none() {
                reverse_at=Some(n.saturating_sub(u64::from(reversal.latency()))+320);
            }
            if reverse_at==Some(n) {analogue.reverse();info_at=Some(n+80);}
            if info_at==Some(n) {analogue.send(&request.to_bits().unwrap());analogue.silence();}
            let d_out=digital.step(d_in);
            let a_out=analogue.next_sample();
            to_analogue.push_back(0.3*d_out); to_digital.push_back(0.3*a_out);
            assert_ne!(digital.status(),Status::Done,"Table 18 finished Phase 2");
            if digital.recoveries()>0 {recovered_at=Some(n);break;}
        }
        let (info_at,recovered_at)=(info_at.expect("INFO1a never sent"),recovered_at.expect("no recovery"));
        assert!(recovered_at<info_at+(0.5*fs) as u64,"waited {} ms for the deadline",(recovered_at-info_at)/8);
        assert!(!digital.short_phase2());
        assert_eq!(digital.stage,Stage::CallFirstReversal);
        assert_eq!(digital.info1a_pcm(),None);
    }

    const FS: f64 = 16_000.0;

    /// A line between two modems: a delay each way, a loss, noise, and a
    /// little of each end's own signal coming back to it.
    struct Line {
        to_answer: std::collections::VecDeque<f64>,
        to_call: std::collections::VecDeque<f64>,
        loss: f64,
        echo: f64,
        seed: u32,
        noise: f64,
    }

    impl Line {
        fn new(one_way: f64, loss_db: f64, echo_db: f64, noise_db: f64) -> Self {
            let delay = (one_way * FS) as usize;
            Self {
                to_answer: std::iter::repeat_n(0.0, delay.max(1)).collect(),
                to_call: std::iter::repeat_n(0.0, delay.max(1)).collect(),
                loss: 10f64.powf(-loss_db / 20.0),
                echo: if echo_db.is_finite() { 10f64.powf(-echo_db / 20.0) } else { 0.0 },
                seed: 0x9e37_79b9,
                noise: 10f64.powf(-noise_db / 20.0),
            }
        }

        fn noise(&mut self) -> f64 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 17;
            self.seed ^= self.seed << 5;
            (f64::from(self.seed) / f64::from(u32::MAX) - 0.5) * 2.0 * self.noise * 1.2247
        }
    }

    /// Run the two ends of phase 2 against each other.
    fn call(line: &mut Line, seconds: f64) -> (Modem, Modem) {
        run(line, seconds, Modem::new(Role::Call, FS), Modem::new(Role::Answer, FS))
    }

    /// The same for any two ends: the first takes V.34's call side.
    fn run(line: &mut Line, seconds: f64, mut caller: Modem, mut answerer: Modem) -> (Modem, Modem) {
        let (mut from_call, mut from_answer) = (0.0, 0.0);
        for _ in 0..(seconds * FS) as usize {
            let at_call = line.to_call.pop_front().unwrap() + line.echo * from_call + line.noise();
            let at_answer = line.to_answer.pop_front().unwrap() + line.echo * from_answer + line.noise();
            from_call = caller.step(at_call);
            from_answer = answerer.step(at_answer);
            line.to_answer.push_back(from_call * line.loss);
            line.to_call.push_back(from_answer * line.loss);
            if caller.status() != Status::Running && answerer.status() != Status::Running {
                break;
            }
        }
        (caller, answerer)
    }

    /// An x2 client: a V.34 call modem up to the server's L1, quiet from
    /// there, and `after` seconds past the end of L1 as the server timed it,
    /// the marker with `body`, then quiet again.
    fn x2_client(line: &mut Line, body: u8, after: f64, seconds: f64) -> Modem {
        let mut caller = Modem::new(Role::Call, FS);
        let mut answerer = Modem::answering_x2(FS);
        let mut marker = dpsk::Transmitter::new(Side::Call, FS);
        let mut sent = false;
        let mut quiet = false;
        let (mut from_call, mut from_answer) = (0.0, 0.0);
        for _ in 0..(seconds * FS) as usize {
            let at_call = line.to_call.pop_front().unwrap() + line.echo * from_call + line.noise();
            let at_answer = line.to_answer.pop_front().unwrap() + line.echo * from_answer + line.noise();
            let from_v34 = caller.step(at_call);
            from_answer = answerer.step(at_answer);
            let ends = match answerer.speaking {
                Speaking::Probe { l1_until } if answerer.stage == Stage::AnswerSendProbe => Some(l1_until),
                _ => None,
            };
            if !sent && ends.is_some_and(|l1| answerer.now >= l1 + (after * FS) as u64) {
                // Two points of lead-in, then the frame.
                let mut bits = vec![true, true];
                bits.extend(X2Marker::from_body(body).to_bits());
                marker.send(&bits);
                marker.silence();
                sent = true;
            }
            quiet |= ends.is_some();
            from_call = if sent {
                marker.next_sample()
            } else if quiet {
                0.0
            } else {
                from_v34
            };
            line.to_answer.push_back(from_call * line.loss);
            line.to_call.push_back(from_answer * line.loss);
            if answerer.status() != Status::Running {
                break;
            }
        }
        answerer
    }

    #[test]
    fn an_x2_clients_marker_ends_phase_2_as_x2() {
        for after in [0.010, 0.100, 0.400] {
            let mut line = Line::new(0.020, 10.0, 25.0, 60.0);
            let answerer = x2_client(&mut line, 0x4d, after, 12.0);
            assert_eq!(answerer.status(), Status::Done, "{after} s: stuck at {}", answerer.phase());
            let m = answerer.x2_marker().expect("no marker");
            assert_eq!((m.high_carrier, m.first, m.second), (true, 6, 4));
            assert!(answerer.info1a().is_none());
        }
    }

    /// A SIP call through a carrier, half a second each way: the client
    /// sends its marker as soon as it has heard L1, and it is back a round
    /// trip later -- after a wait of 800 ms from L1 alone has closed (a
    /// live call from this project's own client, 2026-11-25).
    #[test]
    fn a_marker_a_long_round_trip_after_l1_is_taken() {
        let mut line = Line::new(0.500, 10.0, 25.0, 60.0);
        let answerer = x2_client(&mut line, 0x4d, 1.050, 12.0);
        assert_eq!(answerer.status(), Status::Done, "stuck at {}", answerer.phase());
        assert!(answerer.x2_marker().is_some());
    }

    #[test]
    fn a_marker_that_is_not_x2s_or_comes_too_late_is_not_taken() {
        // 49: plain V.34's body. And 4d a second after L1.
        for (body, after) in [(0x49, 0.050), (0x4d, 1.0)] {
            let mut line = Line::new(0.020, 10.0, 25.0, 60.0);
            let answerer = x2_client(&mut line, body, after, 3.0);
            assert!(answerer.x2_marker().is_none(), "{body:02x} at {after} s taken");
        }
    }

    #[test]
    fn a_v34_caller_meets_an_x2_server_as_it_meets_any() {
        let mut line = Line::new(0.010, 10.0, f64::INFINITY, 70.0);
        let (caller, answerer) = run(&mut line, 12.0, Modem::new(Role::Call, FS), Modem::answering_x2(FS));
        assert_eq!(caller.status(), Status::Done, "call modem stuck at {}", caller.phase());
        assert_eq!(answerer.status(), Status::Done, "answer modem stuck at {}", answerer.phase());
        assert!(answerer.x2_marker().is_none());
        assert_eq!(caller.info1a(), answerer.info1a());
        // What it was told of this end: bit 23 and CME.
        let far = caller.far_capabilities().unwrap();
        assert_eq!((far.asymmetry, far.cme), (4, true));
    }

    #[test]
    fn two_ends_get_through_phase_2_on_a_short_line() {
        let mut line = Line::new(0.010, 10.0, f64::INFINITY, 70.0);
        let (caller, answerer) = call(&mut line, 12.0);
        assert_eq!(caller.status(), Status::Done, "call modem stuck at {}", caller.phase());
        assert_eq!(answerer.status(), Status::Done, "answer modem stuck at {}", answerer.phase());
        assert_eq!(caller.info1a(), answerer.info1a());
        assert_eq!(caller.info1c(), answerer.info1c());
        for (who, m) in [("call", &caller), ("answer", &answerer)] {
            let rtd = m.round_trip().expect("no round trip");
            assert!((rtd - 0.020).abs() < 0.002, "{who} measured {rtd}");
            assert_eq!(m.recoveries(), 0, "{who} timed out rather than hearing a reversal");
        }
    }

    #[test]
    fn the_round_trip_of_a_voip_line_is_measured_and_survived() {
        // 750 ms each way, which is what the rig this is built on measures,
        // with an echo of each end's own signal 15 dB down and the line 20 dB.
        let mut line = Line::new(0.750, 20.0, 15.0, 60.0);
        let (caller, answerer) = call(&mut line, 20.0);
        assert_eq!(caller.status(), Status::Done, "call modem stuck at {}", caller.phase());
        assert_eq!(answerer.status(), Status::Done, "answer modem stuck at {}", answerer.phase());
        for (who, m) in [("call", &caller), ("answer", &answerer)] {
            let rtd = m.round_trip().expect("no round trip");
            assert!((rtd - 1.5).abs() < 0.002, "{who} measured {rtd}");
            assert_eq!(m.recoveries(), 0, "{who} timed out rather than hearing a reversal");
        }
    }

    #[test]
    fn a_symbol_rate_the_call_modem_never_answered_is_not_chosen_again() {
        let mut line = Line::new(0.020, 6.0, f64::INFINITY, 55.0);
        let (caller, mut answerer) = call(&mut line, 12.0);
        let info1c = caller.info1c().unwrap();
        assert_eq!(answerer.settle(&info1c).answer_to_call, SymbolRate::S3429);
        answerer.training_unanswered();
        assert_eq!(answerer.settle(&info1c).answer_to_call, SymbolRate::S3429, "one miss may be a lost INFO1a");
        answerer.training_unanswered();
        let mut next = answerer.again();
        assert_eq!(next.settle(&info1c).answer_to_call, SymbolRate::S3200);
        // All of them tried: the best again, not the slowest.
        next.unanswered = [UNANSWERED; 6];
        assert_eq!(next.settle(&info1c).answer_to_call, SymbolRate::S3429);
    }

    #[test]
    fn a_clean_line_is_projected_at_33600_both_ways() {
        let mut line = Line::new(0.020, 6.0, f64::INFINITY, 55.0);
        let (caller, answerer) = call(&mut line, 12.0);
        let info1a = caller.info1a().expect("no INFO1a");
        assert_eq!(answerer.status(), Status::Done);
        assert_eq!(info1a.answer_to_call, SymbolRate::S3429, "{info1a:?}");
        assert_eq!(info1a.call_to_answer, SymbolRate::S3429, "{info1a:?}");
        assert_eq!(info1a.probed.max_rate, 14, "{info1a:?}");
        let info1c = caller.info1c().unwrap();
        assert_eq!(info1c.probed[5].max_rate, 14, "{info1c:?}");
    }

    #[test]
    fn a_noisy_line_is_projected_slower() {
        let mut line = Line::new(0.020, 10.0, f64::INFINITY, 32.0);
        let (caller, answerer) = call(&mut line, 12.0);
        assert_eq!(caller.status(), Status::Done, "call modem stuck at {}", caller.phase());
        assert_eq!(answerer.status(), Status::Done, "answer modem stuck at {}", answerer.phase());
        let info1a = caller.info1a().unwrap();
        assert!(info1a.probed.max_rate < 12, "{info1a:?}");
        assert!(info1a.probed.max_rate > 2, "{info1a:?}");
    }

    #[test]
    fn a_far_end_that_never_answers_is_given_up_on() {
        let mut caller = Modem::new(Role::Call, FS);
        for _ in 0..(21.0 * FS) as usize {
            caller.step(0.0);
        }
        assert!(matches!(caller.status(), Status::Failed(_)), "{:?}", caller.status());
    }

    /// The 2026-11-02 V.92 calls: probing put 3200 on its low carrier,
    /// the analogue modem sent its S on the high one regardless, and the
    /// phase 3 receiver, 91 Hz out, never trained.
    #[test]
    fn a_digital_modem_asks_for_the_high_carrier_upstream() {
        let mut probed = [Probed { high_carrier: false, pre_emphasis: 1, max_rate: 12 }; 6];
        high_carrier_upstream(&mut probed);
        assert!(probed[SymbolRate::S3000.index() as usize].high_carrier);
        assert!(probed[SymbolRate::S3200.index() as usize].high_carrier);
        // 3429 has one carrier, and V.92's INFO1d puts that bit to another use.
        assert!(!probed[SymbolRate::S3429.index() as usize].high_carrier);
        assert!(probed.iter().all(|p| p.pre_emphasis == 1 && p.max_rate == 12));
        // And a V.90 pair agrees on it end to end.
        let mut line = Line::new(0.030, 10.0, 20.0, 50.0);
        let (digital, _) = run(&mut line, 12.0, Modem::v90(Pcm::Digital(server()), FS), Modem::v90(Pcm::Analogue, FS));
        let sent = digital.info1c().expect("no INFO1d");
        assert!(sent.probed[3].high_carrier && sent.probed[4].high_carrier, "{sent:?}");
    }

    fn server() -> Info0d {
        Info0d { nominal_power: 4, max_power: 23, power_at_codec: true, ..Info0d::default() }
    }

    /// 9.2: a V.90 pair gets through V.34's phase 2 with V.90's sequences in
    /// it, and the analogue modem asks for V.90 and a codeword to train on.
    #[test]
    fn a_v90_pair_settles_on_v90() {
        let mut line = Line::new(0.030, 10.0, 20.0, 50.0);
        let (digital, analogue) = run(&mut line, 12.0, Modem::v90(Pcm::Digital(server()), FS), Modem::v90(Pcm::Analogue, FS));
        assert_eq!(digital.status(), Status::Done, "digital: {}", digital.phase());
        assert_eq!(analogue.status(), Status::Done, "analogue: {}", analogue.phase());
        // Each end heard what the other is.
        assert_eq!(analogue.far_info0d().map(|d| d.max_power), Some(23));
        assert!(digital.far_info0d().is_none());
        let asked = analogue.info1a_pcm().expect("the analogue modem sent no V.90 INFO1a");
        assert_eq!(digital.info1a_pcm(), Some(asked));
        assert!(digital.info1a().is_none() && analogue.info1a().is_none());
        assert_eq!(asked.uinfo, 79);
        assert!(matches!(asked.upstream, SymbolRate::S3000 | SymbolRate::S3200));
        // And the digital modem probed the upstream, as INFO1d says.
        assert!(digital.info1c().is_some_and(|i| i.probed[4].max_rate > 0));
    }

    /// A V.34 modem calling a V.90 digital modem hears an INFO0d as an
    /// INFO0, and gets V.34.
    #[test]
    fn a_v34_modem_calling_a_v90_server_gets_v34() {
        let mut line = Line::new(0.030, 10.0, 20.0, 50.0);
        let (digital, v34) = run(&mut line, 12.0, Modem::v90(Pcm::Digital(server()), FS), Modem::new(Role::Answer, FS));
        assert_eq!(digital.status(), Status::Done, "digital: {}", digital.phase());
        assert_eq!(v34.status(), Status::Done, "V.34: {}", v34.phase());
        assert!(v34.info1a().is_some());
        assert!(digital.info1a().is_some(), "the server did not take V.34's INFO1a");
        assert!(digital.info1a_pcm().is_none());
    }

    /// When each end starts its tone after reading the other's L2, against
    /// the far end's deadline for hearing it (11.2.2.2.3 and 11.2.2.1.5), in
    /// seconds to spare once the tone has crossed the line.
    fn time_to_spare(one_way: f64) -> (f64, f64) {
        let mut line = Line::new(one_way, 20.0, 15.0, 60.0);
        let (mut caller, mut answerer) = (Modem::new(Role::Call, FS), Modem::new(Role::Answer, FS));
        let (mut from_call, mut from_answer) = (0.0, 0.0);
        // Where each end's L2 began, and where the other's tone began after it.
        let (mut answer_l2, mut call_l2, mut tone_b, mut tone_a) = (None, None, None, None);
        for _ in 0..(20.0 * FS) as usize {
            let at_call = line.to_call.pop_front().unwrap() + line.echo * from_call + line.noise();
            let at_answer = line.to_answer.pop_front().unwrap() + line.echo * from_answer + line.noise();
            let (call_was, answer_was) = (caller.stage, answerer.stage);
            from_call = caller.step(at_call);
            from_answer = answerer.step(at_answer);
            line.to_answer.push_back(from_call * line.loss);
            line.to_call.push_back(from_answer * line.loss);
            if let (Stage::AnswerSendProbe, Speaking::Probe { l1_until }) = (answerer.stage, answerer.speaking) {
                answer_l2.get_or_insert(l1_until);
            }
            if let (Stage::CallSendProbe, Speaking::Probe { l1_until }) = (caller.stage, caller.speaking) {
                call_l2.get_or_insert(l1_until);
            }
            if call_was == Stage::CallReadProbe && caller.stage == Stage::CallAwaitTone {
                tone_b.get_or_insert(caller.now);
            }
            if answer_was == Stage::AnswerReadProbe && answerer.stage == Stage::AnswerInfo1 {
                tone_a.get_or_insert(answerer.now);
            }
            if caller.status() != Status::Running && answerer.status() != Status::Running {
                break;
            }
        }
        assert_eq!(caller.status(), Status::Done, "call modem stuck at {}", caller.phase());
        let crossing = (one_way * FS) as u64;
        let spare = |l2: Option<u64>, tone: Option<u64>, wait: f64, far: &Modem| {
            let (l2, tone) = (l2.expect("no L2"), tone.expect("no tone"));
            let deadline = l2 + far.ms(wait) + far.rtd();
            (deadline as f64 - (tone + crossing) as f64) / FS
        };
        (
            spare(answer_l2, tone_b, 0.600, &answerer),
            spare(call_l2, tone_a, 0.650, &caller),
        )
    }

    #[test]
    fn each_end_leaves_the_other_time_to_hear_its_tone() {
        // Reading the whole 500 ms the recommendation allows left a real
        // modem's detector 100 ms, and it missed its deadline by one. The
        // round trips cancel, so the margin is the same on every line.
        for one_way in [0.010, 0.650, 0.750] {
            let (for_answer, for_call) = time_to_spare(one_way);
            assert!(for_answer > 0.25, "{one_way} s each way: the answer modem has {for_answer:.3} s to hear tone B");
            assert!(for_call > 0.30, "{one_way} s each way: the call modem has {for_call:.3} s to hear tone A");
        }
    }

    /// 11.2.2.1.3: a call modem sent back to the beginning speaks again.
    ///
    /// "The call modem shall transmit silence and condition its receiver to
    /// detect Tone A. After detecting Tone A, the call modem shall transmit
    /// Tone B." Only the first half of that sentence was here, so a call modem
    /// whose ranging reversal went unanswered fell silent for the rest of
    /// phase 2 -- and the answer modem, waiting in 11.2.1.2.3 for the tone B
    /// that would set it going, waited with it. Both ends listening and
    /// neither speaking until phase 2 gave up twenty seconds later, which on a
    /// V.90 retrain took the call down with it.
    #[test]
    fn a_call_modem_whose_ranging_went_unanswered_sends_tone_b_again() {
        let mut m = Modem::new(Role::Call, FS);
        // Ranging, with this end's reversal made and nothing answering it. The
        // ten milliseconds after that reversal have already left the line
        // silent (11.2.1.1.3).
        m.stage = Stage::CallRanging;
        m.since = m.now;
        m.deadline = Some(m.ms(REVERSAL_WAIT));
        m.reversed_at = Some(m.now);
        m.tx.stop();
        m.speaking = Speaking::Silent;

        // Tone A all the while, which is what an answer modem waiting in
        // 11.2.1.2.3 is sending.
        let mut tone_a = dsp::Nco::new(Side::Answer.carrier(), FS);
        let out: Vec<f64> = (0..((REVERSAL_WAIT + 1.0) * FS) as usize)
            .map(|_| m.step(0.9 * tone_a.step().1))
            .collect();
        assert_eq!(m.stage, Stage::CallFirstReversal, "11.2.2.1.3 never ran");
        let after = &out[((REVERSAL_WAIT + 0.5) * FS) as usize..];
        let loudest = after.iter().fold(0.0f64, |m, s| m.max(s.abs()));
        assert!(loudest > 0.1, "the call modem is still silent half a second later: {loudest}");
    }

    /// 11.2.2.1.1: an answer modem that never heard INFO0c sends INFO0a
    /// again, and again, waiting for it. A live V.90 call took the first
    /// repeat's start for tone A's reversal, went to ranging, and never sent
    /// its INFO0 again; the analogue modem repeated INFO0a for twelve seconds
    /// and the twenty-second limit failed the call. However far on the call
    /// modem got, INFO0a repeated before the round trip is known means its
    /// INFO0c was lost: send it again, acknowledged, and start the reversals
    /// over.
    /// 11.2.2.2.1 and 11.2.2.1.1 end to end (2026-12-20 call 31): 11 ms of
    /// the call modem's first INFO0c is lost on the way. The answer modem,
    /// hearing tone B and no INFO0c, repeats INFO0a; the call modem answers
    /// repeated INFO0a with INFO0c again, and phase 2 goes on to L1/L2.
    #[test]
    fn a_damaged_first_info0c_is_sent_again_and_phase_2_goes_on() {
        let one_way = 0.3;
        let mut line = Line::new(one_way, 10.0, f64::INFINITY, 50.0);
        let mut caller = Modem::new(Role::Call, FS);
        let mut answerer = Modem::new(Role::Answer, FS);
        let (mut first_out, mut n) = (None, 0usize);
        for _ in 0..(6.0 * FS) as usize {
            let at_call = line.to_call.pop_front().unwrap() + line.noise();
            let mut at_answer = line.to_answer.pop_front().unwrap() + line.noise();
            if let Some(f) = first_out {
                let gap = f + ((one_way + 0.040) * FS) as usize;
                if (gap..gap + (0.011 * FS) as usize).contains(&n) { at_answer = 0.0; }
            }
            let from_call = caller.step(at_call);
            let from_answer = answerer.step(at_answer);
            if first_out.is_none() && from_call.abs() > 1e-6 { first_out = Some(n); }
            line.to_answer.push_back(from_call * line.loss);
            line.to_call.push_back(from_answer * line.loss);
            n += 1;
            if caller.status() != Status::Running && answerer.status() != Status::Running { break; }
        }
        assert!(answerer.recoveries() >= 1, "INFO0a never repeated (the gap missed INFO0c?)");
        assert!(answerer.far_capabilities().is_some(), "INFO0c never came again");
        assert!(answerer.status() == Status::Done && caller.status() == Status::Done,
            "phase 2 did not finish: {:?} / {:?}", answerer.status(), caller.status());
    }

    /// 11.2.2.2.1 (2026-12-20 call 31): the call modem's one INFO0c was
    /// damaged on the way and it went on to tone A. The answer modem sends
    /// INFO0a again rather than wait out the twenty seconds, and the INFO0c
    /// that answers it carries phase 2 on.
    #[test]
    fn an_answer_modem_without_info0c_sends_info0a_again() {
        let mut m = Modem::new(Role::Answer, FS);
        let mut far = dpsk::Transmitter::new(Side::Call, FS);
        // Tone A alone: its INFO0c was lost.
        far.send(&[]);
        for _ in 0..(3.0 * FS) as usize {
            m.step(0.3 * far.next_sample());
        }
        assert_eq!(m.stage, Stage::AnswerInfo0);
        assert!(m.recoveries() >= 1, "INFO0a never went again");
        assert!(m.status() == Status::Running, "phase 2 gave up");
        let mut info0c = Info0::default();
        info0c.acknowledge = true;
        far.send(&info0c.to_bits());
        for _ in 0..(1.0 * FS) as usize {
            m.step(0.3 * far.next_sample());
        }
        assert!(m.far_capabilities().is_some(), "the repeated INFO0c went unheard");
        assert_ne!(m.stage, Stage::AnswerInfo0, "still waiting for INFO0c");
    }

    /// 9.2.1.2.1/V.90: INFO0a lost, tone A heard. INFO0d goes again, bit 28
    /// still 0, until INFO0a comes; then tone B.
    #[test]
    fn tone_a_without_info0a_brings_info0d_again() {
        let mut m = Modem::v90(Pcm::Digital(server()), FS);
        let mut far = dpsk::Transmitter::new(Side::Answer, FS);
        let mut hears = dpsk::Receiver::new(Side::Call, FS);
        far.send(&[]);
        let mut acks = Vec::new();
        for n in 0..(3.0 * FS) as usize {
            if n == (2.0 * FS) as usize {
                far.send(&Info0 { acknowledge: true, ..Info0::default() }.to_bits());
            }
            if let Some(Info::Info0d(d)) = hears.feed(m.step(0.3 * far.next_sample())) { acks.push(d.v34.acknowledge); }
        }
        assert!(acks.len() >= 8, "INFO0d sent {} times", acks.len());
        assert!(acks.iter().all(|a| !a), "acknowledged an INFO0a that had not come");
        assert_eq!(m.stage, Stage::CallFirstReversal);
        assert_eq!(m.tx.pending(), 0);
    }

    /// 9.2.1.2.1/V.90 (2026-12-23 calls 107 to 111): the digital modem's one
    /// INFO0d went out while the caller was still ending V.8. The caller
    /// repeats INFO0a, 48 bits apart with its carrier's phase started afresh
    /// each time, and has to hear INFO0d again until it says that it has.
    #[test]
    fn repeats_with_a_restarted_phase_bring_info0d_again_until_acknowledged() {
        let mut m = Modem::v90(Pcm::Digital(server()), FS);
        let mut far = dpsk::Transmitter::new(Side::Answer, FS);
        let mut hears = dpsk::Receiver::new(Side::Call, FS);
        let (mut heard, mut after, mut acked, mut tone_b) = (0, 0, None, None);
        for n in 0..(4.0 * FS) as usize {
            if n > (0.7 * FS) as usize && far.pending() == 0 && acked.is_none_or(|t| n < t + (0.05 * FS) as usize) {
                let mut again = Info0 { acknowledge: n > (2.0 * FS) as usize, ..Info0::default() };
                again.clock = 1;
                if again.acknowledge { acked.get_or_insert(n); }
                let mut bits = again.to_bits();
                bits.truncate(48);
                bits[0] = false;
                far.send(&bits);
            }
            let line = if n > (0.7 * FS) as usize { 0.3 * far.next_sample() } else { 0.0 };
            if let Some(Info::Info0d(_)) = hears.feed(m.step(line)) {
                if n > (0.8 * FS) as usize { heard += 1; }
                if n > (2.4 * FS) as usize { after += 1; }
            }
            if acked.is_some() && m.tx.pending() == 0 { tone_b.get_or_insert(n); }
        }
        assert!(heard >= 8, "INFO0d came again only {heard} times");
        assert_eq!(after, 0, "INFO0d still going after it was acknowledged");
        // The acknowledgement is in after its 45 bits, and what is left then
        // is one INFO0d at most: 62 bits, and the filters.
        let took = tone_b.unwrap() - acked.unwrap();
        assert!(took < (0.215 * FS) as usize, "tone B {} s after the acknowledgement", took as f64 / FS);
        assert_eq!(m.stage, Stage::CallFirstReversal, "not on tone B, waiting for tone A's reversal");
        assert_eq!(m.tx.pending(), 0);
    }

    #[test]
    fn a_call_modem_hearing_info0a_repeated_while_ranging_sends_info0c_again() {
        let mut m = Modem::new(Role::Call, FS);
        m.far = Some(Info0::default());
        m.far_info0_count = 1;
        m.ours.acknowledge = true;
        m.stage = Stage::CallRanging;
        m.since = m.now;
        m.deadline = Some(m.ms(REVERSAL_WAIT));
        m.reversed_at = Some(m.now);
        m.first_reversal_at = Some(m.now);
        m.tx.stop();
        m.speaking = Speaking::Silent;

        let mut far = dpsk::Transmitter::new(Side::Answer, FS);
        let mut sent_again = false;
        let mut out = Vec::new();
        for _ in 0..(0.6 * FS) as usize {
            if far.pending() == 0 {
                far.send(&Info0::default().to_bits());
            }
            out.push(m.step(0.3 * far.next_sample()));
            sent_again |= m.stage == Stage::CallInfo0;
        }
        assert!(sent_again, "INFO0c was never sent again; stage {:?}", m.stage);
        assert!(m.round_trip.is_none() && m.reversed_at.is_none(), "the old ranging stood");
        let loudest = out[(0.3 * FS) as usize..].iter().fold(0.0f64, |m, s| m.max(s.abs()));
        assert!(loudest > 0.1, "the call modem stayed silent: {loudest}");
    }

    #[test]
    fn a_retrain_begins_with_70_ms_of_silence_and_then_the_tone() {
        // 11.5.1.1 and 11.5.2.2 alike, from either end.
        for role in [Role::Call, Role::Answer] {
            let mut m = Modem::retrain(role, FS, Info0::default());
            let out: Vec<f64> = (0..(0.2 * FS) as usize).map(|_| m.step(0.0)).collect();
            let first = out.iter().position(|s| s.abs() > 1e-9).expect("no tone at all");
            let ms = first as f64 / FS * 1000.0;
            assert!((65.0..=75.0).contains(&ms), "{role:?}: the tone began after {ms} ms");
            let loudest = out[first + 320..].iter().fold(0.0f64, |m, s| m.max(s.abs()));
            assert!(loudest > 0.1, "{role:?}: the tone is at {loudest}");
        }
    }

    /// And a V.90 analogue modem that meets a V.34 modem's INFO0 asks for V.34.
    #[test]
    fn a_v90_analogue_modem_meeting_v34_asks_for_v34() {
        let mut line = Line::new(0.030, 10.0, 20.0, 50.0);
        let (v34, analogue) = run(&mut line, 12.0, Modem::new(Role::Call, FS), Modem::v90(Pcm::Analogue, FS));
        assert_eq!(v34.status(), Status::Done);
        assert_eq!(analogue.status(), Status::Done);
        assert!(analogue.info1a().is_some() && analogue.info1a_pcm().is_none());
        assert!(v34.info1a().is_some());
        // No INFO0d named a power for phase 2, and no level is kept.
        assert_eq!(analogue.tone_b_level(), None);
    }

    /// 9.2.2.1.4: the analogue modem keeps how loud the digital modem's tone
    /// B arrived, and hands it on to a retrain's phase 2.
    #[test]
    fn a_v90_analogue_modem_keeps_how_loud_tone_b_came() {
        let mut line = Line::new(0.030, 10.0, 20.0, 50.0);
        let (digital, analogue) = run(&mut line, 12.0, Modem::v90(Pcm::Digital(server()), FS), Modem::v90(Pcm::Analogue, FS));
        assert_eq!(analogue.status(), Status::Done, "analogue: {}", analogue.phase());
        // Tone B as the digital modem sends it, held with nothing to reverse
        // it, and as it arrives after the line's loss.
        let mut tone_b = Modem::retrain(Role::Call, FS, Info0::default());
        let mut sent = ToneDetector::new(Side::Call.carrier(), PRESENCE_BANDWIDTH, FS);
        for _ in 0..(0.5 * FS) as usize {
            sent.feed(tone_b.step(0.0));
        }
        let level = analogue.tone_b_level().expect("no level kept");
        let off = 20.0 * (level / (sent.amplitude() * line.loss)).log10();
        assert!(off.abs() < 0.5, "kept {level:.4}, {off:.2} dB from what arrived");
        assert_eq!(digital.tone_b_level(), None);
        // A retrain's phase 2 has it, and so does one after that, and
        // neither measures its own over it.
        let mut again = analogue.again().again();
        assert_eq!(again.tone_b_level(), Some(level));
        assert_eq!(again.presence.floor, level * TONE_B_FLOOR);
        again.presence.peak = 0.0;
        again.stage = Stage::AnswerRanging;
        again.reversed_at = Some(again.now);
        again.reversal(again.now + 1);
        assert_eq!(again.tone_b_level(), Some(level));
        // A V.34 modem's retrain, which kept no level, listens as it did.
        let (_, v34) = call(&mut Line::new(0.030, 10.0, 20.0, 50.0), 12.0);
        assert_eq!(v34.again().presence.floor, AUDIBLE);
    }

    /// Where the phase 2 of a V.90 analogue modem's retrain (9.5.2.1) takes
    /// what it hears for tone B, in seconds from the start of `line`, if it
    /// does: the call's first phase 2 heard tone B at `level`, if at all.
    fn retrain_takes_tone_b(level: Option<f64>, line: impl Iterator<Item = f64>) -> Option<f64> {
        let mut first = Modem::v90(Pcm::Analogue, FS);
        first.far_info0d = Some(server());
        first.tone_b_level = level;
        let mut retrain = first.again();
        line.enumerate().find_map(|(i, x)| {
            retrain.step(x);
            (retrain.stage != Stage::AnswerAwaitTone).then(|| i as f64 / FS)
        })
    }

    /// 150 ms of silence, by when a retrain's tone A has sounded its 50 ms,
    /// then 1200 Hz at `amplitude` for 200 ms, then silence: tone B, or a
    /// softphone's beep.
    fn tone_at_1200(amplitude: f64) -> impl Iterator<Item = f64> {
        let mut nco = dsp::Nco::new(Side::Call.carrier(), FS);
        (0..(0.550 * FS) as usize).map(move |i| {
            let sounding = (0.150..0.350).contains(&(i as f64 / FS));
            if sounding { amplitude * nco.step().1 } else { 0.0 }
        })
    }

    /// A softphone's beep 10 dB under the server's tone B came while the
    /// analogue modem's retrain was listening for tone B, and was taken for
    /// it and answered with tone A's reversal on a dead call
    /// (live-1790031913, 40.06 s). With the level the call's first phase 2
    /// heard, it is not; tone B at that level is taken at the very sample it
    /// was before, and 3 dB under it a few milliseconds later, while the
    /// detector rises the rest of the way. With no level, as before, the beep
    /// is tone B.
    #[test]
    fn a_retrain_s_phase_2_takes_no_tone_well_under_the_first_s_for_tone_b() {
        let level = 5339.0 / 32768.0;
        let down = |db: f64| level * 10f64.powf(-db / 20.0);
        assert_eq!(retrain_takes_tone_b(Some(level), tone_at_1200(down(10.0))), None, "10 dB down");
        let before = retrain_takes_tone_b(None, tone_at_1200(level)).expect("tone B with no level was never heard");
        assert_eq!(retrain_takes_tone_b(Some(level), tone_at_1200(level)), Some(before), "at the level");
        let under = retrain_takes_tone_b(Some(level), tone_at_1200(down(3.0))).expect("3 dB down was never heard");
        assert!(under - 0.150 < 0.030, "3 dB down: heard {:.1} ms in", (under - 0.150) * 1e3);
        assert!(retrain_takes_tone_b(None, tone_at_1200(down(10.0))).is_some(), "10 dB down, with no level");
    }

    /// 9.5.1.2/V.90: a digital modem answering the analogue modem's retrain
    /// goes on with its data until it has heard tone A for 50 ms, and only
    /// then sends 70 ms of silence and tone B. The data fills the band, and
    /// the 1200 Hz detector reads it at a few hundredths: above
    /// [`AUDIBLE`], and above [`OVER_LEAKAGE`] of its neighbours, so a
    /// retrain with no level took it for tone B and reversed tone A before
    /// the digital modem was listening for the reversal, and waited out the
    /// two seconds of 9.2.2.2.2/V.90 for its trouble. With the first phase 2's
    /// level it waits for tone B itself.
    #[test]
    fn a_retrain_s_phase_2_does_not_take_the_digital_modem_s_data_for_tone_b() {
        let level = 5339.0 / 32768.0;
        let mut seed = 0x2545_f491u32;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (f64::from(seed) / f64::from(u32::MAX) - 0.5) * 2.0 * 1.7321
        };
        let mut nco = dsp::Nco::new(Side::Call.carrier(), FS);
        // Data at a fifth of full scale, RMS, for 600 ms; silence; tone B.
        let (data, tone) = ((0.600 * FS) as usize, (0.670 * FS) as usize);
        let line = (0..(1.0 * FS) as usize).map(|i| match i {
            i if i < data => 0.2 * noise(),
            i if i < tone => 0.0,
            _ => level * nco.step().1,
        });
        let at = retrain_takes_tone_b(Some(level), line).expect("tone B was never heard");
        let after = at - tone as f64 / FS;
        assert!(after > 0.0 && after < 0.030, "taken {:.1} ms after tone B began", after * 1e3);
    }
}
