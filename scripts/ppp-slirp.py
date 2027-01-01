#!/usr/bin/python3
"""Local PPP networking without kernel PPP support.

Use --pppd /absolute/path/ppp-slirp.py. The daemon passes a duplex socket
as FD 45. Client IP/DNS are 10.0.2.15/10.0.2.3. Native pppd address,
DNS and hook arguments do not apply to this backend.

Callers need no login unless there is one in PPP_USER and PPP_PASSWORD or in
the users file (see ppp_users.py): then SLiRP requires PAP and accepts only
those usernames and passwords ("Login incorrect" otherwise). --auth on the
daemon without any login is refused, as there would be nothing to check one
against.

Plugins for callers (v90_plugins.py) come before PPP, for those who ask.

With PPP_LAN_POOL set, callers go on the local network instead: ppp-lan.py.
"""
import os
from pathlib import Path
import secrets as random_secrets
import sys
import tempfile

import ppp_users

if os.environ.get("V90_PLUGINS"):
    try:
        import v90_plugins
        v90_plugins.before_ppp(45)
    except Exception as e:      # PPP works without them
        print(f"plugins: no menu for this caller: {e!r}", file=sys.stderr, flush=True)

if os.environ.get("PPP_LAN_POOL"):
    lan = Path(__file__).resolve().with_name("ppp-lan.py")
    os.execv(sys.executable, [sys.executable, str(lan)])

logins, want_login = ppp_users.logins()
want_login = want_login or "auth" in sys.argv[1:]

fix = Path(__file__).resolve().with_name("slirp-select-fix.so")
if not fix.is_file():
    raise SystemExit("Build scripts/slirp-select-fix.so before starting SLiRP")
os.environ["LD_PRELOAD"] = str(fix)

# SLiRP's own control prompt (telnet 10.0.2.0) is no business of a caller's:
# a password nobody is told. slirp-select-fix.so refuses to start programs too.
args = ["slirp", "-P", "-b", "115200", "dns 1.1.1.1",
        "password " + random_secrets.token_hex(16)]
if want_login:
    if not logins:
        raise SystemExit("A PPP login is required, but there is none to check")

    # SLiRP reads $HOME/.pap-secrets: a home of its own, private to us.
    home = Path(os.environ.get("TMPDIR", "/tmp")) / f"slirp-login-{os.getuid()}"
    home.mkdir(mode=0o700, exist_ok=True)
    os.chmod(home, 0o700)
    secrets = home / ".pap-secrets"
    fd, part = tempfile.mkstemp(dir=home)       # two calls may be here at once
    with os.fdopen(fd, "w") as f:
        for name, secret, _ in logins:
            # No address after the password: SLiRP takes a "*" there for a
            # computer's name, and takes the caller's address away again.
            f.write(f"{ppp_users.quoted(name)} * {ppp_users.quoted(secret)}\n")
    os.replace(part, secrets)
    os.environ["HOME"] = str(home)
    args += ["+pap", "auth"]

os.dup2(45, 0)
os.close(45)
os.execv("/usr/bin/slirp", args)
