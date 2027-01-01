#!/usr/bin/python3
"""Plugins: zip files in the plugins folder, read without unpacking them.

How to write one is in plugins/README.md. This file finds and runs them:

  before_ppp(fd)          the menu of caller programs, called by ppp-slirp.py
  v90_plugins.py call FD  one for each call, started by sm_daemon: call events
                          and modem plugins (the messages are in sm_plugins.h)
  v90_plugins.py services the plugins that run all the time, in a container of
                          their own
  v90_plugins.py describe, check FILE, page NAME ID
                          for setup.sh

V90_PLUGINS is the folder with the plugins, V90_PLUGIN_STATE the one with what
setup.sh keeps (which are off, their settings) and V90_PLUGIN_DATA the one that
plugins may write in.
"""
import array
import json
import os
from pathlib import Path
import re
import select
import signal
import socket
import sys
import time
import traceback
import types
import zipfile

API = 1
EVENTS = ("started", "connected", "ended")
NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,31}")
KEY = re.compile(r"[a-z][a-z0-9_]{0,31}")
TYPES = ("text", "secret", "number", "yesno", "choice")
MAX_FILE = 64 << 20
SEP = "\x1f"        # between the fields that setup.sh reads

sys.dont_write_bytecode = True


class Problem(Exception):
    """Why a plugin cannot be used, in words for whoever put it there."""


def folder(variable, default):
    return Path(os.environ.get(variable) or default)


def clean(text, limit=200):
    """Text from a plugin, without anything that would steer a terminal."""
    return "".join(c for c in str(text) if c.isprintable())[:limit]


def log(text):
    print(time.strftime("%F %T"), "plugins:", text, file=sys.stderr, flush=True)


class Settings(dict):
    """The plugin's settings: plugin.settings["key"] or plugin.settings.key."""

    def __getattr__(self, key):
        try:
            return self[key]
        except KeyError:
            raise AttributeError(key) from None


class Plugin:
    def __init__(self, path):
        self.path = Path(path)
        self.name = self.path.stem
        self.title, self.version, self.description = self.name, "", ""
        self.zipped = self.path.is_file()
        self.inside = ""                # the folder in it that plugin.json is in
        manifest = self._manifest()
        name = manifest.get("name")
        if not isinstance(name, str) or not NAME.fullmatch(name):
            raise Problem('plugin.json: "name" is to be small letters, digits, - and _, 32 at most')
        self.name = name
        self.title = clean(manifest.get("title") or name, 40)
        self.version = clean(manifest.get("version", ""), 20)
        self.description = clean(manifest.get("description", ""))
        if manifest.get("api", API) != API:
            raise Problem(f'it is made for version {clean(manifest["api"], 10)} of the plugins, and this server has {API}')
        self.caller = bool(manifest.get("caller"))
        # Asked before the menu and PPP whether a call is theirs.
        self.first = isinstance(manifest.get("caller"), dict) and bool(manifest["caller"].get("first"))
        self.modem = bool(manifest.get("modem"))
        self.service = bool(manifest.get("service"))
        self.events = manifest.get("events", [])
        if not isinstance(self.events, list) or any(e not in EVENTS for e in self.events):
            raise Problem(f'plugin.json: "events" is a list with any of {", ".join(EVENTS)}')
        self.pages = [(p["id"], clean(p.get("title") or p["id"], 40)) for p in self._records(manifest, "menu", "id")]
        self.options = self._records(manifest, "settings", "key")
        for o in self.options:
            if o.setdefault("type", "text") not in TYPES:
                raise Problem(f'plugin.json: a setting\'s "type" is one of {", ".join(TYPES)}')
            if o["type"] == "choice" and not (isinstance(o.get("choices"), list) and o["choices"]):
                raise Problem(f'plugin.json: the setting {o["key"]} needs "choices"')
        if not (self.caller or self.modem or self.service or self.events or self.pages):
            raise Problem('plugin.json has none of "caller", "events", "modem", "service" and "menu", so it would do nothing')
        self.settings = Settings()
        self.load_settings()
        self.data = folder("V90_PLUGIN_DATA", "/var/lib/v90-plugins") / self.name

    def _manifest(self):
        if self.zipped:
            try:
                with zipfile.ZipFile(self.path) as z:
                    names = z.namelist()
            except (zipfile.BadZipFile, OSError) as e:
                raise Problem(f"not a whole zip file ({clean(e, 80)})") from None
        else:
            names = [str(p.relative_to(self.path)) for p in (*self.path.glob("plugin.json"), *self.path.glob("*/plugin.json"))]
        # A zip of a folder, such as GitHub makes, has the folder in it.
        found = sorted((n for n in names if n.split("/")[-1] == "plugin.json" and n.count("/") < 2), key=lambda n: n.count("/"))
        if not found:
            raise Problem("no plugin.json in it")
        self.inside = found[0][:-len("plugin.json")]
        try:
            manifest = json.loads(self.read("plugin.json").decode("utf-8-sig"))
        except ValueError as e:
            raise Problem(f"plugin.json cannot be read: {clean(e, 80)}") from None
        if not isinstance(manifest, dict):
            raise Problem("plugin.json is not in {curly brackets}")
        return manifest

    @staticmethod
    def _records(manifest, what, key):
        records = manifest.get(what, [])
        if not isinstance(records, list) or not all(
                isinstance(r, dict) and isinstance(r.get(key), str) and KEY.fullmatch(r[key]) for r in records):
            raise Problem(f'plugin.json: "{what}" is a list of {{"{key}": "small_letters", ...}}')
        return records

    def load_settings(self):
        kept = {}
        try:
            for line in (folder("V90_PLUGIN_STATE", "/etc/v90-plugins") / f"{self.name}.conf").read_text("utf-8").splitlines():
                key, equals, value = line.partition("=")
                if equals:
                    kept[key] = value
        except FileNotFoundError:
            pass
        for o in self.options:
            value, kind = kept.get(o["key"], o.get("default", "")), o["type"]
            if kind == "yesno":
                value = value if isinstance(value, bool) else str(value).lower() in ("y", "yes", "true", "1", "on")
            elif kind == "number":
                try:
                    value = float(value or 0)
                    value = int(value) if value == int(value) else value
                except (ValueError, OverflowError):
                    value = 0
            else:
                value = str(value)
            self.settings[o["key"]] = value

    # --- for the plugin itself -------------------------------------------------

    def read(self, name):
        """A file of the plugin's own, as bytes."""
        if not self.zipped:
            return (self.path / self.inside / name).read_bytes()
        with zipfile.ZipFile(self.path) as z:
            info = z.getinfo(self.inside + name)
            if info.file_size > MAX_FILE:
                raise Problem(f"{clean(name, 60)} is too big")
            return z.read(info)

    def file(self, name):
        """The same file as a path, for a program that is to be run."""
        if not self.zipped:
            return self.path / self.inside / name
        out = self.data / ".files" / re.sub(r"[^A-Za-z0-9._-]", "_", name)
        out.parent.mkdir(parents=True, exist_ok=True)
        data = self.read(name)
        if not out.is_file() or out.read_bytes() != data:
            part = out.with_name(f"{out.name}.{os.getpid()}")
            part.write_bytes(data)
            part.chmod(0o755)
            os.replace(part, out)
        return out

    def log(self, *text):
        log(f"[{self.name}] " + clean(" ".join(map(str, text)), 2000))

    # --- running it ------------------------------------------------------------

    def function(self, name):
        """Something from its plugin.py."""
        module = sys.modules.get(f"v90_plugin_{self.name}")
        if module is None:
            self.data.mkdir(parents=True, exist_ok=True)
            # Python reads the plugin's other modules from inside the zip too.
            sys.path.insert(0, str(self.path / self.inside) if self.inside else str(self.path))
            where = f"{self.path}/{self.inside}plugin.py"
            try:
                source = self.read("plugin.py")
            except (KeyError, FileNotFoundError):
                raise Problem("no plugin.py in it") from None
            module = types.ModuleType(f"v90_plugin_{self.name}")
            module.__file__ = where
            exec(compile(source, where, "exec"), module.__dict__)
            sys.modules[module.__name__] = module
        found = getattr(module, name, None)
        if found is None:
            raise Problem(f"its plugin.py has no {name}")
        return found


def turned_off():
    try:
        return set((folder("V90_PLUGIN_STATE", "/etc/v90-plugins") / "off").read_text().split())
    except FileNotFoundError:
        return set()


def find():
    """[(path, plugin or None, problem or None)] of everything in the folder."""
    where, seen, out = folder("V90_PLUGINS", "/opt/v90/plugins"), {}, []
    try:
        paths = sorted(where.iterdir())
    except OSError:
        return []
    for path in paths:
        if path.name.startswith(".") or path.name == "examples" or not (path.is_dir() or path.suffix.lower() == ".zip"):
            continue
        try:
            plugin = Plugin(path)
            if plugin.name in seen:
                raise Problem(f"{seen[plugin.name]} is a plugin with the name {plugin.name} already")
            seen[plugin.name] = path.name
            out.append((path, plugin, None))
        except Problem as e:
            out.append((path, None, str(e)))
        except Exception as e:      # whatever is in there, the others go on
            out.append((path, None, f"cannot be read: {clean(repr(e), 100)}"))
    return out


def active():
    off = turned_off()
    return [p for _, p, _ in find() if p and p.name not in off]


def quiet_signals():
    """The modem ignores these, and that is inherited; programs count on them."""
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)


def apart(work):
    """Runs work() in a process (group) of its own, and gives its pid."""
    sys.stdout.flush()
    sys.stderr.flush()
    pid = os.fork()
    if pid:
        try:
            os.setpgid(pid, pid)
        except OSError:
            pass
        return pid
    code = 1
    try:
        os.setpgid(0, 0)
        signal.signal(signal.SIGTERM, signal.SIG_DFL)
        for secret in ("PPP_USER", "PPP_PASSWORD"):
            os.environ.pop(secret, None)
        code = work() or 0
    except HungUp:
        code = HUNG_UP
    except SystemExit:
        code = 0
    except BaseException:
        traceback.print_exc()
    finally:
        try:
            sys.stdout.flush()
            sys.stderr.flush()
        finally:
            os._exit(code)


def stop(pid):
    try:
        os.killpg(pid, signal.SIGKILL)
    except OSError:
        pass


# --- caller programs ------------------------------------------------------------

HUNG_UP = 3
# The start of PPP's first packet (LCP), with and without its bytes escaped.
LCP = (b"\xff}#\xc0!", b"\xff\x03\xc0!")


class HungUp(Exception):
    """The call is over."""


class StartPPP(Exception):
    """The caller's computer has started PPP."""


class Line:
    """A caller's terminal. Text is sent in the PC's old character set."""

    def __init__(self, fd, call):
        self.sock = socket.socket(fileno=os.dup(fd))
        self.sock.setblocking(True)
        self.call = call
        self.after_cr = False
        self.ppp = False                # whether PPP may start here

    def write(self, data):
        """Bytes, as they are."""
        try:
            self.sock.sendall(data)
        except OSError:
            raise HungUp from None

    def print(self, *words, end="\n"):
        text = " ".join(map(str, words)) + end
        self.write(text.replace("\r\n", "\n").replace("\n", "\r\n").encode("cp437", "replace"))

    def clear(self):
        self.write(b"\x1b[2J\x1b[H")

    def read(self, timeout=None, limit=4096):
        """The bytes that come next; b"" when none came within timeout seconds."""
        if not select.select([self.sock], [], [], timeout)[0]:
            return b""
        try:
            data = self.sock.recv(limit)
        except OSError:
            data = b""
        if not data:
            raise HungUp
        return data

    def key(self, timeout=None):
        """One key as text, or None when none came. Enter is "\\r"."""
        until = None if timeout is None else time.monotonic() + timeout
        while True:
            left = None if until is None else max(0, until - time.monotonic())
            if self.ppp:
                self.look_for_ppp(left)
            data = self.read(left, 1)
            if not data:
                return None
            if data == b"\n" and self.after_cr:
                self.after_cr = False
                continue
            self.after_cr = data == b"\r"
            return "\r" if data == b"\n" else data.decode("cp437")

    def look_for_ppp(self, timeout):
        """Raises StartPPP, with nothing read, if PPP's first packet is there."""
        until = None
        while True:
            if not select.select([self.sock], [], [], timeout if until is None else 0.05)[0] and until is None:
                return
            ahead = self.sock.recv(64, socket.MSG_PEEK)
            if any(start in ahead for start in LCP):
                raise StartPPP
            # Only a PPP packet's first byte is worth waiting for the rest.
            until = until or time.monotonic() + 1
            if not ahead or ahead[:1] not in b"~\xff" or len(ahead) >= 16 or time.monotonic() > until:
                return
            time.sleep(0.05)

    def ask(self, question="", hidden=False, limit=78, timeout=300):
        """A line of text that the caller types. Hangs up on one who does not."""
        self.print(question, end="")
        typed = ""
        while True:
            key = self.key(timeout)
            if key is None:
                self.print("\nNobody there? Goodbye.")
                raise HungUp
            if key == "\r":
                self.print()
                return typed
            if key in "\b\x7f":
                if typed:
                    typed = typed[:-1]
                    self.write(b"\b \b")
            elif key.isprintable() and len(typed) < limit:
                typed += key
                self.print("*" if hidden else key, end="")

    def pause(self, text="Press Enter to go on "):
        self.ask(text, limit=0)

    def hang_up(self):
        raise HungUp

    def join(self, other):
        """Puts the caller through to a socket: every byte, both ways, until
        that side closes. Ends the program when the caller hangs up."""
        waiting = {self.sock: bytearray(), other: bytearray()}      # what each is to get
        while True:
            # Nothing more is taken from a side than the other has room for.
            wants = [s for s, o in ((self.sock, other), (other, self.sock)) if len(waiting[o]) < 4096]
            can, room, _ = select.select(wants, [s for s in waiting if waiting[s]], [])
            for s in room:
                try:
                    sent = s.send(waiting[s], socket.MSG_DONTWAIT)
                except BlockingIOError:
                    continue
                except OSError:
                    if s is self.sock:
                        raise HungUp from None
                    return
                del waiting[s][:sent]
            for s in can:
                try:
                    data = s.recv(4096)
                except OSError:
                    data = b""
                if data:
                    waiting[other if s is self.sock else self.sock] += data
                elif s is self.sock:
                    raise HungUp
                else:
                    self.write(bytes(waiting[self.sock]))
                    return


def number(text):
    try:
        return int(text)
    except (TypeError, ValueError):
        return 0


def call_from(values):
    """What is known of a call."""
    return types.SimpleNamespace(
        id=number(values.get("id")), number=clean(values.get("number", ""), 20), mode=clean(values.get("mode", ""), 80),
        rx=number(values.get("rx")), tx=number(values.get("tx")), seconds=number(values.get("seconds")),
        bytes_in=number(values.get("bytes_in")), bytes_out=number(values.get("bytes_out")))


def log_in(line):
    """Where PPP wants a login, so do the programs."""
    import ppp_users
    logins, wanted = ppp_users.logins()
    if not wanted:
        return
    secrets = {name: secret for name, secret, _ in logins}
    for _ in range(3):
        name = line.ask("Username: ", timeout=120)
        password = line.ask("Password: ", hidden=True, timeout=120)
        if ppp_users.matches(password, secrets.get(name)):
            return
        time.sleep(1)
        line.print("Login incorrect\n")
    raise HungUp


def before_ppp(fd):
    """A menu for callers who press Enter. Returns when PPP is to start, with
    nothing of it read; does not return when the call is over.

    A computer that dials in for PPP starts that at once, and gets it as if
    there were no plugins."""
    programs = [p for p in active() if p.caller]
    if not programs:
        return
    children = []

    def over(*_):
        for pid in children:
            stop(pid)
        os._exit(0)

    was = signal.signal(signal.SIGCHLD, signal.SIG_DFL), signal.signal(signal.SIGTERM, over)
    line = Line(fd, call_from({k[9:].lower(): v for k, v in os.environ.items() if k.startswith("V90_CALL_")}))
    def run(plugin, log_text):
        log(f"{log_text} {plugin.name}")
        line.ppp = False
        children[:] = [apart(lambda: plugin.function("caller")(line, plugin))]
        code = os.waitstatus_to_exitcode(os.waitpid(children[0], 0)[1])
        stop(children.pop())        # whatever it has left running
        line.ppp = True
        if code == HUNG_UP:
            raise HungUp
        return code

    line.ppp = True
    try:
        for plugin in programs:
            try:
                its = plugin.first and plugin.function("first")(line.call, plugin)
            except Exception:
                log(f"[{plugin.name}] cannot say whether the call is its own:\n{traceback.format_exc()}")
                continue
            if its:
                run(plugin, "the call goes straight to")
                raise HungUp
        if not first_key(line):
            return
        line.print()
        log_in(line)
        while True:
            line.print("\n  Main menu\n")
            for n, p in enumerate(programs, 1):
                line.print(f"  {n:>2}  {p.title}" + (f" - {p.description}" if p.description else ""))
            line.print("\n   P  Internet (PPP)\n   G  Goodbye\n")
            choice = line.ask("Your choice: ").strip().lower()
            if choice == "g":
                line.print("\nGoodbye!")
                raise HungUp
            if choice == "p":
                line.print("\nStart PPP on your computer now.")
                return
            if not choice.isascii() or not choice.isdigit() or not 1 <= int(choice) <= len(programs):
                continue
            plugin = programs[int(choice) - 1]
            line.print()
            if run(plugin, "the caller opens"):
                line.print("\nSorry, that program has stopped working.")
    except StartPPP:
        return
    except HungUp:
        os._exit(0)
    finally:
        line.sock.close()
        signal.signal(signal.SIGCHLD, was[0])
        signal.signal(signal.SIGTERM, was[1])


def first_key(line):
    """Whether the caller is someone at a terminal. PPP, or nothing, is not."""
    line.print("\nPress Enter for the menu.")
    until = time.monotonic() + 15
    while time.monotonic() < until:
        if line.key(until - time.monotonic()) == "\r":
            return True
    return False


# --- a call: events and modems --------------------------------------------------

def tell(sock, message):
    """To the modem; it may have gone, with its last words still to be read."""
    try:
        sock.send(message)
    except OSError:
        pass


def hear(sock):
    """The next message; b"" when there will be no more. A connection that was
    closed with something unread says so once before it gives what is left."""
    for _ in range(3):
        try:
            return sock.recv(8192)
        except OSError:
            pass
    return b""


class ModemCall:
    """The call, for a modem plugin that has taken it."""

    def __init__(self, sock, values):
        self._sock, self._out, self._in = sock, bytearray(), bytearray()
        self.__dict__.update(vars(call_from(values)))

    def connected(self, mode, rx, tx):
        """The modems understand each other: rx and tx are in bit/s."""
        tell(self._sock, b"U" + f"{int(rx)} {int(tx)} {clean(mode, 60)}".encode())

    def received(self, data):
        """Bytes that came from the caller."""
        self._in += data

    def to_send(self, most):
        """At most that many bytes that are to go to the caller, perhaps none."""
        out = bytes(self._out[:most])
        del self._out[:most]
        return out

    def hang_up(self):
        tell(self._sock, b"H")


def samples_of(data):
    samples = array.array("h")
    samples.frombytes(data)
    return samples


def run_event(sock, plugin, event, values):
    sock.close()
    os.nice(10)
    signal.alarm(60)                # it is not to stay for ever
    plugin.function("event")(event, call_from(values), plugin)


def call_host(fd):
    sock = socket.socket(fileno=fd)
    sock.setblocking(True)
    quiet_signals()
    plugins, values, children, ended = active(), {}, [], False
    for secret in ("PPP_USER", "PPP_PASSWORD"):
        os.environ.pop(secret, None)
    call = ModemCall(sock, {})
    listening, asked, owner = [], None, None
    for p in plugins:
        if p.modem:
            try:
                listening.append((p, p.function("Modem")(call, p)))
            except Exception:
                log(f"[{p.name}] its modem does not start:\n{traceback.format_exc()}")
    try:
        if not listening:
            tell(sock, b"N")             # no sound needed
        while True:
            message = hear(sock)
            kind, rest = message[:1], message[1:]
            if kind == b"E" or not message:
                event, _, lines = rest.decode("utf-8", "replace").partition("\n")
                values.update(x.split("=", 1) for x in lines.splitlines() if "=" in x)
                event = event or "ended"
                if event == "started":
                    call.__dict__.update(vars(call_from(values)))
                for p in plugins:
                    if event in p.events:
                        children.append(apart(lambda: run_event(sock, p, event, dict(values))))
                if event == "ended":
                    ended = True
                    break
            elif kind == b"A" and owner:
                plugin, modem = owner
                out = modem.audio(samples_of(rest))
                out = bytes(rest and array.array("h", out).tobytes())[:len(rest)]
                tell(sock, b"A" + out.ljust(len(rest), b"\0"))
                while call._in:
                    tell(sock, b"D" + call._in[:1024])
                    del call._in[:1024]
            elif kind == b"A" and not asked:
                for plugin, modem in list(listening):
                    try:
                        if modem.listen(samples_of(rest)):
                            asked = plugin, modem
                            tell(sock, b"C" + plugin.title.encode())
                            break
                    except Exception:
                        log(f"[{plugin.name}] its modem has stopped:\n{traceback.format_exc()}")
                        listening.remove((plugin, modem))
                        if not listening:
                            tell(sock, b"N")
            elif kind == b"D":
                call._out += rest
            elif kind == b"Y":
                owner = asked
            elif kind == b"R":
                asked = None
    except Exception:
        log(f"[{owner[0].name if owner else '?'}] its modem has stopped, and the call with it:\n{traceback.format_exc()}")
        tell(sock, b"H")
        while not ended:                # for the event at the end of the call
            message = hear(sock)
            if not message or message.startswith(b"Eended"):
                values.update(x.split("=", 1) for x in message.decode("utf-8", "replace").splitlines() if "=" in x)
                children += [apart(lambda: run_event(sock, p, "ended", dict(values))) for p in plugins if "ended" in p.events]
                ended = True
    sock.close()
    for pid in children:
        os.waitpid(pid, 0)
        stop(pid)


# --- services -------------------------------------------------------------------

def services():
    """Runs the plugins that are to be there all the time, calls or none. New
    ones, and changed settings, are noticed within seconds."""
    running = {}                        # name -> (pid, what it was started from)
    again = {}                          # name -> not before

    def over(*_):
        for pid, _ in running.values():
            stop(pid)
        os._exit(0)

    signal.signal(signal.SIGTERM, over)
    signal.signal(signal.SIGINT, over)
    quiet_signals()
    while True:
        wanted = {}
        for p in active():
            if p.service:
                try:
                    wanted[p.name] = p, (str(p.path), stamp(p), tuple(p.settings.items()))
                except OSError:
                    pass                # being replaced just now
        for name, (pid, source) in list(running.items()):
            ended = os.waitpid(pid, os.WNOHANG)[0]
            if ended or name not in wanted or wanted[name][1] != source:
                stop(pid)
                if ended:
                    log(f"[{name}] its service has ended")
                    again[name] = time.monotonic() + 10
                else:
                    os.waitpid(pid, 0)
                del running[name]
        for name, (p, source) in wanted.items():
            if name not in running and time.monotonic() >= again.get(name, 0):
                running[name] = apart(lambda: p.function("service")(p)), source
                log(f"[{name}] its service runs")
        time.sleep(3)


def stamp(plugin):
    """Changes when the plugin's files do."""
    files = [plugin.path] if plugin.zipped else sorted((plugin.path / plugin.inside).rglob("*"))
    return tuple((f.name, f.stat().st_mtime_ns, f.stat().st_size) for f in files)


# --- for setup.sh ---------------------------------------------------------------

def describe():
    """A line for each plugin, and below it one for each setting and page."""
    off = turned_off()
    for path, p, problem in find():
        if problem:
            print("bad", clean(path.name, 60), problem, sep=SEP)
            continue
        does = [text for has, text in ((p.caller, "caller program"), (p.events, "call events"), (p.modem, "modem"), (p.service, "service")) if has]
        print("plugin", p.name, "off" if p.name in off else "on", p.title, p.version, ", ".join(does) or "menu",
              p.description, clean(path.name, 60), sep=SEP)
        for o in p.options:
            value = p.settings[o["key"]]
            if isinstance(value, bool):
                value = "y" if value else "n"
            print("setting", p.name, o["key"], o["type"], clean(o.get("label") or o["key"], 60), clean(value),
                  " ".join(clean(c, 40).replace(" ", "_") for c in o.get("choices", [])), sep=SEP)
        for page, title in p.pages:
            print("page", p.name, page, title, sep=SEP)


def main(what="", *args):
    if what == "call" and len(args) == 1:
        call_host(int(args[0]))
    elif what == "services" and not args:
        services()
    elif what == "describe" and not args:
        describe()
    elif what == "check" and len(args) == 1:
        try:
            p = Plugin(args[0])
            if p.read("plugin.py") is not None:
                compile(p.read("plugin.py"), "plugin.py", "exec")
        except (Problem, SyntaxError) as e:
            raise SystemExit(f"{clean(e)}")
        except (KeyError, FileNotFoundError):
            raise SystemExit("no plugin.py in it")
        print(p.name, p.title, p.version, sep=SEP)
    elif what == "page" and len(args) == 2:
        for _, p, _ in find():
            if p and p.name == args[0] and args[1] in dict(p.pages):
                p.function("page")(args[1], p)
                return
        raise SystemExit("There is no such page")
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main(*sys.argv[1:])
