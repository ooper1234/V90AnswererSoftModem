#!/usr/bin/python3
"""Local PPP networking without kernel PPP support.

Use --pppd /absolute/path/ppp-slirp.py. The daemon passes a duplex socket
as FD 45. Client IP/DNS are 10.0.2.15/10.0.2.3. Native pppd address,
DNS and hook arguments do not apply to this backend.

Callers need no login unless PPP_USER and PPP_PASSWORD are set in the
environment: then SLiRP requires PAP and accepts only that username and
password ("Login incorrect" otherwise). --auth on the daemon without them
is refused, as there would be nothing to check a login against.
"""
import os
from pathlib import Path
import secrets as random_secrets
import sys

user = os.environ.get("PPP_USER", "")
password = os.environ.get("PPP_PASSWORD", "")
want_login = bool(user or password) or "auth" in sys.argv[1:]

fix = Path(__file__).resolve().with_name("slirp-select-fix.so")
if not fix.is_file():
    raise SystemExit("Build scripts/slirp-select-fix.so before starting SLiRP")
os.environ["LD_PRELOAD"] = str(fix)

# SLiRP's own control prompt (telnet 10.0.2.0) is no business of a caller's:
# a password nobody is told. slirp-select-fix.so refuses to start programs too.
args = ["slirp", "-P", "-b", "115200", "dns 1.1.1.1",
        "password " + random_secrets.token_hex(16)]
if want_login:
    if not user or not password:
        raise SystemExit("A PPP login needs both PPP_USER and PPP_PASSWORD")

    def quoted(s):
        # pppd's secrets syntax: a double-quoted word, \ and " escaped.
        return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'

    # SLiRP reads $HOME/.pap-secrets: a home of its own, private to us.
    home = Path(os.environ.get("TMPDIR", "/tmp")) / f"slirp-login-{os.getuid()}"
    home.mkdir(mode=0o700, exist_ok=True)
    os.chmod(home, 0o700)
    secrets = home / ".pap-secrets"
    part = home / ".pap-secrets.part"
    fd = os.open(part, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(f"{quoted(user)} * {quoted(password)} *\n")
    os.replace(part, secrets)
    os.environ["HOME"] = str(home)
    args += ["+pap", "auth"]

os.dup2(45, 0)
os.close(45)
os.execv("/usr/bin/slirp", args)
