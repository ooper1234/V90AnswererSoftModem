#!/usr/bin/env python3
"""Gives a caller your BBS, the internet (PPP), or the choice of both.

The modem runs this as its --pppd, with the call as file descriptor 45.
Two environment variables say what to do:

  V90_SERVICE  both  a computer that starts PPP gets the internet, and
                     anyone else gets the BBS (the default)
               bbs   everyone gets the BBS
               ppp   everyone gets the internet
  BBS_PROGRAM  your BBS: a Python file, or any program that can be run

The BBS talks to the caller through file descriptor 45. When it ends, the
call ends, unless it ends with exit code 10: then the caller gets PPP.
See docs/make-a-bbs.md.
"""
import os
from pathlib import Path
import select
import signal
import socket
import subprocess
import sys
import time

PPP = Path(__file__).resolve().with_name("ppp-slirp.py")
GO_ONLINE = 10          # the BBS's exit code for "put this caller on the internet"
LISTEN = 5              # seconds to see whether a computer starts PPP
LAST_WORDS = 4          # seconds for the end of the BBS to reach the caller


def log(text):
    print(time.strftime("%F %T"), text, flush=True)


def start_ppp():
    log("PPP")
    os.execv(sys.executable, [sys.executable, str(PPP), *sys.argv[1:]])


def starts_ppp(call):
    """Is this a computer that wants PPP? Leaves what PPP sent to be read by it.

    A person need not wait for this to end: any key brings the BBS.
    """
    end = time.monotonic() + LISTEN
    while (left := end - time.monotonic()) > 0:
        if not select.select([call], [], [], left)[0]:
            break
        seen = call.recv(256, socket.MSG_PEEK)
        if not seen:
            raise SystemExit("the caller hung up")
        if b"\x7e\xff" in seen or b"\xff\x7d\x23" in seen:
            return True
        if not (b"\x7e" in seen or b"\xff" in seen) and any(b in b"\r\n" or 32 <= b < 127 for b in seen):
            call.recv(len(seen))
            break
        time.sleep(0.1)
    return False


def run_bbs(call, service):
    """Run the BBS for this caller; its exit code, or None if it cannot run."""
    program = Path(os.environ.get("BBS_PROGRAM") or "/bbs/my-bbs.py").resolve()
    if not program.is_file():
        log(f"there is no BBS at {program}")
        return None
    command = [sys.executable, "-u", str(program)] if program.suffix == ".py" else [str(program)]
    env = {k: v for k, v in os.environ.items() if k not in ("PPP_USER", "PPP_PASSWORD")}
    env.update(HOME=str(program.parent), V90_SERVICE=service)
    # The modem ignores the end of its children, and this program inherits that;
    # with it, the BBS's exit code would be lost.
    as_it_was = signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    who = {}
    owner = program.parent.stat()
    if os.getuid() == 0 and owner.st_uid != 0:
        # As the person the folder belongs to, not as root.
        who = dict(user=owner.st_uid, group=owner.st_gid, extra_groups=[])
    try:
        bbs = subprocess.Popen(command, pass_fds=[call.fileno()], cwd=program.parent, env=env,
                               stdin=subprocess.DEVNULL, start_new_session=True, **who)
    except OSError as e:
        log(f"the BBS cannot be started: {e}")
        return None

    def hung_up(*_):
        try:
            os.killpg(bbs.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        os._exit(0)

    signal.signal(signal.SIGTERM, hung_up)      # the modem says the call is over
    code = bbs.wait()
    signal.signal(signal.SIGCHLD, as_it_was)
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    log(f"the BBS ended with code {code}")
    return code


def main():
    service = os.environ.get("V90_SERVICE") or "both"
    if service == "ppp":
        start_ppp()
    call = socket.socket(fileno=45)
    os.set_inheritable(45, True)
    if service == "both" and starts_ppp(call):
        start_ppp()
    code = run_bbs(call, service)
    if code == GO_ONLINE and service == "both":
        start_ppp()
    try:
        if code not in (0, GO_ONLINE):
            call.sendall(b"\r\n\r\nThe BBS has a problem. Please call again later.\r\n")
        # What the caller still types is read and dropped; stop if they hang up.
        end = time.monotonic() + LAST_WORDS
        while (left := end - time.monotonic()) > 0:
            if select.select([call], [], [], left)[0] and not call.recv(4096):
                break
    except OSError:
        pass


if __name__ == "__main__":
    main()
