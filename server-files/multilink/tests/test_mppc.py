import os, random, sys
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import mppc


def roundtrip(packets):
    c, d = mppc.Compressor(), mppc.Decompressor()
    for p in packets:
        assert d.decompress(c.compress(p)) == p
    return c


def test_text_compresses_and_comes_back():
    page = b'<html><head><title>Hello</title></head><body>' + b'<p>the same paragraph again</p>' * 40 + b'</body></html>'
    c = roundtrip([page[i:i + 1400] for i in range(0, len(page), 1400)])
    assert c.wire * 3 < c.plain, (c.plain, c.wire)


def test_every_byte_value_and_both_literal_forms():
    roundtrip([bytes(range(256)), bytes(range(255, -1, -1)) * 3])


def test_random_data_goes_uncompressed_and_the_next_still_reads():
    r = random.Random(1)
    noise = bytes(r.randrange(256) for _ in range(1400))
    c, d = mppc.Compressor(), mppc.Decompressor()
    for p in (b'abc' * 100, noise, b'abc' * 100, noise, b'hello hello hello hello'):
        w = c.compress(p)
        if p is noise:
            assert not int.from_bytes(w[:2], 'big') & mppc.FLAG_C
        assert d.decompress(w) == p


def test_history_wraps_to_the_front():
    r = random.Random(2)
    words = [bytes(r.choice(b'abcdefgh') for _ in range(r.randrange(3, 9))) for _ in range(200)]
    packets = [b' '.join(r.choice(words) for _ in range(250))[:1500] for _ in range(40)]
    c = roundtrip(packets)          # 40 x 1500 is well past 8192
    assert c.wire < c.plain


def test_long_matches_use_every_length_class():
    for n in (3, 4, 7, 8, 15, 16, 31, 63, 64, 127, 128, 255, 511, 1023, 2047, 3990):
        p = b'xyz' + b'Q' * n + b'xyz' + b'Q' * n
        roundtrip([p])


def test_far_offsets_in_each_class():
    r = random.Random(3)
    for gap in (1, 60, 63, 64, 300, 319, 320, 5000, 8000):
        filler = bytes(r.randrange(256) for _ in range(gap))
        roundtrip([b'MARKER!!' + filler + b'MARKER!!'])


def test_a_lost_packet_is_noticed_and_a_flushed_one_recovers():
    c, d = mppc.Compressor(), mppc.Decompressor()
    d.decompress(c.compress(b'first packet first packet'))
    c.compress(b'lost lost lost lost lost lost lost')   # never arrives
    try:
        d.decompress(c.compress(b'third third third third third'))
        assert False, 'a gap in the count went unnoticed'
    except mppc.Error:
        pass
    c.reset()                                       # what a Reset-Request asks
    assert d.decompress(c.compress(b'after the reset')) == b'after the reset'


def test_the_first_packet_needs_no_flush_flag():
    # Windows opens with B and C, count 0 (2026-12-23): refused until then,
    # which cost the packet and a reset round trip.
    c = mppc.Compressor()
    c.flush_next = False
    w = c.compress(b'first packet first packet first packet')
    assert w[0] & 0x80 == 0 and w[0] & 0x20
    w = bytes([w[0] | 0x40]) + w[1:]
    assert mppc.Decompressor().decompress(w) == b'first packet first packet first packet'
    # One that did miss the start still asks for a flush.
    late = c.compress(b'second packet first packet second packet')
    try:
        mppc.Decompressor().decompress(late)
    except mppc.Error:
        pass
    else:
        assert False, 'read a packet from the middle of a stream'


def test_a_known_stream_decodes():
    # Built by hand from RFC 2118's tables: "ab" literal, then a copy of
    # offset 2 length 4 ("abab"), then 0xff literal; A|B|C, count 0.
    bits = '0' + '1100001' + '0' + '1100010' + '1111' + '000010' + '10' + '00' + '10' + '1111111'
    bits += '0' * (-len(bits) % 8)
    body = bytes(int(bits[i:i + 8], 2) for i in range(0, len(bits), 8))
    head = (mppc.FLAG_A | mppc.FLAG_B | mppc.FLAG_C).to_bytes(2, 'big')
    assert mppc.Decompressor().decompress(head + body) == b'ababab\xff'


class RingCompressor(mppc.Compressor):
    """What Windows does: on a move to the front it keeps the old history and
    goes on matching against it, across the end of the ring."""

    def __init__(self):
        super().__init__()
        self.total = 0          # bytes in the history since the last flush
        self.wrapped_copies = 0

    def compress(self, packet):
        flags = 0
        if self.flush_next:
            flags = mppc.FLAG_A | mppc.FLAG_B
            self.hist, self.pos, self.total = bytearray(mppc.HISTORY), 0, 0
            self.flush_next = False
        if self.pos + len(packet) > mppc.HISTORY:
            flags |= mppc.FLAG_B
            self.pos = 0
        bits, i, ring = mppc._Bits(), 0, bytearray(self.hist)
        while i < len(packet):
            best, best_off = 0, 0
            at = self.pos + i
            for off in list(range(1, 200)) + list(range(200, mppc.HISTORY, 7)):
                if off > at and self.total < mppc.HISTORY:
                    break
                trial, n = {}, 0
                while i + n < len(packet):
                    src = (at - off + n) % mppc.HISTORY
                    if trial.get(src, ring[src]) != packet[i + n]:
                        break
                    trial[at + n] = packet[i + n]
                    n += 1
                if n > best:
                    best, best_off = n, off
            if best >= 3:
                mppc._put_copy(bits, best_off, best)
                self.wrapped_copies += best_off > at
            else:
                best = 1
                mppc._put_literal(bits, packet[i])
            ring[at:at + best] = packet[i:i + best]
            i += best
        self.hist = ring
        self.pos += len(packet)
        if flags & mppc.FLAG_B and not flags & mppc.FLAG_A:
            self.total = mppc.HISTORY
        count, self.count = self.count, (self.count + 1) & mppc.COUNT_MASK
        return (flags | mppc.FLAG_C | count).to_bytes(2, 'big') + bits.done()


def ack_stream(seed, count):
    """TCP-like packets: nearly the same header again and again, some data."""
    r = random.Random(seed)
    head = bytearray(b'\x00\x21\x45\x00\x00\x28' + bytes(r.randrange(256) for _ in range(36)))
    for n in range(count):
        head[6:8] = n.to_bytes(2, 'big')
        head[12:14] = bytes(r.randrange(256) for _ in range(2))
        body = bytes(r.choice(b'GET /abcdef') for _ in range(r.choice((0, 0, 0, 30, 300))))
        yield bytes(head) + body


def test_copies_reach_back_over_the_end_after_a_move_to_the_front():
    # 2026-12-25: 14 of a Windows caller's packets were thrown away for this.
    c, d = RingCompressor(), mppc.Decompressor()
    for p in ack_stream(4, 400):
        assert d.decompress(c.compress(p)) == p
    assert c.wrapped_copies > 5


def test_a_copy_may_run_across_the_end_of_the_ring():
    d = mppc.Decompressor()
    c = mppc.Compressor()
    d.decompress(c.compress(b'-' * (mppc.HISTORY - 4) + b'WXYZ'))
    bits = mppc._Bits()
    mppc._put_copy(bits, 4, 10)         # WXYZ, then on into its own output
    w = (mppc.FLAG_B | mppc.FLAG_C | 1).to_bytes(2, 'big') + bits.done()
    assert d.decompress(w) == b'WXYZWXYZWX'


def test_offsets_that_cannot_be_are_still_refused():
    for off in (0, mppc.HISTORY, mppc.HISTORY + 100):
        bits = mppc._Bits()
        mppc._put_copy(bits, off, 5)
        w = (mppc.FLAG_A | mppc.FLAG_B | mppc.FLAG_C).to_bytes(2, 'big') + bits.done()
        try:
            mppc.Decompressor().decompress(w)
        except mppc.Error:
            continue
        assert False, f'offset {off} was accepted'
