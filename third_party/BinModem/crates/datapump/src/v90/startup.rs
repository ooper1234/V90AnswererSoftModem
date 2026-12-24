//! V.90 from the end of V.8 to data: V.90's phase 2, then V.90's phases 3
//! and 4 -- or V.34's, when the far end turns out not to be a V.90 digital
//! modem (9.2.1.1.8, 9.2.2.1.9).
//!
//! Both ends run V.34's start-up with V.90's phase 2 inside it. A far end
//! that is not a V.90 pair for this one leaves phase 2 with V.34's INFO1a,
//! and V.34's start-up carries on as it would have; a far end that is leaves
//! it with V.90's, and V.90 takes over from there. A V.90 start-up that
//! loses its place retrains, back through V.90's phase 2 (9.5): "Any
//! subsequent retrains shall use Phase 2 of V.90". A line that will not
//! carry PCM at all -- the DIL says so, or V.90 has failed too often -- gets
//! V.34's INFO1a in that phase 2 instead, and the call goes on as V.34.

use crate::v34::info::Info0d;
use crate::v34::phase2::{self, Pcm};
use crate::v34::startup as v34;

use super::ucode::Law;
use super::{analogue, digital};
use crate::k56;
use crate::x2;

/// Retrains in a row a failed V.90 start-up gets before the analogue modem
/// asks for V.34 instead.
const V90_RETRAINS: u32 = 2;

/// K56flex retrains in a row before the call ends, and the seconds of data
/// mode that forget them (D-Modem's server ends the call after 4).
const K56_RETRAINS: u32 = 3;
/// K56flex trainings that came to nothing, on a call that has not connected,
/// before phase 2 says V.34 instead: some 8 s each, of the 50 s or so a
/// calling modem waits for the whole of it.
const K56_STARTS: u32 = 2;
const K56_FORGET: f64 = 2.0;

/// Failed V.92 PCM upstream start-ups in one call before it stops being
/// offered; `V92_PCM_ATTEMPTS` in the environment overrides.
const PCM_ATTEMPTS: u32 = 3;

fn pcm_attempts() -> u32 {
    std::env::var("V92_PCM_ATTEMPTS").ok().and_then(|v| v.parse().ok()).filter(|&n| n >= 1).unwrap_or(PCM_ATTEMPTS)
}

/// How the start-up is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    /// In data mode, at these rates in bit/s.
    Connected { transmit: u32, receive: u32 },
    /// Going through the start-up again, or renegotiating the rates, with a
    /// call that was up.
    Retraining,
    /// The call ended the way 9.7 (or V.34's 11.7) ends one.
    ClearedDown,
    Failed(&'static str),
}

/// The analogue modem's start-up: the end that dials an ISP.
#[derive(Debug, Clone)]
pub struct Analogue {
    fs: f64,
    v34: v34::Modem,
    v90: Option<analogue::Modem>,
    /// V.90 start-ups that have failed in a row.
    failed_starts: u32,
    connected_once: bool,
    last_failure: Option<&'static str>,
    /// Renegotiations in V.90 data modes a retrain has since replaced.
    renegotiations: u32,
    holes: u32,
    /// Lines for the transcript not yet taken (see [`Self::take_notes`]).
    notes: Vec<String>,
    /// The rate every V.90 start-up on this call asks for, as its drn, or
    /// None for the DIL's own choice (see [`analogue::Settings::pinned`]).
    pinned: Option<u8>,
}

impl Analogue {
    /// From the 75 ms of silence that end phase 1.
    pub fn new(fs: f64) -> Self {
        Self {
            fs,
            v34: v34::Modem::with_phase2(phase2::Modem::v90(Pcm::Analogue, fs), fs),
            v90: None,
            failed_starts: 0,
            connected_once: false,
            last_failure: None,
            renegotiations: 0,
            holes: 0,
            notes: Vec::new(),
            pinned: None,
        }
    }

    /// The rate V.90 start-ups are to ask for, as its drn, or None for the
    /// DIL's own choice: from the window, before the call. This start-up's
    /// too, if its DIL has not yet been read.
    pub fn set_pinned(&mut self, drn: Option<u8>) {
        self.pinned = drn;
        if let Some(m) = self.v90.as_mut() {
            m.set_pinned(drn);
        }
    }

    /// Whether V.90's data mode has been reached on this start-up, so that
    /// the rate menu renegotiates rather than pins.
    pub fn data_mode_reached(&self) -> bool {
        self.v90.as_ref().is_some_and(analogue::Modem::data_mode_reached)
    }

    /// The rate menu in data mode: a rate renegotiation to `drn` (see
    /// [`analogue::Modem::renegotiate_to`]).
    pub fn renegotiate_to(&mut self, drn: u8) -> bool {
        self.v90.as_mut().is_some_and(|m| m.renegotiate_to(drn))
    }

    /// The rate menu, once a V.90 start-up has read its DIL (see
    /// [`analogue::Modem::rate_menu`]).
    pub fn rate_menu(&mut self) -> Option<analogue::RateMenu> {
        self.v90.as_mut()?.rate_menu()
    }

    /// Whether V.90 is what the call came to.
    pub fn is_v90(&self) -> bool {
        self.v90.is_some()
    }

    /// V.34's start-up, which holds phase 2 and a V.34 call if that is what
    /// this became.
    pub fn v34(&self) -> &v34::Modem {
        &self.v34
    }

    pub fn v34_mut(&mut self) -> &mut v34::Modem {
        &mut self.v34
    }

    /// V.90's phases 3 and 4 and data mode, once phase 2 has settled on V.90.
    pub fn v90(&self) -> Option<&analogue::Modem> {
        self.v90.as_ref()
    }

    /// Full retrains since the call began.
    pub fn retrains(&self) -> u32 {
        // Every one of them, V.90's included, goes back through V.34's
        // start-up's phase 2.
        self.v34.retrains()
    }

    /// Holes in the audio seen in data mode since the call began (see
    /// [`analogue::Modem::holes`]), this start-up's and every one before it.
    pub fn holes(&self) -> u32 {
        self.holes + self.v90.as_ref().map_or(0, analogue::Modem::holes)
    }

    /// What V.90's phases 3 and 4 have done since this was last asked, a line
    /// each for the transcript (see [`analogue::Modem::take_notes`]), kept
    /// here so that a start-up that fails and is put away still gets its
    /// last lines told.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// Why the last V.90 start-up failed, if one has.
    pub fn last_failure(&self) -> Option<&'static str> {
        self.last_failure
    }


    /// Rate renegotiations and cleardowns since the call began, V.90's and
    /// V.34's.
    pub fn renegotiations(&self) -> u32 {
        self.renegotiations + self.v90.as_ref().map_or(0, analogue::Modem::renegotiations) + self.v34.renegotiations()
    }

    /// Renegotiate from data mode, asking to receive no faster than
    /// `receive` bit/s (V.90 9.6.2.1, or V.34 11.6.1.1). False outside data
    /// mode.
    pub fn renegotiate(&mut self, receive: u32) -> bool {
        match self.v90.as_mut() {
            Some(m) => m.renegotiate(receive),
            None => self.v34.renegotiate((receive / 2400).clamp(1, 14) as u8),
        }
    }

    /// End the call from data mode (V.90 9.7, or V.34 11.7).
    pub fn clear_down(&mut self) -> bool {
        match self.v90.as_mut() {
            Some(m) => m.clear_down(),
            None => self.v34.clear_down(),
        }
    }

    /// Back through V.90's phase 2.
    fn back_to_phase2(&mut self) {
        if let Some(m) = self.v90.take() {
            self.renegotiations += m.renegotiations();
            self.holes += m.holes();
        }
        self.v34.restart_phase2();
    }

    pub fn status(&self) -> Status {
        match self.v90.as_ref().map(analogue::Modem::status) {
            Some(analogue::Status::Connected { downstream, upstream }) => {
                Status::Connected { transmit: upstream, receive: downstream }
            }
            Some(analogue::Status::Failed(why)) => Status::Failed(why),
            Some(analogue::Status::ClearedDown) => Status::ClearedDown,
            Some(analogue::Status::Running) if self.connected_once => Status::Retraining,
            Some(analogue::Status::Running) => Status::Running,
            None => match self.v34.status() {
                v34::Status::Running if self.connected_once => Status::Retraining,
                v34::Status::Running | v34::Status::Done => Status::Running,
                v34::Status::Connected { transmit, receive } => Status::Connected { transmit, receive },
                v34::Status::Retraining => Status::Retraining,
                v34::Status::ClearedDown => Status::ClearedDown,
                v34::Status::Failed(why) => Status::Failed(why),
            },
        }
    }

    pub fn phase(&self) -> &'static str {
        match self.v90.as_ref() {
            Some(m) => m.phase(),
            None if self.v34.training().is_none() => match self.v34.phase2().status() {
                phase2::Status::Failed(_) => "V.90 phase 2 failed",
                _ => "V.90 phase 2",
            },
            None => self.v34.phase(),
        }
    }

    pub fn round_trip(&self) -> Option<f64> {
        self.v34.phase2().round_trip()
    }

    pub fn take_bits(&mut self) -> Vec<bool> {
        match self.v90.as_mut() {
            Some(m) => m.take_bits(),
            None => self.v34.take_bits(),
        }
    }

    pub fn send_bits(&mut self, bits: &[bool]) {
        match self.v90.as_mut() {
            Some(m) => m.send_bits(bits),
            None => self.v34.send_bits(bits),
        }
    }

    pub fn pending_bits(&self) -> usize {
        match self.v90.as_ref() {
            Some(m) => m.pending_bits(),
            None => self.v34.pending_bits(),
        }
    }

    /// Whether there is anything to send bits into.
    pub fn accepts_bits(&self) -> bool {
        match self.v90.as_ref() {
            Some(m) => matches!(m.status(), analogue::Status::Connected { .. }),
            None => self.v34.accepts_bits(),
        }
    }

    /// Whether the far end's data signal is there.
    pub fn carrier(&self) -> bool {
        match self.v90.as_ref() {
            Some(m) => m.carrier(),
            None => self.v34.carrier(),
        }
    }

    /// Start a full retrain (9.5.2.1): back through V.90's phase 2. False if
    /// there is no call to retrain.
    pub fn retrain(&mut self) -> bool {
        match self.v90.as_mut() {
            Some(m) => {
                m.start_retrain();
                true
            }
            None => self.v34.retrain(),
        }
    }

    /// Carry the start-up one sample further.
    pub fn step(&mut self, line: f64) -> f64 {
        if let Some(m) = self.v90.as_mut() {
            let out = m.step(line);
            self.notes.extend(m.take_notes());
            if m.take_retrain() {
                // Initial retrains, including requests from the digital
                // peer, must count toward the analogue fallback decision.
                // Established calls keep their separate retrain behaviour.
                if !self.connected_once {
                    self.failed_starts += 1;
                }
                self.back_to_phase2();
                if !self.connected_once && self.failed_starts > V90_RETRAINS {
                    self.notes.push("V.34 selected after unsuccessful V.90 retrains".into());
                    self.v34.decline_pcm();
                }
                return out;
            }
            match m.status() {
                analogue::Status::Connected { .. } => {
                    self.connected_once = true;
                    self.failed_starts = 0;
                }
                analogue::Status::Failed(why) => {
                    // 9.5.2.1: back to V.90's phase 2.
                    let hopeless = m.route().is_some() && m.choice().is_none();
                    self.last_failure = Some(why);
                    self.failed_starts += 1;
                    self.back_to_phase2();
                    if hopeless || self.failed_starts > V90_RETRAINS {
                        // 9.2.2.1.9: this time, V.34's INFO1a.
                        self.notes.push("V.34 next time round, not V.90".into());
                        self.v34.decline_pcm();
                    }
                }
                _ => {}
            }
            return out;
        }
        let out = self.v34.step(line);
        if matches!(self.v34.status(), v34::Status::Connected { .. }) {
            self.connected_once = true;
        }
        let p2 = self.v34.phase2();
        if p2.status() == phase2::Status::Done
            && self.v34.training().is_none()
            && let (Some(asked), Some(server), Some(info1d)) = (p2.info1a_pcm(), p2.far_info0d(), p2.info1c())
        {
            let ours_wide = true;
            let mut settings = analogue::Settings::new(&server, &info1d, &asked, p2.round_trip().unwrap_or(0.0), ours_wide);
            settings.v34_receive = p2.v34_receive_rate().unwrap_or(0);
            settings.pinned = self.pinned;
            // The call's first phase 2's, which every retrain's phase 2 is
            // handed on from (see [`phase2::Modem::again`]).
            settings.tone_b_level = p2.tone_b_level();
            self.v90 = Some(analogue::Modem::new(settings, self.fs));
        }
        out
    }
}

/// The digital modem's start-up, at the network's rate: a V.90 server, here
/// for the analogue modem to be tested against.
#[derive(Debug, Clone)]
pub struct Digital {
    law: Law,
    terminal_failure: Option<&'static str>,
    v34: v34::Modem,
    v90: Option<digital::Modem>,
    /// Phase 2 goes out through the codec like anything else, at the power
    /// INFO0d names; so does V.34, if that is what the call became.
    phase2_gain: f64,
    /// V.90 start-ups that have failed in a row.
    failed_starts: u32,
    /// V.92 PCM upstream start-ups that have failed in this call, one after
    /// another: a start-up that reaches data mode puts it back to none.
    pcm_failed: u32,
    /// Whether the start-up in hand has reached data mode.
    attempt_connected: bool,
    /// Why the last V.90 start-up failed, kept after the start-up that
    /// failed is put away: a start-up that retrains takes its reason with
    /// it otherwise, and the transcript is left with nothing to say.
    last_failure: Option<&'static str>,
    /// Lines for the transcript not yet taken (see [`Self::take_notes`]).
    notes: Vec<String>,
    /// Renegotiations in V.90 data modes a retrain has since replaced.
    renegotiations: u32,
    /// The line's round trip from the echo canceller, kept across retrains.
    line_round_trip: Option<f64>,
    /// The analogue modem's CPt-to-CP gap, kept across retrains (see
    /// [`digital::Modem::cpt_to_cp`]).
    cpt_to_cp: Option<f64>,
    habits: digital::Habits,
    /// Whether data mode has been reached, after which a start-up is a
    /// retrain or a renegotiation rather than the call being placed.
    connected_once: bool,
    /// U.S. Robotics x2, when the caller's marker asked for it (see
    /// [`Self::x2`]). At most one of this and `v90` is ever built.
    x2: Option<x2::server::Modem>,
    /// Whether this server answers as x2's, not as V.90's.
    offers_x2: bool,
    /// K56flex, when V.8 bis agreed it and phase 2's INFO1a said so (see
    /// [`Self::k56`]). At most one of this, `x2` and `v90` is built.
    k56: Option<k56::server::Modem>,
    /// Whether V.8 bis agreed K56flex, so that phase 2 offers it.
    offers_k56: bool,
    /// The client's MS handed our own block back ([`Self::for_echoed_block`]).
    k56_echoed: bool,
    /// K56flex retrains the client asked for in a row, and in all, and
    /// samples of data mode since the last.
    k56_retrains: u32,
    k56_total_retrains: u32,
    k56_data: u64,
    /// Renegotiations in K56flex data modes a retrain has since replaced.
    k56_renegotiations: u32,
    /// Whether K56flex retrained too many times in a row: the call is over.
    k56_failed: bool,
}

impl Digital {
    pub fn prime_initial_receiver(&mut self, history: impl IntoIterator<Item = f64>) {
        self.v34.prime_initial_receiver(history);
    }

    /// The line's round trip as the echo canceller measured it (see
    /// [`digital::Modem::set_line_round_trip`]); kept for later start-ups.
    pub fn set_line_round_trip(&mut self, seconds: f64) {
        self.line_round_trip = Some(seconds);
        if let Some(m) = self.v90.as_mut() {
            m.set_line_round_trip(seconds);
        }
    }

    /// Arm the data-mode A/B/C replay. See `digital::Modem::abc_arm`.
    pub fn abc_arm(&mut self, path: Vec<f64>, delay: usize, path_len: usize) {
        if let Some(m) = self.v90.as_mut() {
            m.abc_arm(path, delay, path_len);
        }
    }

    /// One data-mode sample for the replay receivers: `line` as it arrived and
    /// `reference` is our own transmit at that moment.
    pub fn abc_feed(&mut self, line: f64, reference: f64) {
        if let Some(m) = self.v90.as_mut() {
            m.abc_feed(line, reference);
        }
    }

    /// How many line samples the V.90 modem inside has been given.
    ///
    /// Read by the FFI so that it can put this modem's sample count and the
    /// call's on one clock. It had been assuming the V.90 modem was created at
    /// the instant it called `start_v90`, and on the 2026-09-26 21:45 call the
    /// two were 24 s and 194 698 samples apart, so the constellation points and
    /// the echo series were 194 698 samples out of step with each other and
    /// neither could be placed against the other at all. Reading the count back
    /// cannot drift: the offset is whatever it is at the moment it is taken.
    pub fn samples(&self) -> u64 {
        self.v90.as_ref().map_or(0, |m| m.now)
    }
}

impl Digital {
    /// Whether the far modem is known to be silent, which only this end's
    /// start-up knows: 9.3.1.6 has it silent through the DIL. The echo filter
    /// needs to be told rather than left to work it out from levels, because a
    /// line loud with this end's own transmission is loud in every window --
    /// so the one window in the call where the path can be learned is the one
    /// a level test would shut.
    pub fn far_end_silent(&self) -> bool {
        if let Some(m) = self.v90.as_ref() {
            m.far_end_silent()
        } else {
            self.v34.far_end_silent()
        }
    }

    pub fn new(info0d: Info0d) -> Self {
        let law = if info0d.a_law { Law::A } else { Law::Mu };
        // A full-scale sine is +3.17 dBm0 in G.711.
        let phase2_gain = 10f64.powf((info0d.nominal_dbm0() - 3.17) / 20.0);
        Self {
            law,
            terminal_failure: None,
            v34: v34::Modem::with_phase2(phase2::Modem::v90(Pcm::Digital(info0d), digital::FS), digital::FS).with_training_rate(16_000.0),
            v90: None,
            phase2_gain,
            failed_starts: 0,
            pcm_failed: 0,

            attempt_connected: false,
            last_failure: None,
            notes: Vec::new(),
            renegotiations: 0,
            line_round_trip: None,
            cpt_to_cp: None,
            habits: digital::Habits::default(),
            connected_once: false,
            x2: None,
            offers_x2: false,
            k56: None,
            offers_k56: false,
            k56_retrains: 0,
            k56_total_retrains: 0,
            k56_data: 0,
            k56_renegotiations: 0,
            k56_failed: false,
            k56_echoed: false,
        }
    }

    /// The server for a caller whose V.8 offered V.34 and no PCM, answering
    /// as V.34's answer modem with U.S. Robotics x2 on offer as well: an x2
    /// client's marker after this end's L1 makes the call x2's, and anything
    /// else leaves it V.34's (see [`phase2::Modem::answering_x2`]). x2 is
    /// mu-law only. (BinModem 5.5.0, ported 2026-11-25.)
    pub fn x2(info0d: Info0d) -> Self {
        let mut server = Self::new(info0d);
        server.v34 = v34::Modem::with_phase2(phase2::Modem::answering_x2(digital::FS), digital::FS)
            .with_training_rate(16_000.0);
        server.offers_x2 = true;
        server
    }

    /// The server after V.8 bis agreed K56flex: V.34's answer modem whose
    /// INFO1a says K56flex when the client's INFO1c accepts it, and V.34 if
    /// it does not. K56flex is mu-law only.
    pub fn k56(lead_in: f64) -> Self {
        let mut server = Self::new(super::server::ours());
        server.v34 = v34::Modem::with_phase2(
            phase2::Modem::answering_k56(digital::FS, lead_in),
            digital::FS,
        )
        .with_training_rate(16_000.0);
        server.offers_k56 = true;
        server
    }

    /// The client's MS handed our own block back
    /// ([`k56::ns::echoes_block`]).
    pub fn for_echoed_block(mut self, echoed: bool) -> Self {
        self.k56_echoed = echoed;
        self
    }

    /// Whether K56flex is on offer.
    pub fn offers_k56(&self) -> bool {
        self.offers_k56
    }

    /// K56flex's server, once the call is K56flex's.
    pub fn k56_server(&self) -> Option<&k56::server::Modem> {
        self.k56.as_ref()
    }

    /// Whether K56flex is what the call came to.
    pub fn is_k56(&self) -> bool {
        self.k56.is_some()
    }

    /// Whether x2 is on offer.
    pub fn offers_x2(&self) -> bool {
        self.offers_x2
    }

    /// x2's server, once the call is x2's.
    pub fn x2_server(&self) -> Option<&x2::server::Modem> {
        self.x2.as_ref()
    }

    /// Whether x2 is what the call came to.
    pub fn is_x2(&self) -> bool {
        self.x2.is_some()
    }

    /// Why the last V.90 start-up failed, kept after the start-up itself is
    /// put away (see the field).
    pub fn last_failure(&self) -> Option<&'static str> {
        self.last_failure
    }

    /// Lines for the transcript not yet taken (see [`Self::take_notes`]).
    pub fn take_notes(&mut self) -> Vec<String> {
        let mut notes = std::mem::take(&mut self.notes);
        notes.extend(self.k56.as_mut().map(k56::server::Modem::take_notes).unwrap_or_default());
        notes
    }

    /// Go about phase 3 this way.
    pub fn with_habits(mut self, habits: digital::Habits) -> Self {
        self.habits = habits;
        self
    }

    pub fn v34(&self) -> &v34::Modem {
        &self.v34
    }

    pub fn v90(&self) -> Option<&digital::Modem> {
        self.v90.as_ref()
    }

    /// Whether V.90 is what the call came to.
    pub fn is_v90(&self) -> bool {
        self.v90.is_some()
    }

    pub fn round_trip(&self) -> Option<f64> {
        self.v34.phase2().round_trip()
    }

    /// Whether there is anything to send bits into.
    pub fn accepts_bits(&self) -> bool {
        if let Some(m) = self.x2.as_ref() {
            return matches!(m.status(), x2::server::Status::Connected { .. });
        }
        if let Some(m) = self.k56.as_ref() {
            return matches!(m.status(), k56::server::Status::Connected { .. });
        }
        match self.v90.as_ref() {
            Some(m) => matches!(m.status(), digital::Status::Connected { .. }),
            None => self.v34.accepts_bits(),
        }
    }

    /// Whether the far end's data signal is there.
    pub fn carrier(&self) -> bool {
        if let Some(m) = self.x2.as_ref() {
            return !matches!(m.status(), x2::server::Status::Failed(_));
        }
        if self.k56_failed {
            return false;
        }
        if let Some(m) = self.k56.as_ref() {
            return !matches!(m.status(), k56::server::Status::Failed(_));
        }
        match self.v90.as_ref() {
            Some(m) => m.carrier(),
            None => self.v34.carrier(),
        }
    }

    /// Full retrains since the call began.
    pub fn retrains(&self) -> u32 {
        self.v34.retrains() + self.k56_total_retrains
    }

    /// Rate renegotiations and cleardowns since the call began, V.90's and
    /// V.34's.
    pub fn renegotiations(&self) -> u32 {
        self.x2.as_ref().map_or(0, x2::server::Modem::rate_changes)
            + self.k56_renegotiations
            + self.k56.as_ref().map_or(0, k56::server::Modem::renegotiations)
            + self.renegotiations + self.v90.as_ref().map_or(0, digital::Modem::renegotiations) + self.v34.renegotiations()
    }

    /// The analogue modem's last upstream symbol, for a scope.
    pub fn constellation_point(&self) -> Option<(f64, f64)> {
        if let Some(m) = self.x2.as_ref() {
            return m.last_point();
        }
        if let Some(m) = self.k56.as_ref() {
            return m.last_point();
        }
        match self.v90.as_ref() {
            Some(m) => m.last_point(),
            None => self.v34.constellation_point(),
        }
    }

    /// The largest coordinate the upstream's points reach, in the units of
    /// [`Self::constellation_point`].
    pub fn constellation_peak(&self) -> Option<f64> {
        if let Some(m) = self.x2.as_ref() {
            return Some(m.upstream_peak());
        }
        if let Some(m) = self.k56.as_ref() {
            return Some(m.upstream_peak());
        }
        match self.v90.as_ref() {
            Some(m) => Some(m.upstream_peak()),
            None => self.v34.constellation_peak(),
        }
    }

    /// Points the upstream is read against.
    pub fn constellation_size(&self) -> Option<usize> {
        if let Some(m) = self.x2.as_ref() {
            return Some(m.upstream_points());
        }
        if let Some(m) = self.k56.as_ref() {
            return Some(m.upstream_points());
        }
        match self.v90.as_ref() {
            Some(m) => Some(m.upstream_points()),
            None => self.v34.constellation_size(),
        }
    }

    pub fn status(&self) -> Status {
        if let Some(why) = self.terminal_failure {
            return Status::Failed(why);
        }
        if let Some(m) = self.x2.as_ref() {
            return match m.status() {
                x2::server::Status::Connected { downstream, upstream } => {
                    Status::Connected { transmit: downstream, receive: upstream }
                }
                x2::server::Status::Failed(why) => Status::Failed(why),
                // The client's rate change, with the call up.
                x2::server::Status::Running if self.connected_once => Status::Retraining,
                x2::server::Status::Running => Status::Running,
            };
        }
        if self.k56_failed {
            return Status::Failed("K56flex retrained too many times in a row");
        }
        if let Some(m) = self.k56.as_ref() {
            return match m.status() {
                k56::server::Status::Connected { downstream, upstream } => {
                    Status::Connected { transmit: downstream, receive: upstream }
                }
                k56::server::Status::Failed(why) => Status::Failed(why),
                // A renegotiation, with the call up.
                k56::server::Status::Running if self.connected_once => Status::Retraining,
                k56::server::Status::Running => Status::Running,
            };
        }
        match self.v90.as_ref().map(digital::Modem::status) {
            Some(digital::Status::Connected { downstream, upstream }) => {
                Status::Connected { transmit: downstream, receive: upstream }
            }
            Some(digital::Status::Failed(why)) => Status::Failed(why),
            Some(digital::Status::ClearedDown) => Status::ClearedDown,
            // A renegotiation, or phases 3 and 4 again after a retrain: the
            // call is still up, as the analogue modem's start-up says too.
            // Reported as the start-up it is, a renegotiation looked to the
            // modem above like a call with no carrier, and ended it.
            Some(digital::Status::Running) if self.connected_once => Status::Retraining,
            Some(digital::Status::Running) => Status::Running,
            None => match self.v34.status() {
                v34::Status::Connected { transmit, receive } => Status::Connected { transmit, receive },
                v34::Status::Failed(why) => Status::Failed(why),
                v34::Status::Retraining => Status::Retraining,
                v34::Status::ClearedDown => Status::ClearedDown,
                _ if self.connected_once => Status::Retraining,
                _ => Status::Running,
            },
        }
    }

    /// What a V.92 modem-on-hold exchange (9.10) in a retrain settled, once
    /// it has: the call goes on hold, back to phase 1, or ends.
    pub fn held(&self) -> Option<crate::v92::Held> {
        if self.v90.is_some() || self.x2.is_some() || self.k56.is_some() { None } else { self.v34.phase2().held() }
    }

    pub fn phase(&self) -> &'static str {
        if let Some(m) = self.x2.as_ref() {
            return m.phase();
        }
        if let Some(m) = self.k56.as_ref() {
            return m.phase();
        }
        match self.v90.as_ref() {
            Some(m) => m.phase(),
            None if self.v34.training().is_none() && self.v34.phase2().holding() => "V.92 modem-on-hold",
            None if self.v34.training().is_none() && self.offers_x2 => "V.34 phase 2 (x2 on offer)",
            None if self.v34.training().is_none() && self.offers_k56 => "V.34 phase 2 (K56flex on offer)",
            None if self.v34.training().is_none() => "V.90 phase 2",
            None => self.v34.phase(),
        }
    }

    pub fn take_bits(&mut self) -> Vec<bool> {
        if let Some(m) = self.x2.as_mut() {
            return m.take_bits();
        }
        if let Some(m) = self.k56.as_mut() {
            return m.take_bits();
        }
        match self.v90.as_mut() {
            Some(m) => m.take_bits(),
            None => self.v34.take_bits(),
        }
    }

    pub fn send_bits(&mut self, bits: &[bool]) {
        if let Some(m) = self.x2.as_mut() {
            m.send_bits(bits);
            return;
        }
        if let Some(m) = self.k56.as_mut() {
            m.send_bits(bits);
            return;
        }
        match self.v90.as_mut() {
            Some(m) => m.send_bits(bits),
            None => self.v34.send_bits(bits),
        }
    }

    pub fn pending_bits(&self) -> usize {
        if let Some(m) = self.x2.as_ref() {
            return m.pending_bits();
        }
        if let Some(m) = self.k56.as_ref() {
            return m.pending_bits();
        }
        match self.v90.as_ref() {
            Some(m) => m.pending_bits(),
            None => self.v34.pending_bits(),
        }
    }

    pub fn recover_upstream_framing(&mut self) -> bool {
        self.v90.as_mut().is_some_and(|m| m.recover_upstream_framing())
    }

    pub fn recover_upstream_rate(&mut self, current: u8) -> bool {
        self.v90.as_mut().is_some_and(|m| m.recover_upstream_rate(current))
    }

    /// Leave one downstream symbol out (V.92 PCM upstream data mode).
    pub fn slip_downstream(&mut self) -> bool {
        self.v90.as_mut().is_some_and(|m| m.slip_downstream())
    }

    /// Begin a rate renegotiation from this end (V.92 PCM upstream data mode).
    /// See `digital::Modem::set_echo_path`.
    pub fn set_echo_path(&mut self, locked: bool) {
        if let Some(m) = self.v90.as_mut() {
            m.set_echo_path(locked);
        }
    }

    pub fn renegotiate_pcm_up(&mut self, why: &str) -> bool {
        self.v90.as_mut().is_some_and(|m| m.renegotiate_pcm_up(why))
    }
    /// The last PCM-upstream rate renegotiation was the analogue modem's.
    pub fn renegotiated_by_peer(&self) -> bool {
        self.v90.as_ref().is_some_and(|m| m.renegotiated_by_peer())
    }
    /// The analogue modem silent before its S in phase 3, while this end
    /// sends TRN1d and Jd.
    pub fn awaiting_s(&self) -> bool {
        self.v90.as_ref().is_some_and(|m| m.awaiting_s())
    }

    /// Phase 3 from TRN1d to phase 4, where the echo canceller is judged.
    pub fn echo_judged(&self) -> bool {
        self.v90.as_ref().is_some_and(|m| m.echo_judged())
    }

    /// Full DIL collection window for the digital answerer's echo estimator.
    pub fn echo_training_window(&self) -> bool {
        if let Some(k) = self.k56.as_ref() {
            return k.far_end_silent();
        }
        self.v90.as_ref().map_or_else(|| self.v34.far_end_silent(), |m| m.echo_training_window()
            || (self.v34.phase2().v92_negotiated() && m.quick_echo_training_window()))
    }

    /// Received peer silence, distinct from beginning DIL transmission.
    /// Preserve earlier transmit references without fitting the peer's Ja.
    pub fn echo_training_settled(&self) -> bool {
        if let Some(k) = self.k56.as_ref() {
            return k.far_end_quiet();
        }
        self.v90.as_ref().map_or_else(|| self.v34.far_end_quiet(), |m|
            m.far_end_silent() || (self.v34.phase2().v92_negotiated() && m.quick_echo_training_window()))
    }
    /// V.92 capabilities and full probing, retaining the V.90 QAM upstream.
    pub fn with_v92(mut self) -> Self {
        let info0d=match self.v34.phase2().pcm() {
            Some(Pcm::Digital(d))=>d,
            _=>return self,
        };
        self.v34=v34::Modem::with_phase2(phase2::Modem::v92_digital(info0d,digital::FS),digital::FS)
            .with_training_rate(16_000.0);
        self
    }
    /// Start a full retrain (9.5.1.1).
    pub fn retrain(&mut self) -> bool {
        // x2's server starts neither a retrain nor a rate change: only the
        // client does.
        if self.x2.is_some() {
            return false;
        }
        match self.v90.as_mut() {
            Some(m) => {
                m.start_retrain();
                true
            }
            None => self.v34.retrain(),
        }
    }

    /// Renegotiate from data mode (9.6.1.1), asking the analogue modem to
    /// send no faster than `upstream`, a multiple of 2400.
    pub fn renegotiate(&mut self, upstream: u8) -> bool {
        if self.x2.is_some() {
            return false;
        }
        match self.v90.as_mut() {
            Some(m) => m.renegotiate(upstream),
            None => self.v34.renegotiate(upstream),
        }
    }

    /// End the call from data mode (9.7).
    pub fn clear_down(&mut self) -> bool {
        if self.x2.is_some() {
            return false;
        }
        match self.v90.as_mut() {
            Some(m) => m.clear_down(),
            None => self.v34.clear_down(),
        }
    }

    /// One network sample in, one out.
    pub fn step(&mut self, input: f64) -> f64 {
        if self.terminal_failure.is_some() {
            return 0.0;
        }
        if let Some(m) = self.x2.as_mut() {
            // Octets, at their own level.
            let out = m.step(input);
            if matches!(m.status(), x2::server::Status::Connected { .. }) {
                self.connected_once = true;
            }
            return out;
        }
        if self.k56_failed {
            return 0.0;
        }
        if let Some(m) = self.k56.as_mut() {
            // Octets, at their own level.
            let out = m.step(input);
            if matches!(m.status(), k56::server::Status::Connected { .. }) {
                self.connected_once = true;
                self.k56_data += 1;
                // Two seconds of data forget the retrains before.
                if self.k56_data as f64 > K56_FORGET * digital::FS {
                    self.k56_retrains = 0;
                }
            }
            if m.take_retrain() {
                // V.34 11.5: phase 2 again, and the whole training after it.
                self.notes.extend(m.take_notes());
                self.k56_renegotiations += m.renegotiations();
                self.k56 = None;
                self.k56_retrains += 1;
                self.k56_total_retrains += 1;
                self.k56_data = 0;
                if self.k56_retrains > K56_RETRAINS {
                    self.notes.push("K56flex: too many retrains in a row".to_owned());
                    self.k56_failed = true;
                } else {
                    if !self.connected_once && self.k56_retrains >= K56_STARTS {
                        self.notes.push("K56flex: no training came through; V.34 instead".to_owned());
                        self.v34.decline_k56();
                    }
                    self.v34.restart_phase2();
                }
            }
            return out;
        }
        if let Some(m) = self.v90.as_mut() {
            let out = m.step(input);
            self.notes.extend(m.take_trace());
            let failed = match m.status() {
                digital::Status::Failed(why) => Some(why),
                digital::Status::Connected { .. } => {
                    self.failed_starts = 0;
                    self.connected_once = true;
                    if !self.attempt_connected && m.pcm_upstream() {
                        self.pcm_failed = 0;
                    }
                    self.attempt_connected = true;
                    None
                }
                _ => None,
            };
            let retrain = m.take_retrain();
            // A deadline or a peer's tone A restarts an unsuccessful initial
            // handshake too. Count it toward fallback, rather than repeatedly
            // advertising PCM forever. Retrains of an established call remain
            // separate from failed initial starts.
            let unsuccessful_start = failed.or_else(|| {
                (retrain && !self.connected_once).then(|| m.retrain_why()).flatten()
            });
            if let Some(why) = unsuccessful_start {
                // The analogue modem selects V.90 or V.34 in INFO1a.
                // decline_pcm only changes the analogue side's choice; it
                // cannot force that choice from this digital server. Bound
                // failed starts without pretending a V.34 fallback happened.
                self.last_failure = Some(why);
                self.failed_starts += 1;
                if self.failed_starts > V90_RETRAINS {
                    // The analogue modem can reach its own retry limit on
                    // this same failure. Its V.34 selection arrives in the
                    // next INFO1a; ending the call here prevents that fallback.
                    self.notes.push("V.90 retry limit reached; waiting for the peer's V.34 selection in phase 2".into());
                }
            } else if retrain {
                // A retrain the start-up asked for itself: the analogue
                // modem's tone A, or a deadline that ran out. Said here
                // rather than kept, since the start-up goes back to phase 2.
                self.last_failure = m.retrain_why();
            }
            if (retrain || failed.is_some()) && m.pcm_upstream() && !self.attempt_connected {
                // V.92 9.2: a PCM upstream start-up that failed is not offered
                // again; the next INFO1d says V.90 upstream only.
                // It is offered again until it has failed PCM_ATTEMPTS
                // times running; the analogue modem may still pick V.34
                // upstream (Table 19) for itself before that. Counted after
                // data mode too: a call that had it and lost it otherwise
                // offered it for good, and the 2026-11-16 call 9 went through
                // start-up after start-up with no Ja until it was hung up.
                // A retrain out of data mode is not a failed start-up.
                self.pcm_failed += 1;
                let attempts = pcm_attempts();
                if self.pcm_failed >= attempts {
                    self.notes.push(format!("V.92 PCM upstream start-up failed {} times: not offered again this call", self.pcm_failed));
                    self.v34.decline_pcm_upstream();
                } else {
                    self.notes.push(format!("V.92 PCM upstream start-up failed ({} of {attempts}): offered again", self.pcm_failed));
                }
            }
            if retrain || failed.is_some() {
                self.renegotiations += m.renegotiations();
                if let Some(gap) = m.cpt_to_cp() {
                    self.cpt_to_cp = Some(gap);
                }
                self.v90 = None;
                self.attempt_connected = false;
                self.v34.restart_phase2();
            }
            return out;
        }
        let phase2_was_done = self.v34.phase2().status() == phase2::Status::Done;
        let out = self.v34.step(input);
        if matches!(self.v34.status(), v34::Status::Connected { .. }) {
            self.connected_once = true;
        }
        let p2 = self.v34.phase2();
        // K56flex's INFO1a gone: phase 3 on is K56flex's.
        if p2.status() == phase2::Status::Done
            && p2.k56_flagged()
            && let Some(info1a) = p2.info1a()
        {
            let settings = k56::server::Settings {
                band: crate::v34::qam::Band::new(info1a.call_to_answer, info1a.probed.high_carrier),
                top: k56::server::TOP,
                top_upstream: 14,
                round_trip: p2.round_trip().unwrap_or(0.0),
                echoed_block: self.k56_echoed,
                retrains: self.k56_retrains,
            };
            self.notes.push("K56flex: INFO1a said K56flex; the K56flex training follows".to_owned());
            self.k56 = Some(k56::server::Modem::new(settings));
            return 0.0;
        }
        // An x2 client's marker in place of its L2: phase 3 on is x2's.
        if p2.status() == phase2::Status::Done
            && let Some(marker) = p2.x2_marker()
        {
            let settings = x2::server::Settings { marker, round_trip: p2.round_trip().unwrap_or(0.0) };
            self.notes.push(format!("x2 client's marker {:02x}: the call is x2's", marker.body()));
            self.x2 = Some(x2::server::Modem::new(settings));
            return 0.0;
        }
        if !phase2_was_done && p2.status() == phase2::Status::Done {
            if p2.v92_negotiated() {
                self.notes.push(format!("V.92 capabilities negotiated; {} Phase 2; PCM upstream {}",
                    if p2.short_phase2() {"short"} else {"full"},
                    if p2.offers_pcm_upstream() && !p2.short_phase2() {"offered"} else {"not offered"}));
            }
            if p2.info1a().is_some() && p2.info1a_pcm().is_none() {
                // The fresh INFO1a selected V.34. An earlier V.90 timeout
                // does not describe this training engine or its later retries.
                self.last_failure = None;
            }
            if let Some(turn) = p2.far_turn() {
                self.notes.push(format!("phase 2: far end's turn {turn:.3} s, round trip {:.3} s", p2.round_trip().unwrap_or(0.0)));
            }
            self.notes.push(format!(
                "phase 2 selected {} (INFO1c={}, far capabilities={:?})",
                if p2.pcm_upstream_request().is_some() { "V.92 PCM upstream (Table 18)" }
                else if p2.info1a_pcm().is_some() && p2.v92_negotiated() { "V.92, V.34 upstream (Table 19)" }
                else if p2.info1a_pcm().is_some() { "V.90" } else { "V.34" },
                p2.info1c().is_some(),
                p2.far_capabilities(),
            ));
        }
        if p2.status() == phase2::Status::Done
            && self.v34.training().is_none()
            && let (Some(request), Some(info1d)) = (p2.pcm_upstream_request(), p2.info1c())
        {
            // V.92 Table 18: PCM in both directions.
            self.notes.push(format!(
                "V.92 PCM upstream asked for: filter sections {}, coefficients {}/{}, MD {}, UINFO {}",
                request.filter_sections, request.total_coefficient_limit, request.section_coefficient_limit,
                request.md_units, request.uinfo
            ));
            let asked = crate::v34::info::Info1aPcm {
                md_length: request.md_units,
                uinfo: request.uinfo,
                upstream: crate::v34::info::SymbolRate::S3200,
                frequency_offset: None,
            };
            let wide = p2.far_capabilities().is_some_and(|f| f.constellation_1664);
            let mut settings = digital::Settings::new(self.law, &info1d, &asked, p2.round_trip().unwrap_or(0.0), wide);
            settings.habits = self.habits;
            self.v90 = Some(digital::Modem::new_pcm_upstream(settings, request));
            return out * self.phase2_gain;
        }
        if p2.status() == phase2::Status::Done
            && self.v34.training().is_none()
            && let (Some(asked), Some(info1d)) = (p2.info1a_pcm(), p2.info1c())
        {
            if !self.connected_once && self.failed_starts > V90_RETRAINS {
                self.terminal_failure = Some("V.90 startup retry limit reached; peer did not select V.34");
                self.notes.push("V.90 retry limit reached; peer selected V.90 again instead of V.34".into());
                return out * self.phase2_gain;
            }
            let wide = p2.far_capabilities().is_some_and(|f| f.constellation_1664);
            let mut settings = digital::Settings::new(self.law, &info1d, &asked, p2.round_trip().unwrap_or(0.0), wide);
            settings.habits = self.habits;
            let mut modem = digital::Modem::new(settings);
            if let Some(trip) = self.line_round_trip {
                modem.set_line_round_trip(trip);
            }
            if let Some(gap) = self.cpt_to_cp {
                modem.set_cpt_to_cp(gap);
            }
            if self.failed_starts > 0 && !self.connected_once {
                modem.set_start_failed();
            }
            self.v90 = Some(modem);
        }
        // Everything that is not V.90's codewords goes out at that power:
        // phase 2, and V.34 if that is what the call became.
        out * self.phase2_gain
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;
    use crate::v34::info::{Info1aPcm, Info1c, SymbolRate};

    fn training() -> digital::Modem {
        let asked = Info1aPcm {
            md_length: 0, uinfo: 79, upstream: SymbolRate::S3200,
            frequency_offset: None,
        };
        digital::Modem::new(digital::Settings::new(
            Law::Mu, &Info1c::default(), &asked, 0.02, true,
        ))
    }

    #[test]
    fn repeated_initial_retrains_leave_phase2_open_for_the_v34_choice() {
        let mut end = Digital::new(crate::v90::server::ours());
        for attempt in 1..=V90_RETRAINS + 1 {
            end.v90 = Some(training());
            // No analogue S arrives: exercise the real startup deadline,
            // whose retrain previously bypassed the failed-start counter.
            for _ in 0..(20.0 * digital::FS) as usize {
                end.step(0.0);
                if end.v90.is_none() { break; }
            }
            assert_eq!(end.failed_starts, attempt);
            assert!(end.v90.is_none());
            assert!(!matches!(end.status(), Status::Failed(_)), "ended before the peer could send INFO1a");
            assert!(!end.notes.iter().any(|s| s.contains("V.34 next time")));
        }
    }

    fn final_selection(decline_pcm: bool) -> (Digital, Analogue, Vec<bool>, Vec<bool>) {
        use crate::v90::network::Network;
        let fs = 16_000.0;
        let mut end = Digital::new(crate::v90::server::ours());
        if !decline_pcm { end.failed_starts = V90_RETRAINS + 1; }
        if decline_pcm { end.last_failure = Some("previous V.90 training timeout"); }
        let mut peer = Analogue::new(fs);
        let mut initial_retrains = 0;
        let mut net = Network::new(Law::Mu, fs).with_delay(0.020, fs).with_noise(1e-5);
        let mut up = Vec::new();
        let mut armed = false;
        let down_bits: Vec<bool> = (0..256).map(|i| (i * 17 + i / 3) % 7 < 3).collect();
        let up_bits: Vec<bool> = (0..256).map(|i| (i * 13 + i / 5) % 11 < 5).collect();
        let mut received_down = Vec::new();
        let mut received_up = Vec::new();
        for _ in 0..(45.0 * digital::FS) as usize {
            let input = net.up(&up);
            up.clear();
            let out = end.step(input);
            for x in net.down(out) { up.push(peer.step(x)); }
            if decline_pcm && initial_retrains < V90_RETRAINS + 1
                && end.v90.is_some() && peer.v90.is_some() {
                // Both ends really exchanged phase 2. Ask for an initial
                // retrain before V.90 connects, retaining negotiated state.
                end.v90.as_mut().unwrap().start_retrain();
                peer.v90.as_mut().unwrap().start_retrain();
                initial_retrains += 1;
            }
            if end.v34.phase2().info1a().is_some() {
                assert!(end.v90.is_none(), "V.34 selection restarted V.90 training");
                assert!(end.last_failure.is_none(), "old V.90 failure leaked into V.34 training");
            }
            if matches!(end.status(), Status::Failed(_)) { break; }
            let at_end = end.take_bits();
            let at_peer = peer.take_bits();
            if armed {
                received_up.extend(at_end);
                received_down.extend(at_peer);
                if received_up.windows(up_bits.len()).any(|w| w == up_bits)
                    && received_down.windows(down_bits.len()).any(|w| w == down_bits) { break; }
            } else if matches!(end.status(), Status::Connected { .. })
                && matches!(peer.status(), Status::Connected { .. }) {
                armed = true;
                end.send_bits(&down_bits);
                peer.send_bits(&up_bits);
            }
        }
        (end, peer, received_down, received_up)
    }


    #[test]
    fn final_phase2_v34_selection_connects_and_carries_both_directions() {
        let (end, peer, down, up) = final_selection(true);
        assert!(matches!(end.status(), Status::Connected { .. }), "{:?}", end.status());
        assert!(matches!(peer.status(), Status::Connected { .. }), "{:?}", peer.status());
        assert!(!end.is_v90() && !peer.is_v90());
        let expected_down: Vec<bool> = (0..256).map(|i| (i * 17 + i / 3) % 7 < 3).collect();
        let expected_up: Vec<bool> = (0..256).map(|i| (i * 13 + i / 5) % 11 < 5).collect();
        assert!(down.windows(expected_down.len()).any(|w| w == expected_down));
        assert!(up.windows(expected_up.len()).any(|w| w == expected_up));
    }

    #[test]
    fn final_phase2_pcm_selection_still_bounds_failed_v90_starts() {
        let (end, _, _, _) = final_selection(false);
        assert_eq!(end.status(), Status::Failed("V.90 startup retry limit reached; peer did not select V.34"));
        assert!(end.v90.is_none(), "started another V.90 handshake after the retry limit");
        assert!(end.v34.phase2().info1a_pcm().is_some(), "failed before receiving the peer's selection");
    }

    #[test]
    fn established_call_retrain_does_not_consume_startup_budget() {
        let mut end = Digital::new(crate::v90::server::ours());
        end.connected_once = true;
        let mut modem = training();
        modem.start_retrain();
        end.v90 = Some(modem);
        end.step(0.0);
        assert_eq!(end.failed_starts, 0);
        assert!(end.v90.is_none());
    }

    fn pcm_training() -> digital::Modem {
        let asked = Info1aPcm {
            md_length: 0, uinfo: 79, upstream: SymbolRate::S3200,
            frequency_offset: None,
        };
        let request = crate::v92::PcmUpstreamRequest {
            filter_sections: 0, total_coefficient_limit: 192,
            section_coefficient_limit: 128, md_units: 0, uinfo: 79,
        };
        digital::Modem::new_pcm_upstream(digital::Settings::new(
            Law::Mu, &Info1c::default(), &asked, 0.02, true,
        ), request)
    }

    #[test]
    fn pcm_upstream_start_ups_failing_after_data_mode_stop_being_offered() {
        // 2026-11-16 call 9: data mode for four minutes, a retrain, then
        // start-up after start-up with no Ja from the analogue modem, PCM
        // upstream offered every time, until the caller hung up.
        let mut end = Digital::new(crate::v90::server::ours());
        end.connected_once = true;
        for _ in 0..PCM_ATTEMPTS {
            let mut modem = pcm_training();
            modem.start_retrain();
            end.v90 = Some(modem);
            end.step(0.0);
            assert!(end.v90.is_none());
        }
        assert_eq!(end.pcm_failed, PCM_ATTEMPTS);
        assert!(end.notes.iter().any(|n| n.contains("not offered again this call")), "{:?}", end.notes);
    }

    #[test]
    fn a_pcm_upstream_retrain_out_of_data_mode_is_not_a_failed_start_up() {
        let mut end = Digital::new(crate::v90::server::ours());
        end.connected_once = true;
        let mut modem = pcm_training();
        modem.start_retrain();
        end.v90 = Some(modem);
        end.attempt_connected = true;   // this start-up reached data mode
        end.step(0.0);
        assert_eq!(end.pcm_failed, 0);
        assert!(!end.attempt_connected, "the next start-up starts unconnected");
    }

    #[test]
    fn established_analogue_retrain_does_not_select_fallback() {
        let mut peer = Analogue::new(16_000.0);
        peer.connected_once = true;
        let asked = Info1aPcm { md_length: 0, uinfo: 79,
            upstream: SymbolRate::S3200, frequency_offset: None };
        let mut modem = analogue::Modem::new(analogue::Settings::new(
            &crate::v90::server::ours(), &Info1c::default(), &asked, 0.02, true,
        ), 16_000.0);
        modem.start_retrain();
        peer.v90 = Some(modem);
        peer.step(0.0);
        assert_eq!(peer.failed_starts, 0);
        assert!(peer.v90.is_none());
        assert!(!peer.notes.iter().any(|n| n.contains("V.34 selected")));
    }
}
