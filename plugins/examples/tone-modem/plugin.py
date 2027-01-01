"""A modem of our own. The caller sends 600 Hz (1) and 900 Hz (0), and the
server 1800 Hz (1) and 2100 Hz (0), at 300 bit/s with a start and a stop bit
around each byte. A caller who holds 600 Hz for half a second is one of ours.

dial.py is the other end."""
import array
import math

RATE, BAUD = 8000, 300
BIT = RATE / BAUD
CALLER, SERVER = (900, 600), (2100, 1800)       # the tones of 0 and 1


class Receiver:
    """Which of two tones is there, and the bytes that they carry."""

    def __init__(self, tones):
        self.at, self.size = 0, round(BIT)
        # Both tones are multiples of 100 Hz: 80 samples and they begin again.
        self.waves = [[[wave(2 * math.pi * hz * k / RATE) for k in range(80)] for wave in (math.cos, math.sin)] for hz in tones]
        self.past = [[[0.0] * self.size for _ in range(2)] for _ in tones]
        self.sums = [[0.0, 0.0] for _ in tones]
        self.power, self.energy = [0.0] * self.size, 0.0
        self.held = 0                   # samples of a steady 1
        self.timer, self.bits, self.byte = None, 0, 0

    def sample(self, x):
        """One sample; gives a byte when one is complete."""
        slot, k = self.at % self.size, self.at % 80
        self.at += 1
        strength = []
        for waves, past, sums in zip(self.waves, self.past, self.sums):
            for i in (0, 1):
                new = x * waves[i][k]
                sums[i] += new - past[i][slot]
                past[i][slot] = new
            strength.append(sums[0] * sums[0] + sums[1] * sums[1])
        self.energy += x * x - self.power[slot]
        self.power[slot] = x * x
        # A clean tone has all the energy: size / 2 times it, squared sums.
        there = self.energy > self.size * 100 ** 2 and max(strength) > self.energy * self.size * 0.3
        one = strength[1] >= strength[0] or not there
        self.held = self.held + 1 if there and one else 0
        if self.timer is None:
            if not one:                 # a start bit: look at its middle
                self.timer, self.bits, self.byte = BIT / 2, -1, 0
            return None
        self.timer -= 1
        if self.timer > 0:
            return None
        self.timer += BIT
        if self.bits < 0:
            if one:                     # not a start bit after all
                self.timer = None
            else:
                self.bits = 0
            return None
        if self.bits < 8:
            self.byte |= one << self.bits
            self.bits += 1
            return None
        self.timer = None
        return self.byte if one else None


class Sender:
    def __init__(self, tones):
        self.tones, self.angle, self.left, self.bits = tones, 0.0, 0.0, []

    def samples(self, n, more):
        """n samples; more() gives the next byte, or None."""
        out = array.array("h")
        for _ in range(n):
            if self.left <= 0:
                if not self.bits:
                    byte = more()
                    self.bits = [1] if byte is None else [0] + [byte >> i & 1 for i in range(8)] + [1]
                self.bit = self.bits.pop(0)
                self.left += BIT
            self.left -= 1
            self.angle = (self.angle + 2 * math.pi * self.tones[self.bit] / RATE) % (2 * math.pi)
            out.append(round(8000 * math.sin(self.angle)))
        return out


class Modem:
    def __init__(self, call, plugin):
        self.call, self.plugin = call, plugin
        self.receiver, self.sender = Receiver(CALLER), Sender(SERVER)
        self.sent = self.quiet = 0
        self.up = False

    def listen(self, samples):
        """Every 20 ms of a call that nobody has recognised yet. True takes it."""
        for x in samples:
            self.receiver.sample(x)
        return self.receiver.held >= RATE / 2

    def audio(self, samples):
        """From then on: the caller's sound in, the server's sound out."""
        for x in samples:
            byte = self.receiver.sample(x)
            if byte is not None and self.up:
                self.call.received(bytes([byte]))
        self.sent += len(samples)
        if not self.up and self.sent >= RATE:   # a second of our 1 for the caller to hear
            self.up = True
            self.call.connected("Tone modem 300", BAUD, BAUD)
        self.quiet = 0 if self.receiver.energy > 1e5 else self.quiet + len(samples)
        if self.quiet > RATE:
            self.call.hang_up()
        return self.sender.samples(len(samples), self.next_byte)

    def next_byte(self):
        byte = self.call.to_send(1)
        return byte[0] if byte else None
