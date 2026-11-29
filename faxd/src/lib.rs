//! The V.90 server's fax answerer, as a library: one fax call fed 8 kHz
//! telephone audio a frame at a time, the pages it receives, and the files
//! they are written to.
//!
//! BinModem's answering fax runs at 16 kHz, the rate it is tested at; the line
//! is 8 kHz linear from Asterisk's AudioSocket. Each frame in gives exactly as
//! many samples out, so the call keeps the line's clock (the conversion's own
//! delay is filled with silence at the start).

use dsp::Resampler;
use fax::call::Phase;
use fax::page::{Page, Resolution};
use fax::pdf::Leaf;
use fax::picture::Picture;
use fax::t30::Modulation;
use modem::FaxCall;
use std::collections::VecDeque;

/// The line's rate: AudioSocket's signed linear.
pub const LINE_FS: f64 = 8_000.0;
/// The rate BinModem's fax runs at.
pub const FAX_FS: f64 = 16_000.0;

/// What this end offers besides V.34: every page modulation it has.
pub const MODULATIONS: [Modulation; 3] = [Modulation::V27ter, Modulation::V29, Modulation::V17];

/// One fax call, at either end.
#[derive(Debug)]
pub struct Session {
    call: FaxCall,
    up: Resampler,
    down: Resampler,
    scratch: Vec<f64>,
    out: VecDeque<f64>,
    pages: Vec<(usize, Page)>,
    /// Greyscale and colour pages (T.4 Annex E JPEG). Each also comes out
    /// as a page of ink and paper in `pages`, under the same number.
    pictures: Vec<(usize, Picture)>,
    drive: f64,
}

/// How loud to send, as a fraction of full scale. BinModem's fax peaks at
/// about 2.2 (V.34's primary channel), so full scale would clip it; its own
/// window drives the line at 0.1. 0.3 keeps those peaks at about two thirds of
/// full scale, roughly -13 dBm0 on average, near the server's modems.
/// `FAXD_DRIVE` overrides it.
pub fn default_drive() -> f64 {
    std::env::var("FAXD_DRIVE").ok().and_then(|v| v.parse().ok()).filter(|d: &f64| *d > 0.0 && *d <= 1.0).unwrap_or(0.3)
}

impl Session {
    /// The answering fax: V.34 half-duplex offered when `v34`, and error
    /// correction with JPEG (T.30 Annex E), so greyscale and colour pages can
    /// come as well as black and white. `FAXD_COLOUR=0` offers black and white
    /// only (and no error correction), as before.
    pub fn answer(identification: &str, v34: bool) -> Self {
        let colour = std::env::var("FAXD_COLOUR").map_or(true, |v| v != "0");
        let call = FaxCall::answer(FAX_FS, identification)
            .offering(&MODULATIONS)
            .with_v34(v34)
            .with_error_correction(colour)
            .with_colour(colour);
        Self::with(call)
    }

    /// A calling fax that sends pictures (greyscale or colour) where it can,
    /// for tests: `pages[n]` goes to a far end that reads no JPEG.
    pub fn originate_pictures(identification: &str, pages: Vec<Page>, pictures: Vec<Option<Picture>>, v34: bool) -> Self {
        let call = FaxCall::originate_pages(FAX_FS, identification, pages)
            .offering(&MODULATIONS)
            .with_v34(v34)
            .with_error_correction(true)
            .with_colour(true)
            .with_pictures(pictures);
        Self::with(call)
    }

    /// A calling fax with pages to send, for tests from the server's side.
    pub fn originate(identification: &str, pages: Vec<Page>, v34: bool) -> Self {
        let call = FaxCall::originate_pages(FAX_FS, identification, pages).offering(&MODULATIONS).with_v34(v34);
        Self::with(call)
    }

    fn with(call: FaxCall) -> Self {
        Self {
            call,
            up: Resampler::new(LINE_FS, FAX_FS),
            down: Resampler::new(FAX_FS, LINE_FS),
            scratch: Vec::new(),
            out: VecDeque::new(),
            pages: Vec::new(),
            pictures: Vec::new(),
            drive: default_drive(),
        }
    }

    /// One frame of the line in; the same number of samples out.
    pub fn frame(&mut self, input: &[i16]) -> Vec<i16> {
        for &s in input {
            self.scratch.clear();
            // In at full scale, as BinModem's SIP media hears a line
            // (sip/src/media.rs: a sample over 32768).
            self.up.process(f64::from(s) / 32768.0, &mut self.scratch);
            let fast: Vec<f64> = self.scratch.drain(..).map(|x| self.call.step(x)).collect();
            for y in fast {
                self.scratch.clear();
                self.down.process(y, &mut self.scratch);
                self.out.extend(self.scratch.iter().copied());
            }
        }
        while let Some(page) = self.call.take_received() {
            self.pages.push(page);
        }
        while let Some(picture) = self.call.take_received_picture() {
            self.pictures.push(picture);
        }
        (0..input.len())
            .map(|_| {
                let y = self.out.pop_front().unwrap_or(0.0) * self.drive * 32768.0;
                y.round().clamp(-32768.0, 32767.0) as i16
            })
            .collect()
    }

    pub fn phase(&self) -> Phase {
        self.call.phase()
    }

    /// The call has come to an end, one way or the other.
    pub fn ended(&self) -> bool {
        matches!(self.call.phase(), Phase::Done | Phase::Failed)
    }

    pub fn call(&self) -> &FaxCall {
        &self.call
    }

    pub fn call_mut(&mut self) -> &mut FaxCall {
        &mut self.call
    }

    /// Black and white pages received so far, numbered from 1 in the call.
    pub fn pages(&self) -> &[(usize, Page)] {
        &self.pages
    }

    /// Greyscale and colour pages received so far, numbered in the call.
    pub fn pictures(&self) -> &[(usize, Picture)] {
        &self.pictures
    }

    /// Every page of the call, in the order it came, as one PDF: black and
    /// white pages as T.6, greyscale and colour ones as the JPEG they arrived
    /// in (in place of their ink copy). `None` with no pages.
    pub fn pdf(&self) -> Option<Vec<u8>> {
        let mut leaves: Vec<(usize, Leaf<'_>)> = self
            .pages
            .iter()
            .filter(|(n, _)| !self.pictures.iter().any(|(m, _)| m == n))
            .map(|(n, p)| (*n, Leaf::Ink(&p.lines, p.resolution)))
            .chain(self.pictures.iter().map(|(n, p)| (*n, Leaf::Tone(p))))
            .collect();
        if leaves.is_empty() {
            return None;
        }
        leaves.sort_by_key(|(n, _)| *n);
        let leaves: Vec<Leaf<'_>> = leaves.into_iter().map(|(_, l)| l).collect();
        Some(fax::pdf::document_of(&leaves))
    }

    /// What became of the call, for the results file.
    pub fn results(&self) -> Vec<(&'static str, String)> {
        let c = &self.call;
        // Waiting for the far end to hang up, the last page already
        // confirmed: a sender that hangs up then (as most do) has sent its
        // fax, and the call is as good as done.
        let done = c.phase() == Phase::Done || c.phase() == Phase::AwaitingDisconnect;
        let extra = self.pictures.iter().filter(|(n, _)| !self.pages.iter().any(|(m, _)| m == n)).count();
        let received = self.pages.len() + extra;
        let status = if done && received > 0 {
            "SUCCESS"
        } else if c.phase() == Phase::Done {
            "NOPAGES"
        } else if c.phase() == Phase::Failed {
            "FAILED"
        } else {
            "HUNGUP"
        };
        let why = c.trouble().map(str::to_owned).unwrap_or_else(|| {
            if done { "OK".to_owned() } else { format!("ended in {}", c.phase_name()) }
        });
        // The engine first: the converter and the dialplan read it there.
        let mut rows = vec![
            ("engine", "binmodem".to_owned()),
            ("status", status.to_owned()),
            ("statusstr", clean(&why)),
            ("pages", received.to_string()),
        ];
        let colour = self.pictures.iter().filter(|(_, p)| p.is_colour()).count();
        if !self.pictures.is_empty() {
            rows.push(("colourpages", colour.to_string()));
            rows.push(("greypages", (self.pictures.len() - colour).to_string()));
        }
        let rate = c.primary_rate().unwrap_or(c.rate());
        if rate > 0 {
            rows.push(("rate", rate.to_string()));
        }
        if c.v34_agreed() {
            rows.push(("modulation", "V.34".to_owned()));
            if let Some(baud) = c.symbol_rate() {
                rows.push(("symbolrate", baud.to_string()));
            }
            if let Some(snr) = c.v34_snr_db() {
                rows.push(("snr", format!("{snr:.1}")));
            }
            // Control channel retrains (12.8/V.34), from either end, and
            // phase 3 recoveries (12.3.3).
            let (retrains, recoveries) = c.v34_retrains();
            rows.push(("retrains", retrains.to_string()));
            if recoveries > 0 {
                rows.push(("recoveries", recoveries.to_string()));
            }
            // Network dropouts in a page carrier, ridden through.
            if c.v34_dropouts() > 0 {
                rows.push(("dropouts", c.v34_dropouts().to_string()));
            }
        } else if rate > 0 {
            rows.push(("modulation", match c.speed().modulation {
                Modulation::V27ter => "V.27ter",
                Modulation::V29 => "V.29",
                Modulation::V17 => "V.17",
            }.to_owned()));
        }
        if let Some((_, p)) = self.pages.first() {
            rows.push(("resolution", match p.resolution {
                Resolution::Standard => "204x98",
                Resolution::Fine => "204x196",
            }.to_owned()));
        }
        if c.error_correction() {
            rows.push(("ecm", "1".to_owned()));
        }
        rows.push(("station", clean(c.identity())));
        rows
    }
}

/// Only what is safe in a one-line `key=value` file.
fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || " +.:_-()/,".contains(*c))
        .take(120)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The call id Asterisk names its files by (`${UNIQUEID}`, e.g.
/// `1795936806.1`), from the AudioSocket UUID the dialplan built of it:
/// `17959368-0600-0000-0000-000000000001` (the first ten digits, then the
/// sequence number in the last group).
pub fn call_id(uuid: &[u8; 16]) -> Option<String> {
    let hex: String = uuid.iter().map(|b| format!("{b:02x}")).collect();
    if !hex.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (epoch, pad, seq) = (&hex[0..10], &hex[10..12], &hex[20..32]);
    if pad != "00" || &hex[12..20] != "00000000" {
        return None;
    }
    let seq: u64 = seq.parse().ok()?;
    Some(format!("{epoch}.{seq}"))
}

/// Pages as one multi-page TIFF: uncompressed bilevel, ink as one
/// (WhiteIsZero), 204 dpi across and 98 or 196 down, as a fax is.
pub fn tiff(pages: &[Page]) -> Vec<u8> {
    let mut out: Vec<u8> = b"II*\0\0\0\0\0".to_vec();
    let mut link = 4usize; // where the offset of the next IFD goes
    let total = pages.len() as u32;
    for (n, page) in pages.iter().enumerate() {
        let width = fax::page::WIDTH as u32;
        let height = page.lines.len() as u32;
        let row = (width as usize).div_ceil(8);
        // The picture, a row at a time, most significant bit first.
        let strip = out.len() as u32;
        for line in &page.lines {
            let mut bytes = vec![0u8; row];
            for (x, &ink) in line.iter().take(width as usize).enumerate() {
                if ink {
                    bytes[x / 8] |= 0x80 >> (x % 8);
                }
            }
            out.extend_from_slice(&bytes);
        }
        let strip_len = out.len() as u32 - strip;
        // The two resolutions, as rationals.
        if out.len() % 2 == 1 {
            out.push(0);
        }
        let xres = out.len() as u32;
        out.extend_from_slice(&204u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        let yres = out.len() as u32;
        let dpi = match page.resolution {
            Resolution::Standard => 98u32,
            Resolution::Fine => 196,
        };
        out.extend_from_slice(&dpi.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        // The directory: tags in ascending order.
        let entries: Vec<(u16, u16, u32, u32)> = vec![
            (254, 4, 1, 2),                       // NewSubfileType: a page
            (256, 4, 1, width),                   // ImageWidth
            (257, 4, 1, height),                  // ImageLength
            (258, 3, 1, 1),                       // BitsPerSample
            (259, 3, 1, 1),                       // Compression: none
            (262, 3, 1, 0),                       // Photometric: WhiteIsZero
            (273, 4, 1, strip),                   // StripOffsets
            (277, 3, 1, 1),                       // SamplesPerPixel
            (278, 4, 1, height.max(1)),           // RowsPerStrip
            (279, 4, 1, strip_len),               // StripByteCounts
            (282, 5, 1, xres),                    // XResolution
            (283, 5, 1, yres),                    // YResolution
            (296, 3, 1, 2),                       // ResolutionUnit: inch
            (297, 3, 2, n as u32 | (total << 16)), // PageNumber: n, total
        ];
        let ifd = out.len() as u32;
        out[link..link + 4].copy_from_slice(&ifd.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        link = out.len();
        out.extend_from_slice(&0u32.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_id_comes_back_out_of_the_uuid_the_dialplan_made() {
        let uuid = [0x17, 0x95, 0x93, 0x68, 0x06, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0x23];
        assert_eq!(call_id(&uuid).as_deref(), Some("1795936806.123"));
        let modem = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x93];
        assert_eq!(call_id(&modem).as_deref(), Some("0000000000.93"));
        let random = [0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        assert_eq!(call_id(&random), None);
    }

    #[test]
    fn a_tiff_has_one_directory_per_page_and_the_ink_where_it_was() {
        let mut line = vec![false; fax::page::WIDTH];
        line[0] = true;
        line[9] = true;
        let pages = vec![
            Page { lines: vec![line.clone(), vec![false; fax::page::WIDTH]], resolution: Resolution::Fine },
            Page { lines: vec![line], resolution: Resolution::Standard },
        ];
        let t = tiff(&pages);
        assert_eq!(&t[0..4], b"II*\0");
        let u32_at = |i: usize| u32::from_le_bytes(t[i..i + 4].try_into().unwrap()) as usize;
        let u16_at = |i: usize| u16::from_le_bytes(t[i..i + 2].try_into().unwrap()) as usize;
        let mut ifd = u32_at(4);
        let mut seen = 0;
        while ifd != 0 {
            let n = u16_at(ifd);
            let tag = |want: u16| {
                (0..n).map(|k| ifd + 2 + 12 * k).find(|&e| u16_at(e) == want as usize).map(|e| u32_at(e + 8))
            };
            let strip = tag(273).unwrap();
            assert_eq!(t[strip], 0x80, "the first pel of the first row");
            assert_eq!(t[strip + 1], 0x40, "the tenth");
            assert_eq!(tag(256), Some(1728));
            seen += 1;
            ifd = u32_at(ifd + 2 + 12 * n);
        }
        assert_eq!(seen, 2);
    }
}
