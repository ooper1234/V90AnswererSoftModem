"""A fax machine's calling tone (CNG, T.30 4.2): 1100 Hz, 0.5 s on, 3 s off.

Fed the caller's audio 20 ms (160 samples, signed linear 8 kHz) at a time,
it says when one whole burst has been heard: a run of frames that are almost
all 1100 Hz for 0.4-0.7 s, with no such tone just before it and at least
0.2 s without it just after. A modem's tones are continuous or not at
1100 Hz: Bell 103's 1070/1270 and V.21's 980/1180 last far longer than a
burst when they are on, and FSK spreads its power off the one frequency.
Pure Python: the pacer's image has no numpy.
"""
import math
import struct

N = 160
_K = 2.0 * math.cos(2.0 * math.pi * 1100.0 / 8000.0)
PURITY = 0.70          # share of the frame's power at 1100 Hz
MIN_RMS = 60.0         # about -47 dBm0
MIN_ON, MAX_ON = 19, 36  # frames in the burst (0.38-0.72 s, partial edges included)
AFTER = 10             # frames without the tone after it


def purity(samples):
    s1 = s2 = 0.0
    e = 0.0
    k = _K
    for x in samples:
        s0 = x + k * s1 - s2
        s2 = s1
        s1 = s0
        e += x * x
    if e <= 0.0:
        return 0.0, 0.0
    p = s1 * s1 + s2 * s2 - k * s1 * s2
    return 2.0 * p / (N * e), math.sqrt(e / N)


class CngDetector:
    def __init__(self):
        self.on = 0          # tone frames in the current run
        self.holes = 0       # non-tone frames inside it
        self.off = 0         # non-tone frames since the run ended
        self.clean_before = True
        self.pending = 0     # length of a finished run waiting for its quiet after
        self.frames = 0

    def feed(self, payload):
        """payload: 320 bytes of signed linear. True once a burst is heard."""
        self.frames += 1
        if len(payload) != 2 * N:
            return False
        r, rms = purity(struct.unpack('<160h', payload))
        tone = r >= PURITY and rms >= MIN_RMS
        if tone:
            if self.pending:
                # Tone again before the quiet after: it was no burst.
                self.pending = 0
                self.clean_before = False
            if self.on and self.off:
                if self.off <= 1:
                    self.holes += 1
                else:
                    self.on = 0
                    self.holes = 0
            self.on += 1
            self.off = 0
            if self.on > MAX_ON:
                self.clean_before = False
            return False
        self.off += 1
        if self.on and self.off == 2:
            run = self.on
            if self.clean_before and MIN_ON <= run <= MAX_ON:
                self.pending = run
            self.on = 0
            self.holes = 0
            self.clean_before = True if self.off else self.clean_before
        if self.pending and self.off >= AFTER:
            self.pending = 0
            return True
        if not self.on and self.off >= AFTER:
            self.clean_before = True
        return False
