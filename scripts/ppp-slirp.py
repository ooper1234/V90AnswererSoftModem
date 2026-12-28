#!/usr/bin/python3
"""Local PPP networking without kernel PPP support.

Use --pppd /absolute/path/ppp-slirp.py. The daemon passes a duplex socket
as FD 45. Client IP/DNS are 10.0.2.15/10.0.2.3. Native pppd address,
DNS and hook arguments do not apply to this backend.

Callers need no login unless PPP_USER and PPP_PASSWORD are set in the
environment, or there are users in PPP_USERS_FILE (/etc/v90-ppp/users): then
SLiRP requires PAP and accepts only those usernames and passwords ("Login
incorrect" otherwise). The file has a line for each user, name:hash, with the
hash as crypt(3) makes it (openssl passwd -6); it is read for every call, so
a change needs no restart. --auth on the daemon without any login is refused,
as there would be nothing to check one against.
"""
import os
from pathlib import Path
import secrets as random_secrets
import sys
import tempfile

user = os.environ.get("PPP_USER", "")
password = os.environ.get("PPP_PASSWORD", "")


def more_users(path):
    """[(name, hash)] from the users file; none if there is no such file.

    Anything wrong with it ends the call: a login that cannot be checked must
    not turn into no login at all.
    """
    try:
        lines = path.read_text().splitlines()
    except FileNotFoundError:
        return []
    found = []
    for number, line in enumerate(lines, 1):
        if not line.strip() or line.startswith("#"):
            continue
        name, _, hashed = line.partition(":")
        if not name or not hashed.startswith("$") or any(c.isspace() for c in line):
            raise SystemExit(f"Line {number} of {path} is not name:hash")
        found.append((name, hashed))
    return found


logins = more_users(Path(os.environ.get("PPP_USERS_FILE") or "/etc/v90-ppp/users"))
want_login = bool(user or password or logins) or "auth" in sys.argv[1:]

fix = Path(__file__).resolve().with_name("slirp-select-fix.so")
if not fix.is_file():
    raise SystemExit("Build scripts/slirp-select-fix.so before starting SLiRP")
os.environ["LD_PRELOAD"] = str(fix)

# SLiRP's own control prompt (telnet 10.0.2.0) is no business of a caller's:
# a password nobody is told. slirp-select-fix.so refuses to start programs too.
args = ["slirp", "-P", "-b", "115200", "dns 1.1.1.1",
        "password " + random_secrets.token_hex(16)]
if want_login:
    if bool(user) != bool(password) or not (user or logins):
        raise SystemExit("A PPP login needs both PPP_USER and PPP_PASSWORD")
    if user:
        logins = [(user, password)] + [(n, h) for n, h in logins if n != user]

    def quoted(s):
        # pppd's secrets syntax: a double-quoted word, \ and " escaped.
        return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'

    # SLiRP reads $HOME/.pap-secrets: a home of its own, private to us.
    home = Path(os.environ.get("TMPDIR", "/tmp")) / f"slirp-login-{os.getuid()}"
    home.mkdir(mode=0o700, exist_ok=True)
    os.chmod(home, 0o700)
    secrets = home / ".pap-secrets"
    fd, part = tempfile.mkstemp(dir=home)       # two calls may be here at once
    with os.fdopen(fd, "w") as f:
        for name, secret in logins:
            f.write(f"{quoted(name)} * {quoted(secret)} *\n")
    os.replace(part, secrets)
    os.environ["HOME"] = str(home)
    args += ["+pap", "auth"]

os.dup2(45, 0)
os.close(45)
os.execv("/usr/bin/slirp", args)
