"""The pacer handing a fax to faxd mid-call, and the calling-tone detector.

Run: python3 -m pytest server-files/tests/test_fax_switch.py -q   (about 15 s)
"""
import importlib.util, math, os, random, socket, struct, sys, tempfile, threading, time, pathlib
import uuid as uuidlib

HERE = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(HERE))
from cng_detect import CngDetector  # noqa: E402

AUDIO, UUID, HANGUP = 0x10, 0x01, 0x00


def frame(kind, body=b''):
    return struct.pack('!BH', kind, len(body)) + body


def tone(f, ms, amp=6000, phase=0):
    return [int(amp * math.sin(2 * math.pi * f * (phase + i) / 8000)) for i in range(int(8 * ms))]


def detects(samples):
    """Seconds into the audio at which a burst is reported, or None."""
    d = CngDetector()
    samples = samples + [0] * (-len(samples) % 160)
    for i in range(0, len(samples), 160):
        if d.feed(struct.pack('<160h', *samples[i:i + 160])):
            return i / 8000
    return None


def quiet(ms):
    return [int(random.gauss(0, 30)) for _ in range(int(8 * ms))]


def test_a_calling_tone_burst_is_heard():
    at = detects(quiet(300) + tone(1100, 500) + quiet(1000))
    assert at is not None and 0.8 < at < 1.2, at


def test_a_quiet_calling_tone_is_heard():
    assert detects(quiet(300) + tone(1100, 500, amp=300) + quiet(1000)) is not None


def test_a_continuous_1100_hz_tone_is_no_calling_tone():
    assert detects(tone(1100, 3000) + quiet(1000)) is None


def test_bell_103_and_v21_tones_are_no_calling_tone():
    assert detects(tone(1070, 500) + quiet(1000)) is None
    assert detects(tone(1270, 3000) + quiet(1000)) is None
    random.seed(1)
    fsk, ph = [], 0.0
    for _ in range(300):                       # V.21 FSK at 300 baud
        f = random.choice([980, 1180])
        for _ in range(27):
            ph += 2 * math.pi * f / 8000
            fsk.append(int(6000 * math.sin(ph)))
    assert detects(fsk + quiet(1000)) is None


class FakeFaxd:
    """Listens like faxd: notes the UUID, answers each audio frame with one."""

    def __init__(self):
        self.srv = socket.socket()
        self.srv.bind(('127.0.0.1', 0))
        self.srv.listen(2)
        self.port = self.srv.getsockname()[1]
        self.uuid, self.frames = None, 0
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        c, _ = self.srv.accept()
        try:
            while True:
                hdr = c.recv(3, socket.MSG_WAITALL)
                if len(hdr) < 3:
                    return
                kind, ln = struct.unpack('!BH', hdr)
                body = c.recv(ln, socket.MSG_WAITALL) if ln else b''
                if kind == UUID:
                    self.uuid = body
                elif kind == AUDIO:
                    self.frames += 1
                    c.sendall(frame(AUDIO, b'\x22' * 320))
        except OSError:
            pass


def load_with_fax(faxd, marker, monitor):
    env = {'PACE_TX_LEAD': '5', 'PACE_STEADY': '1', 'PACE_EXACT': '1', 'PACE_GAP_MS': '400',
           'PACE_FAX_TARGET': f'127.0.0.1:{faxd.port}', 'PACE_FAX_MARKER': marker, 'PACE_MONITOR': monitor}
    old = {k: os.environ.get(k) for k in env}
    os.environ.update(env)
    try:
        spec = importlib.util.spec_from_file_location('audio_pace_fax', HERE / 'audio_pace.py')
        m = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(m)
    finally:
        for k, v in old.items():       # the other tests load the pacer without fax
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
    return m


def call_with(modem_rule, audio, seconds=4.0):
    """A call through the pacer: Asterisk sends `audio(n)` as frame n's
    samples, the modem answers each frame with one and acts on
    `modem_rule(n, sock)`. Returns what Asterisk heard, faxd and the Call."""
    tmp = tempfile.mkdtemp()
    marker = os.path.join(tmp, 'fax')
    faxd = FakeFaxd()
    m = load_with_fax(faxd, marker, tmp)
    uid = f'{int(time.time())}.42'
    rec = os.path.join(tmp, f'{uid}-caller.sln')
    open(rec, 'wb').close()
    ast_far, ast_near = socket.socketpair()
    modem_near, modem_far = socket.socketpair()
    call = m.Call(ast_near, modem_near, 'test')
    threading.Thread(target=call.run, daemon=True).start()
    heard = {'modem': 0, 'fax': 0, 'hangup': 0}

    def modem():
        n = 0
        try:
            while True:
                hdr = m.read_exact(modem_far, 3)
                if hdr is None:
                    return
                kind, ln = struct.unpack('!BH', hdr)
                body = m.read_exact(modem_far, ln) if ln else b''
                if kind != AUDIO:
                    continue
                n += 1
                modem_far.sendall(frame(AUDIO, b'\x11' * 320))
                if modem_rule(n, modem_far, marker):
                    return
        except OSError:
            pass

    def listen():
        try:
            while True:
                hdr = m.read_exact(ast_far, 3)
                if hdr is None:
                    return
                kind, ln = struct.unpack('!BH', hdr)
                body = m.read_exact(ast_far, ln) if ln else b''
                if kind == HANGUP:
                    heard['hangup'] += 1
                elif body[:1] == b'\x11':
                    heard['modem'] += 1
                elif body[:1] == b'\x22':
                    heard['fax'] += 1
        except OSError:
            pass

    threading.Thread(target=modem, daemon=True).start()
    threading.Thread(target=listen, daemon=True).start()
    ast_far.sendall(frame(UUID, bytes(15) + b'\x90'))
    t = time.monotonic()
    for n in range(int(seconds * 50)):
        if call.done.is_set():
            break
        try:
            ast_far.sendall(frame(AUDIO, struct.pack('<160h', *audio(n))))
        except OSError:
            break
        os.utime(rec)                                  # MixMonitor still writing it
        d = t + (n + 1) * 0.02 - time.monotonic()
        if d > 0:
            time.sleep(d)
    time.sleep(0.3)
    try:
        ast_far.sendall(frame(HANGUP))
    except OSError:
        pass
    call.done.wait(2)
    return heard, faxd, call, uid


def silent(n):
    return [0] * 160


def test_a_calling_tone_moves_the_call_to_faxd():
    def cng(n):                                         # a burst from 1.0 to 1.5 s
        return tone(1100, 20, phase=n * 160) if 50 <= n < 75 else [0] * 160
    heard, faxd, call, uid = call_with(lambda n, s, mk: False, cng)
    assert call.fax_why and 'CNG' in call.fax_why, call.fax_why
    assert faxd.frames > 50, f'faxd had {faxd.frames} frames'
    assert heard['fax'] > 50 and heard['hangup'] == 0, heard
    # faxd is told the call's own id, from the recording being written.
    a, b = uid.split('.')
    assert faxd.uuid == uuidlib.UUID(f'{a[:8]}-{a[8:10]}00-0000-0000-{int(b):012d}').bytes, faxd.uuid.hex()


def test_a_fax_left_by_the_modem_moves_the_call_without_hanging_up():
    def leave_fax(n, sock, marker):
        if n == 100:                                    # 2 s in: a fax's V.8 call menu
            open(marker, 'w').close()
            sock.sendall(frame(HANGUP))
            sock.close()
            return True
        return False
    heard, faxd, call, _ = call_with(leave_fax, silent)
    assert call.fax_why and 'V.8' in call.fax_why, call.fax_why
    assert faxd.frames > 50, f'faxd had {faxd.frames} frames'
    assert heard['hangup'] == 0, 'Asterisk was told to hang up a call faxd had'
    assert heard['fax'] > 50, heard


def test_a_modem_that_hangs_up_without_a_fax_ends_the_call():
    def hang_up(n, sock, marker):
        if n == 100:
            sock.sendall(frame(HANGUP))
            sock.close()
            return True
        return False
    heard, faxd, call, _ = call_with(hang_up, silent)
    assert call.fax_why is None and faxd.frames == 0
    assert heard['hangup'] == 1, heard
    assert call.done.is_set()
