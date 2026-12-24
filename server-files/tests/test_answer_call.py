"""scripts/answer-call.py: who gets the BBS, who gets PPP, and how a call ends."""
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import time

import pytest

ROOT = Path(__file__).resolve().parents[2]
FRAME = b"\x7e\xff\x7d\x23\xc0\x21"


class Call:
    def __init__(self, folder, service, bbs=None):
        for name in ("answer-call.py", "example-bbs.py"):
            shutil.copy(ROOT / "scripts" / name, folder)
        (folder / "ppp-slirp.py").write_text(
            "import os, sys\nos.write(45, b'PPP:' + os.read(45, 99) + ' '.join(sys.argv[1:]).encode())\n")
        program = folder / "example-bbs.py"
        if bbs is not None:
            program = folder / "own.py"
            program.write_text(bbs)
        self.end, other = socket.socketpair()
        self.end.settimeout(9)
        fd = other.fileno()
        self.log = open(folder / "log", "w+")
        self.process = subprocess.Popen(
            [folder / "answer-call.py", "pty", "noauth"], stdout=self.log, stderr=self.log, close_fds=False,
            preexec_fn=lambda: (os.dup2(fd, 45, inheritable=True),
                                signal.signal(signal.SIGCHLD, signal.SIG_IGN)),     # as the modem does
            env={**os.environ, "V90_SERVICE": service, "BBS_PROGRAM": str(program), "PPP_PASSWORD": "secret"})
        other.close()

    def until(self, words):
        got = b""
        while words not in got:
            more = self.end.recv(999)
            assert more, (got, self.text())
            got += more
        return got

    def text(self):
        self.log.seek(0)
        return self.log.read()


@pytest.fixture
def call(tmp_path):
    calls = []

    def make(*a, **k):
        calls.append(Call(tmp_path, *a, **k))
        return calls[-1]
    yield make
    for c in calls:
        c.end.close()
        c.process.kill()
        c.process.wait()


def test_a_computer_gets_ppp_with_its_first_frame(call):
    c = call("both")
    c.end.sendall(FRAME[:1])
    time.sleep(0.3)
    c.end.sendall(FRAME[1:])
    assert c.until(b"noauth") == b"PPP:" + FRAME + b"pty noauth"


def test_a_person_gets_the_bbs_and_can_go_online(call, tmp_path):
    c = call("both")
    start = time.monotonic()
    c.end.sendall(b"\r")
    c.until(b"name? ")
    assert time.monotonic() - start < 3
    c.end.sendall(b"Ann\r")
    assert b"internet" in c.until(b"choice: ")
    c.end.sendall(b"g\r")
    c.until(b"nothing): ")
    c.end.sendall(b"hi \x1b\x07there\r")
    c.until(b"choice: ")
    assert (tmp_path / "guestbook.txt").read_text().endswith("Ann: hi there\n")
    c.end.sendall(b"i\r")
    c.until(b"now.")
    c.end.sendall(FRAME)
    assert b"PPP:" + FRAME in c.until(b"noauth")


def test_someone_who_waits_gets_the_bbs(call):
    call("both").until(b"name? ")


def test_bbs_only_has_no_internet(call):
    c = call("bbs")
    c.until(b"name? ")
    c.end.sendall(b"Ann\r")
    assert b"internet" not in c.until(b"choice: ")
    c.end.sendall(b"x\r")
    c.until(b"again!\r\n")
    time.sleep(1)
    assert c.process.poll() is None         # the last words are still on the line
    assert c.process.wait(6) == 0


def test_bbs_only_ignores_exit_code_10(call):
    c = call("bbs", "raise SystemExit(10)")
    assert c.end.recv(99) == b""


def test_ppp_only(call):
    c = call("ppp")
    c.end.sendall(b"x")
    assert c.until(b"noauth").startswith(b"PPP:x")


def test_a_broken_bbs_says_so(call):
    c = call("bbs", "import os\nprint('PPP_PASSWORD' in os.environ)\n1/0")
    c.until(b"call again later")
    assert "ZeroDivisionError" in c.text() and "False" in c.text()


def test_hanging_up_ends_the_bbs(call):
    c = call("bbs", "import os, socket, time\ns = socket.socket(fileno=45)\n"
                    "s.sendall(b'%d.' % os.getpid())\ntime.sleep(60)")
    bbs = int(c.until(b".")[:-1])
    c.process.send_signal(signal.SIGTERM)
    c.process.wait(2)
    time.sleep(0.1)
    with pytest.raises(ProcessLookupError):
        os.kill(bbs, 0)


def test_the_guide_shows_the_example():
    assert (ROOT / "scripts/example-bbs.py").read_text() in (ROOT / "docs/make-a-bbs.md").read_text()
