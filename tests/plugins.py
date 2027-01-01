#!/usr/bin/env python3
"""Plugins: reading them, the callers' menu, events and the VM's serial port.

  python3 tests/plugins.py [build/sm_daemon]

With the daemon, also a whole call through the tone modem example."""
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile

ROOT = Path(__file__).resolve().parent.parent
EXAMPLES = ROOT / "plugins" / "examples"
RUN = ROOT / "scripts" / "v90_plugins.py"
DAEMON = Path(sys.argv.pop(1)).resolve() if len(sys.argv) > 1 and not sys.argv[1].startswith("-") else None
# What a PC sends first when it starts PPP.
LCP = bytes.fromhex("7eff7d23c0217d217d217d207d327d227d267d207d207d207d207d277d227d287d22") + b"\x12\x34\x7e"


class Test(unittest.TestCase):
    def setUp(self):
        self.top = Path(tempfile.mkdtemp())
        for name in ("plugins", "state", "data"):
            (self.top / name).mkdir()
        self.env = {**os.environ, "V90_PLUGINS": f"{self.top}/plugins", "V90_PLUGIN_STATE": f"{self.top}/state",
                    "V90_PLUGIN_DATA": f"{self.top}/data", "PPP_USERS_FILE": f"{self.top}/state/users.env"}
        self.running = []
        self.ahead = {}                 # read, but after what was waited for

    def tearDown(self):
        for p in self.running:
            p.terminate()
            p.wait()
            for pipe in (p.stdout, p.stderr):
                if pipe:
                    pipe.close()
        shutil.rmtree(self.top)

    def add(self, name, inside="", manifest=None, code=None):
        """Puts an example, or a plugin made here, in the folder as a zip."""
        path = self.top / "plugins" / f"{name}.zip"
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            if manifest is None:
                for f in (EXAMPLES / name).iterdir():
                    if f.is_file():
                        z.write(f, inside + f.name)
            else:
                z.writestr(inside + "plugin.json", json.dumps({"name": name, **manifest}))
                z.writestr(inside + "plugin.py", code or "")
        return path

    def settings(self, name, **values):
        (self.top / "state" / f"{name}.conf").write_text("".join(f"{k}={v}\n" for k, v in values.items()))

    def run_it(self, *args):
        return subprocess.run([sys.executable, str(RUN), *args], env=self.env, capture_output=True, text=True)

    def caller(self, **env):
        """ppp-slirp.py's part, with a stand-in for PPP that echoes in capitals."""
        ours, theirs = socket.socketpair()
        fd = theirs.fileno()
        code = (f"import sys,os,signal; sys.path.insert(0, {str(ROOT / 'scripts')!r})\n"
                "signal.signal(signal.SIGCHLD, signal.SIG_IGN)\n"
                f"import v90_plugins; v90_plugins.before_ppp({fd})\n"
                "assert signal.getsignal(signal.SIGCHLD) == signal.SIG_IGN\n"
                f"os.write({fd}, b'[PPP]'); os.write({fd}, os.read({fd}, 999))\n")
        p = subprocess.Popen([sys.executable, "-c", code], env={**self.env, **env}, pass_fds=(fd,),
                             stderr=subprocess.PIPE, text=True)
        self.running.append(p)
        theirs.close()
        ours.settimeout(20)
        self.addCleanup(ours.close)
        return ours, p

    def until(self, sock, text, limit=20):
        got, end = self.ahead.pop(sock, b""), time.time() + limit
        while text not in got:
            self.assertLess(time.time(), end, got)
            if select.select([sock], [], [], 0.5)[0]:
                data = sock.recv(4096)
                self.assertTrue(data, got)
                got += data
        at = got.index(text) + len(text)
        self.ahead[sock] = got[at:]
        return got[:at]

    # --- reading them

    def test_read_from_the_zip(self):
        self.add("guestbook")
        self.add("call-log", inside="call-log-main/")
        (self.top / "plugins/broken.zip").write_bytes(b"PK\3\4 half a file")
        (self.top / "plugins/notes.txt").write_text("not a plugin")
        shutil.copytree(EXAMPLES / "tone-modem", self.top / "plugins/tone-modem")
        self.add("evil", manifest={"name": "../../etc", "caller": True})
        self.add("escape", manifest={"title": "\x1b[2Jboo\x1fx", "events": ["ended"]})
        self.add("empty", manifest={})
        self.add("twin", manifest={"name": "guestbook", "caller": True})
        (self.top / "state/off").write_text("call-log\n")
        out = self.run_it("describe")
        self.assertEqual(out.returncode, 0, out.stderr)
        lines = [line.split("\x1f") for line in out.stdout.splitlines()]
        self.assertEqual({x[1]: x[2] for x in lines if x[0] == "plugin"},
                         {"guestbook": "on", "call-log": "off", "tone-modem": "on", "escape": "on"})
        bad = {x[1]: x[2] for x in lines if x[0] == "bad"}
        self.assertEqual(set(bad), {"broken.zip", "evil.zip", "empty.zip", "twin.zip"})
        self.assertNotIn("\x1b", out.stdout)
        self.assertIn(["page", "call-log", "last", "Show the last 20 calls"], lines)

    def test_page_and_module_in_the_zip(self):
        path = self.add("two", manifest={"menu": [{"id": "x"}], "settings": [
            {"key": "n", "type": "number", "default": 3}, {"key": "yes", "type": "yesno", "default": True}]},
            code="import helper\ndef page(name, p): print(helper.WORD, p.settings.n + 1, p.settings.yes, p.file('helper.py').read_text())")
        with zipfile.ZipFile(path, "a") as z:
            z.writestr("helper.py", "WORD = 'helped'")
        self.settings("two", n="41", yes="n")
        out = self.run_it("page", "two", "x")
        self.assertEqual(out.stdout.split(), ["helped", "42", "False", "WORD", "=", "'helped'"], out.stderr)

    def test_check(self):
        self.assertIn("Guestbook", self.run_it("check", str(self.add("guestbook"))).stdout)
        bad = self.run_it("check", str(self.add("bad", manifest={"caller": True}, code="def caller(:")))
        self.assertNotEqual(bad.returncode, 0)

    # --- callers

    def test_ppp_is_left_alone(self):
        self.add("guestbook")
        s, _ = self.caller()
        for part in (LCP[:1], LCP[1:3], LCP[3:]):       # in pieces, as a modem brings it
            s.sendall(part)
            time.sleep(0.1)
        got = self.until(s, b"[PPP]" + LCP)
        self.assertNotIn(b"Main menu", got)

    def test_no_plugins_no_menu(self):
        s, _ = self.caller()
        s.sendall(b"x")
        self.assertEqual(self.until(s, b"[PPP]x"), b"[PPP]x")

    def test_guestbook(self):
        self.add("guestbook")
        self.settings("guestbook", welcome="Hi there", show=10)
        s, p = self.caller()
        self.until(s, b"Press Enter")
        s.sendall(b"\r\n")
        self.until(s, b"Your choice: ")
        s.sendall(b"1\r\n")
        self.assertIn(b"Hi there", self.until(s, b"go back): "))
        s.sendall(b"Mikf\be\r")
        self.until(s, b"message: ")
        s.sendall(b"hello\r")
        self.until(s, b"Thank you!")
        self.until(s, b"Your choice: ")
        self.assertIn("Mike: hello", self.run_it("page", "guestbook", "entries").stdout)
        s.sendall(LCP)                                  # PPP from inside the menu
        self.until(s, b"[PPP]" + LCP)
        self.assertEqual(p.wait(5), 0)

    def test_hang_up_ends_everything(self):
        self.add("sit", manifest={"caller": True}, code="import subprocess,os\ndef caller(line, p):\n"
                 " c = subprocess.Popen(['sleep', '300'])\n line.print('pid', c.pid)\n line.read()\n")
        for how in ("close", "term"):
            s, p = self.caller()
            s.sendall(b"\r")
            self.until(s, b"choice: ")
            s.sendall(b"1\r")
            pid = int(self.until(s, b"\r\npid ") and self.until(s, b"\n").split()[0])
            s.close() if how == "close" else p.terminate()
            self.assertEqual(p.wait(5), 0)
            time.sleep(0.2)
            state = Path(f"/proc/{pid}/stat")
            self.assertTrue(not state.exists() or state.read_text().split()[2] == "Z", how)

    def test_crash_and_login(self):
        self.add("crash", manifest={"caller": True}, code="def caller(line, p): 1 / 0")
        (self.top / "state/users.env").write_text('mike="a pass"\n')
        s, _ = self.caller()
        s.sendall(b"\r")
        for name, password, then in ((b"mike", b"wrong", b"incorrect"), (b"nobody", b"a pass", b"incorrect"),
                                     (b"mike", b"a pass", b"choice: ")):
            self.until(s, b"Username: ")
            s.sendall(name + b"\r")
            self.until(s, b"Password: ")
            s.sendall(password + b"\r")
            self.assertNotIn(password, self.until(s, then))
        s.sendall(b"1\r")
        self.until(s, b"stopped working")
        self.until(s, b"choice: ")
        s.sendall(b"p\r")
        self.until(s, b"[PPP]")
        s, p = self.caller()
        s.sendall(b"\r" + b"x\ry\r" * 3)
        self.assertEqual(p.wait(20), 0)                 # three times wrong

    # --- events

    def host(self):
        ours, theirs = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        p = subprocess.Popen([sys.executable, str(RUN), "call", str(theirs.fileno())], env=self.env,
                             pass_fds=(theirs.fileno(),), stderr=subprocess.PIPE, text=True)
        theirs.close()
        self.running.append(p)
        self.addCleanup(ours.close)
        ours.settimeout(10)
        return ours, p

    def test_events(self):
        self.add("call-log")
        self.add("crash", manifest={"events": ["ended"]}, code="def event(*a): 1 / 0")
        s, p = self.host()
        self.assertEqual(s.recv(99), b"N")              # no modem: no sound
        s.send(b"Estarted\nid=1\nnumber=16165550123\n")
        s.send(b"Eended\nmode=V.34\nrx=28800\ntx=33600\nseconds=75\n")
        self.assertEqual(p.wait(10), 0)
        self.assertRegex(self.run_it("page", "call-log", "last").stdout, r"16165550123 +75 s  V.34, 33600/28800")

    # --- a virtual machine

    def vm_service(self, **settings):
        self.add("vm-serial")
        self.settings("vm-serial", **settings)
        p = subprocess.Popen([sys.executable, str(RUN), "services"], env=self.env, stderr=subprocess.PIPE, text=True)
        self.running.append(p)
        return p

    def test_windows_answers(self):
        """Windows' own conversation with a modem, and a call from its side."""
        door = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(door.close)
        self.vm_service(address=f"127.0.0.1:{door.getsockname()[1]}", modem="y", calls="all")
        door.settimeout(10)
        vm, _ = door.accept()
        self.addCleanup(vm.close)
        vm.settimeout(10)
        for command in (b"AT", b"ATE0V1", b"AT&F E0 V1 Q0 X4 &C1 &D2 S0=0", b"ATS7=60S30=0L0M1\\N3%C3&K3B0B15B2N1", b"AT+MS=V90;+DS=3"):
            vm.sendall(command + b"\r")
            self.assertTrue(self.until(vm, b"\r\nOK\r\n"))
        vm.sendall(b"AT+FCLASS=?\r")
        self.until(vm, b"0\r\n\r\nOK\r\n")
        vm.sendall(b"ATDT123\r")
        self.until(vm, b"NO CARRIER")

        for how in ("caller hangs up", "VM hangs up"):
            s, p = self.caller(V90_CALL_TX="50666", V90_CALL_NUMBER="1616")
            s.sendall(LCP)                              # before the VM has answered
            self.until(vm, b"\r\nRING\r\n")
            vm.sendall(b"ATA\r")
            self.until(vm, b"\r\nCONNECT 50666\r\n" + LCP)
            every = bytes(range(256)) * 400             # all of them, unchanged, both ways
            vm.sendall(every)
            got = self.until(s, every)
            self.assertEqual(got, every)                # nothing of ours in between
            s.sendall(every)
            self.assertEqual(self.until(vm, every), every)
            if how == "caller hangs up":
                s.close()
                self.until(vm, b"NO CARRIER")
                vm.sendall(LCP)                         # not knowing that it is over
                time.sleep(1.2)
                vm.sendall(b"+++")
                self.until(vm, b"\r\nOK\r\n")
                vm.sendall(b"ATH\r")
                self.until(vm, b"\r\nOK\r\n")
            else:
                vm.sendall(b"a+++b")                    # not the escape
                self.until(s, b"a+++b")
                time.sleep(1.2)
                vm.sendall(b"+++")
                self.until(vm, b"\r\nOK\r\n")
                vm.sendall(b"ATH\r")
                self.until(vm, b"\r\nOK\r\n")
                self.assertEqual(p.wait(10), 0)

    def test_vm_connects_to_us_and_busy(self):
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            port = free.getsockname()[1]
        self.vm_service(address=f":{port}", modem="y", calls="menu")
        for _ in range(50):
            try:
                vm = socket.create_connection(("127.0.0.1", port))
                break
            except OSError:
                time.sleep(0.1)
        vm.settimeout(10)
        vm.sendall(b"ATE0S0=1\r")
        self.until(vm, b"OK")
        s, _ = self.caller(V90_CALL_TX="33600")
        s.sendall(b"\r")
        self.until(s, b"choice: ")
        s.sendall(b"1\r")
        self.until(vm, b"CONNECT 33600")                # answers by itself
        self.until(s, b"Connected.")
        second, _ = self.caller()
        second.sendall(b"\r")
        self.until(second, b"choice: ")
        second.sendall(b"1\r")
        self.until(second, b"does not answer")
        vm.sendall(b"still here")
        self.until(s, b"still here")
        vm.close()                                      # the VM is switched off
        self.until(s, b"Your choice: ")

    def test_dosbox_has_its_own_modem(self):
        door = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(door.close)
        self.add("vm-serial")
        self.settings("vm-serial", address=f"127.0.0.1:{door.getsockname()[1]}", modem="n", calls="all")
        s, p = self.caller()
        door.settimeout(10)
        vm, _ = door.accept()
        vm.sendall(b"Welcome to the BBS")
        self.assertEqual(self.until(s, b"BBS"), b"Welcome to the BBS")
        vm.close()
        self.assertEqual(p.wait(10), 0)

    def test_service_follows_changes(self):
        self.add("sv", manifest={"service": True, "settings": [{"key": "a"}]},
                 code="import time\ndef service(p):\n open(p.data/'log','a').write(p.settings.a + ' ')\n time.sleep(99)")
        self.settings("sv", a="one")
        p = subprocess.Popen([sys.executable, str(RUN), "services"], env=self.env, stderr=subprocess.DEVNULL)
        self.running.append(p)
        time.sleep(1.5)
        self.settings("sv", a="two")
        time.sleep(4)
        (self.top / "state/off").write_text("sv\n")
        time.sleep(3.5)
        self.assertEqual((self.top / "data/sv/log").read_text(), "one two ")
        self.assertEqual(subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True).stdout, b"")

    # --- a whole call

    @unittest.skipUnless(DAEMON, "no daemon given")
    def test_tone_modem_call(self):
        for name in ("tone-modem", "guestbook", "call-log"):
            self.add(name)
        pppd = ROOT / "scripts" / "ppp-slirp.py"
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            port = str(free.getsockname()[1])
        log = open(self.top / "daemon.log", "w+")
        self.addCleanup(log.close)
        daemon = subprocess.Popen([str(DAEMON), "--listen", "127.0.0.1", "--port", port, "--v90", "--v34", "--debug", "--pppd", str(pppd),
                                   "--log-dir", str(self.top / "log")], env=self.env, stderr=log, stdout=log)
        self.running.append(daemon)
        time.sleep(0.5)
        dial = subprocess.Popen([sys.executable, "-u", str(EXAMPLES / "tone-modem/dial.py"), port], stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, bufsize=0)
        self.running.append(dial)
        self.addCleanup(dial.stdin.close)

        def until(text):
            got, end = b"", time.time() + 40
            while text not in got:
                if time.time() > end or not select.select([dial.stdout], [], [], 5)[0] and dial.poll() is not None:
                    log.seek(0)
                    self.fail(f"{got} {log.read()[-3000:]}")
                if select.select([dial.stdout], [], [], 0)[0]:
                    got += os.read(dial.stdout.fileno(), 4096)
            return got
        until(b"CONNECT 300")
        until(b"Press Enter")
        dial.stdin.write(b"\n")
        until(b"choice: ")
        dial.stdin.write(b"1\n")
        until(b"go back): ")
        dial.stdin.write(b"Tone\n")
        until(b"message: ")
        dial.stdin.write(b"The quick brown fox, 0123456789!\n")
        until(b"choice: ")
        dial.stdin.write(b"g\n")
        until(b"Goodbye!")
        until(b"NO CARRIER")
        end = time.time() + 10
        while not (self.top / "data/call-log/calls.txt").exists() and time.time() < end:
            time.sleep(0.2)
        self.assertIn("Tone: The quick brown fox, 0123456789!", self.run_it("page", "guestbook", "entries").stdout)
        log.seek(0)
        self.assertIn("Tone modem 300, 300/300", self.run_it("page", "call-log", "last").stdout, log.read()[-4000:])


if __name__ == "__main__":
    unittest.main()
