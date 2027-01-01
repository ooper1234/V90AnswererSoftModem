"""Callers on the serial port of a virtual machine (see README.md).

The VM's serial port is a TCP connection, as QEMU, VirtualBox, VMware and
DOSBox can make it. The address in the settings is the VM's ("10.0.0.5:5000":
we connect to it), or only a port (":5000": the VM connects to us).

With "be a modem" the service holds that connection all the time and answers
the VM's AT commands, so that its software finds a modem there before anyone
calls. A call is RING and, once the VM answers, CONNECT. Without it, a call is
the bare connection, for a VM that has a modem of its own (DOSBox) or wants
none (a null modem cable).
"""
import json
import re
import select
import socket
import time

ANSWER_WITHIN = 45          # seconds that it may ring
GUARD = 1.0                 # the silence around +++


def place(plugin):
    """(host or None, port) of the address in the settings."""
    found = re.fullmatch(r"\s*(?:\[([0-9a-fA-F:]+)\]|([^:\s]*)):(\d{1,5})\s*", plugin.settings.address)
    if not found or not 0 < int(found[3]) < 65536:
        raise ValueError("the address is to be like 192.168.1.60:5000, or :5000")
    return found[1] or found[2] or None, int(found[3])


def own_socket(plugin):
    """Where the service waits for calls: a name, not a file, on this machine."""
    return f"\0v90-plugin:{plugin.data}"[:100]


def needs_service(plugin):
    return plugin.settings.modem or place(plugin)[0] is None


# --- with a call ------------------------------------------------------------------

def first(call, plugin):
    """Whether the call goes to the VM at once: no menu, no PPP of this server."""
    return plugin.settings.calls == "all"


def caller(line, plugin):
    aloud = plugin.settings.calls != "all"      # a PPP caller is to hear the VM only
    vm = None
    try:
        if needs_service(plugin):
            vm = socket.socket(socket.AF_UNIX)
            vm.connect(own_socket(plugin))
            vm.sendall(json.dumps({"rate": line.call.tx, "number": line.call.number}).encode() + b"\n")
            if aloud:
                line.print("Ringing...")
            # One byte: 1, it has answered. Closed instead: busy, or not there.
            # The caller may hang up meanwhile.
            until = time.monotonic() + ANSWER_WITHIN + 5
            while not select.select([vm], [], [], 0.2)[0]:
                if select.select([line.sock], [], [], 0)[0] and not line.sock.recv(1, socket.MSG_PEEK):
                    line.hang_up()
                if time.monotonic() > until:
                    raise OSError("no answer")
            if vm.recv(1) != b"1":
                raise OSError("no answer, or busy")
        else:
            vm = socket.create_connection(place(plugin), timeout=10)
            vm.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        vm.settimeout(None)
    except (OSError, ValueError) as e:
        plugin.log("the VM does not take the call:", e)
        if aloud:
            line.print("The virtual machine does not answer.")
        return
    if aloud:
        line.print("Connected.\n")
    line.join(vm)


# --- all the time -----------------------------------------------------------------

class Modem:
    """What the VM's software thinks is on its serial port."""

    CODES = {"OK": 0, "CONNECT": 1, "RING": 2, "NO CARRIER": 3, "ERROR": 4}

    def __init__(self, log):
        self.log = log
        self.to_vm = bytearray()
        self.reset()
        self.line = b""             # the command being typed
        self.online = False         # bytes go to the caller, not to us
        self.last, self.pluses = 0.0, 0
        self.action = None          # "answer" or "hang up", for the service

    def reset(self):
        self.echo, self.quiet, self.words, self.rings = True, False, True, 0

    def say(self, result, rate=None):
        if self.quiet:
            return
        if self.words:
            self.to_vm += f"\r\n{result}{f' {rate}' if rate else ''}\r\n".encode()
        else:
            self.to_vm += b"%d\r" % self.CODES[result]

    def typed(self, data):
        """Bytes from the VM while no call has the line."""
        for byte in data:
            b = bytes([byte])
            if self.echo:
                self.to_vm += b
            if b in b"\b\x7f":
                self.line = self.line[:-1]
            elif b == b"\r":
                text, self.line = self.line.decode("latin-1").strip().upper(), b""
                start = text.find("AT")
                if start >= 0:
                    self.command(text[start + 2:])
            elif b != b"\n":
                self.line = (self.line + b)[-200:]

    def command(self, text):
        """One AT line. What a modem has and this one does not need is OK."""
        rest = text.replace(" ", "")
        while rest:
            if rest[0] == "D":
                return self.say("NO CARRIER")           # it does not call out
            if rest[0] == "A":
                self.action = "answer"
                return None
            m = re.match(r"S(\d+)(=(\d*)|\?)", rest)
            if m:
                if m[1] == "0" and m[2] != "?":
                    self.rings = int(m[3] or 0)
                elif m[2] == "?":
                    self.to_vm += b"\r\n%03d\r\n" % (self.rings if m[1] == "0" else 0)
                rest = rest[m.end():]
                continue
            m = re.match(r"\+FCLASS(=\?|\?|=([0-9.]*))", rest)
            if m:
                if m[1] in ("=?", "?"):
                    self.to_vm += b"\r\n0\r\n"          # data calls only, no faxes
                elif m[2] != "0":
                    return self.say("ERROR")
                rest = rest[m.end():].lstrip(";")
                continue
            m = re.match(r"[+#*][^;]*;?|[&%\\]?[A-Z]\d*(=[^;]*)?|.", rest)
            word, rest = m[0], rest[m.end():]
            kind, value = word[0], int(re.sub(r"\D", "", word) or 0) if len(word) < 9 else 0
            if kind == "E":
                self.echo = value != 0
            elif kind == "Q":
                self.quiet = value != 0
            elif kind == "V":
                self.words = value != 0
            elif kind == "Z" or word == "&F":
                self.reset()
            elif kind == "I":
                self.to_vm += b"\r\nV.90 Modem Server\r\n"
            elif kind == "H":
                self.action = "hang up"
            elif kind == "O":
                self.action = "online"
                return None
        self.say("OK")
        return None

    def from_vm(self, data, now):
        """What the VM sends, for the caller if there is one. +++ alone, with a second of
        silence before it, and then after it, is for us (see escape)."""
        if data.strip(b"+") == b"" and len(data) + self.pluses <= 3 and (self.pluses or now - self.last >= GUARD):
            self.pluses += len(data)
        else:
            self.pluses = 0
        self.last = now
        return data

    def escape(self, now):
        """OK to +++. Also when the caller was gone already: without a Carrier
        Detect wire the VM could not know, and waits for it before its ATH."""
        if self.pluses == 3 and now - self.last >= GUARD:
            self.pluses, self.online, self.line = 0, False, b""
            self.say("OK")


def service(plugin):
    if not needs_service(plugin):
        while True:                 # each call makes its own connection
            time.sleep(3600)
    host, port = place(plugin)
    calls = socket.socket(socket.AF_UNIX)
    calls.bind(own_socket(plugin))
    calls.listen(4)
    door = None
    if host is None:
        door = socket.create_server(("", port))
        plugin.log(f"waiting for the VM on port {port}")
    said = None
    while True:
        try:
            if door:
                vm = wait_for(door, calls)
            else:
                vm = socket.create_connection((host, port), timeout=5)
        except OSError as e:
            if str(e) != said:
                plugin.log(f"the VM is not there yet ({e}); trying on")
                said = str(e)
            refuse(calls, 3)
            continue
        said = None
        vm.settimeout(None)
        vm.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        vm.setsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1)
        plugin.log("the VM is there")
        serve(plugin, vm, calls, door)
        vm.close()
        plugin.log("the VM has gone")


def refuse(calls, seconds):
    """Nobody can answer now."""
    until = time.monotonic() + seconds
    while (left := until - time.monotonic()) > 0:
        if select.select([calls], [], [], left)[0]:
            calls.accept()[0].close()


def wait_for(door, calls):
    while True:
        ready = select.select([door, calls], [], [])[0]
        if calls in ready:
            calls.accept()[0].close()
        if door in ready:
            return door.accept()[0]


def serve(plugin, vm, calls, door):
    """One connection with the VM, and its calls one after the other."""
    modem = Modem(plugin.log) if plugin.settings.modem else None
    call, rate = None, 0                        # the caller's side, and its speed
    answered = False
    to_call, to_vm = bytearray(), modem.to_vm if modem else bytearray()
    rings, next_ring, give_up = 0, 0.0, 0.0

    def answer():
        nonlocal answered
        answered = True
        to_call.extend(b"1")
        if modem:
            modem.say("CONNECT", rate or None)
            modem.online, modem.last, modem.pluses = True, time.monotonic(), 0

    def hang_up(tell):
        nonlocal call, answered
        if call:
            call.close()
        was, call, answered = answered, None, False
        to_call.clear()
        if modem:
            modem.online = False
            if was and tell:
                modem.say("NO CARRIER")

    while True:
        now = time.monotonic()
        if call and not answered:
            if now >= give_up:
                plugin.log("the VM did not answer the call")
                hang_up(False)
            elif modem and now >= next_ring:
                rings, next_ring = rings + 1, now + 5
                modem.say("RING")
                if modem.rings and rings >= modem.rings:
                    answer()
        if modem:
            modem.escape(now)

        # No more from either side than the other has room for.
        reads = [calls] + ([door] if door else [])
        if len(to_call) < 4096:
            reads.append(vm)
        if call and (len(to_vm) < 4096 or not answered):
            reads.append(call)
        writes = ([vm] if to_vm else []) + ([call] if call and to_call else [])
        ready, room, _ = select.select(reads, writes, [], 0.2)

        for s in room:
            buffer = to_vm if s is vm else to_call
            try:
                del buffer[:s.send(buffer, socket.MSG_DONTWAIT)]
            except BlockingIOError:
                pass
            except OSError:
                if s is vm:
                    hang_up(False)
                    return
                hang_up(True)
        if door and door in ready:
            # The VM again, perhaps after a restart that the old connection
            # never told of. Not while it has a call.
            new = door.accept()[0]
            if call:
                new.close()
            else:
                new.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                vm.close()
                vm = new
                ready = [s for s in ready if s is calls]
                plugin.log("the VM has connected again")
        if calls in ready:
            new = calls.accept()[0]
            if call:
                new.close()                     # busy: one serial port, one call
            else:
                new.settimeout(5)
                try:
                    about = json.loads(new.makefile("rb", buffering=0).readline(500))
                    rate = int(about.get("rate") or 0)
                except (OSError, ValueError, AttributeError):
                    new.close()
                else:
                    new.settimeout(None)
                    call, rings, next_ring, give_up = new, 0, now, now + ANSWER_WITHIN
                    if not modem:
                        answer()
        if vm in ready:
            try:
                data = vm.recv(4096)
            except OSError:
                data = b""
            if not data:
                hang_up(False)
                return
            if not modem:
                if answered:
                    to_call += data
            elif modem.online:
                to_call += modem.from_vm(data, now)
            else:
                modem.from_vm(data, now)
                modem.typed(data)
                action, modem.action = modem.action, None
                if action == "answer" and call and not answered:
                    answer()
                elif action == "online" and answered:
                    modem.say("CONNECT", rate or None)
                    modem.online, modem.last = True, now
                elif action in ("answer", "online"):
                    modem.say("NO CARRIER")
                elif action == "hang up" and answered:
                    hang_up(False)
        if call and call in ready:
            try:
                data = call.recv(4096)
            except OSError:
                data = b""
            if not data:
                hang_up(True)
            elif answered and (not modem or modem.online):
                to_vm += data


# --- in setup.sh's menu ---------------------------------------------------------

def page(name, plugin):
    host, port = place(plugin)
    if needs_service(plugin):
        # The service holds the VM's only connection, so ask it.
        print("The plugin's service looks after the VM's serial port. It says when the VM")
        print("comes and goes in the Live Log: [vm-serial] the VM is there")
        if host is None:
            print(f"The VM is to connect to port {port} of this server.")
        return
    try:
        socket.create_connection((host, port), timeout=5).close()
        print(f"Yes: something answers at {host}:{port}.")
    except OSError as e:
        print(f"No: {host}:{port} does not answer ({e}).")
