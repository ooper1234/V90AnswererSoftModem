"""Who may log in to PPP, for ppp-slirp.py and ppp-lan.py.

The one login setup.sh asks for comes in PPP_USER and PPP_PASSWORD. More are
in PPP_USERS_FILE (/etc/v90-ppp/users.env), a line each:

  mike=password
  anna="a password with spaces"
  joe=password 192.168.1.245        always this address (ppp-lan.py only)

`setup.sh user add` puts a crypt(3) hash there instead of the password. The
file is read for every call, so a change needs no restart.
"""
import ctypes
import ctypes.util
import hmac
import ipaddress
import os
from pathlib import Path
import re
import secrets
import shlex
import sys

NAME = re.compile(r"[A-Za-z0-9_.@-]{1,64}")
HASH = re.compile(r"\$[156y]\$[^\s:]+")


def hashed(password):
    """The password's crypt(3) hash; a hash is left as it is."""
    if HASH.fullmatch(password):
        return password
    # The library pppd and SLiRP check with. (Python's own crypt module is
    # gone from 3.13 on.)
    library = ctypes.CDLL(ctypes.util.find_library("crypt") or "libcrypt.so.1")
    library.crypt.restype = ctypes.c_char_p
    made = library.crypt(password.encode(), b"$6$" + secrets.token_hex(8).encode())
    if not made or not made.startswith(b"$6$"):
        raise SystemExit("The passwords cannot be hashed")
    return made.decode()


def matches(password, secret):
    """Whether this is the password of a hash; never, where there is no hash."""
    library = ctypes.CDLL(ctypes.util.find_library("crypt") or "libcrypt.so.1")
    library.crypt.restype = ctypes.c_char_p
    # Takes as long for a name that does not exist.
    made = library.crypt(password.encode(), (secret or "$6$nobody$").encode()) or b"*"
    return secret is not None and hmac.compare_digest(made, secret.encode())


def logins():
    """([(name, hash, address or None)], whether a login is required).

    A line that cannot be read is left out and logged, but still means that
    there are to be logins: a slip in the file must not let everyone in.
    """
    user, password = os.environ.get("PPP_USER", ""), os.environ.get("PPP_PASSWORD", "")
    found, required = {}, bool(user or password)
    path = Path(os.environ.get("PPP_USERS_FILE") or "/etc/v90-ppp/users.env")
    try:
        lines = path.read_text("utf-8-sig").splitlines()
    except FileNotFoundError:
        lines = []
    for number, line in enumerate(lines, 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        required = True
        name, _, rest = line.partition("=")
        name = name.strip()
        try:
            words = shlex.split(rest)
            if not NAME.fullmatch(name) or not 1 <= len(words) <= 2 or not words[0] or len(words[0].encode()) > 255:
                raise ValueError
            address = str(ipaddress.IPv4Address(words[1])) if len(words) == 2 else None
        except ValueError:
            print(f"{path}: line {number} is not name=password; left out", file=sys.stderr, flush=True)
            continue
        found[name] = (name, hashed(words[0]), address)
    if user and password:
        found[user] = (user, hashed(password), None)
    return list(found.values()), required


def quoted(text):
    """A word for a pap-secrets file: in double quotes, with \\ and " escaped."""
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'
