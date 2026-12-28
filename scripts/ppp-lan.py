#!/usr/bin/python3
"""PPP with the caller on the server's own local network, through real pppd.

ppp-slirp.py runs this for a call (file descriptor 45) when PPP_LAN_POOL is
set:

  PPP_LAN_POOL  the callers' addresses, "192.168.1.240-192.168.1.249": free
                ones on the local network, outside what the router gives out
  PPP_LAN_IP    the server's own address there
  PPP_LAN_DNS   the DNS server callers are told

Each call gets a free address of the pool, or the address its user has in the
users file (ppp_users.py). The server answers for it on the network (proxy
ARP), so the caller is reached like any computer there. Broadcasts are not
passed on. A login is always required: this is the local network.

Calls from one computer with the same login that ask for Multilink PPP become
one connection, with one address.

It needs /dev/ppp and the right to change the network (deploy/compose.lan.yaml).
pppd also runs this file, as /etc/ppp/ip-pre-up, before a caller's address is
used: a user with an address of their own who calls again takes it over from
the call before.
"""
import fcntl
import ipaddress
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

import ppp_users

RUN = Path("/run/v90-ppp")
PRE_UP = Path("/etc/ppp/ip-pre-up")
SECRETS = Path("/etc/ppp/pap-secrets")


def log(text):
    print(time.strftime("%F %T"), text, file=sys.stderr, flush=True)


def is_pppd(pid):
    try:
        return Path(f"/proc/{pid}/comm").read_text().strip() == "pppd"
    except OSError:
        return False


def pre_up(remote):
    """End an earlier call that still has this address."""
    ours = os.environ.get("PPPD_PID", "")
    mark = RUN / f"address-{remote}"
    before = mark.read_text().strip() if mark.exists() else ""
    if before.isdigit() and before != ours and is_pppd(before):
        os.kill(int(before), signal.SIGTERM)
        for _ in range(50):
            if not is_pppd(before):
                break
            time.sleep(0.1)
        else:
            os.kill(int(before), signal.SIGKILL)
    mark.write_text(ours)


def addresses(pool):
    first, _, last = pool.partition("-")
    first, last = ipaddress.IPv4Address(first.strip()), ipaddress.IPv4Address((last or first).strip())
    if not 0 <= int(last) - int(first) < 256:
        raise SystemExit(f"PPP_LAN_POOL is not a range of up to 256 addresses: {pool}")
    return [str(ipaddress.IPv4Address(n)) for n in range(int(first), int(last) + 1)]


def let_through():
    """Docker's firewall drops what the server passes on for others."""
    def run(*command):
        try:
            return subprocess.run(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0
        except OSError:
            return False

    for tool, chain in (("iptables", "DOCKER-USER"), ("iptables-legacy", "DOCKER-USER"), ("iptables", "FORWARD")):
        if not run(tool, "-w", "-n", "-L", chain):
            continue
        for way in ("-i", "-o"):
            rule = (chain, way, "v90ppp+", "-j", "ACCEPT")
            if not run(tool, "-w", "-C", *rule) and not run(tool, "-w", "-I", *rule):
                log(f"{tool} would not let callers through {chain}")
        return
    log("no iptables chain to let callers through")


def main():
    # The modem ignores the end of its children, and that is inherited.
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    here = str(ipaddress.IPv4Address(os.environ["PPP_LAN_IP"]))
    dns = os.environ.get("PPP_LAN_DNS") or "1.1.1.1"
    pool = addresses(os.environ["PPP_LAN_POOL"])
    logins, _ = ppp_users.logins()
    if not logins:
        raise SystemExit("Callers on the local network need a login, and there is none")
    if not os.path.exists("/dev/ppp"):
        raise SystemExit("There is no /dev/ppp: run setup.sh again")
    if Path("/proc/sys/net/ipv4/ip_forward").read_text().strip() != "1":
        log("net.ipv4.ip_forward is 0: callers reach this server and nothing else")

    RUN.mkdir(mode=0o700, exist_ok=True)
    taken = {address for _, _, address in logins} | {here}
    # With the pool full, users with an address of their own still get on (two
    # calls each: one may be hanging).
    spare = [f"own{n}" for n in range(2 * sum(1 for login in logins if login[2]))]
    for number, remote in enumerate(pool + spare):
        if remote in taken:
            continue
        # Held by pppd, which takes this process over, until the call ends.
        lock = os.open(RUN / f"pool-{remote}", os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            os.close(lock)
            continue
        os.set_inheritable(lock, True)
        break
    else:
        raise SystemExit("Every address of the pool is in use")

    # All calls share this file, so each address of the pool has lines of its
    # own, under the name that its pppd goes by.
    fd, part = tempfile.mkstemp(dir=SECRETS.parent)
    with os.fdopen(fd, "w") as f:
        for name, secret, own in logins:
            for address in pool:
                f.write(f"{ppp_users.quoted(name)} v90-{address} {ppp_users.quoted(secret)} {own or address}\n")
        for name, secret, own in logins:
            if own:
                f.write(f"{ppp_users.quoted(name)} v90-own {ppp_users.quoted(secret)} {own}\n")
    os.replace(part, SECRETS)
    if PRE_UP.resolve() != Path(__file__).resolve():
        PRE_UP.unlink(missing_ok=True)
        PRE_UP.symlink_to(Path(__file__).resolve())
    let_through()

    if remote in spare:
        log("The pool is full: only a user with an address of their own gets on")
        service, remote = "v90-own", ""
    else:
        log(f"PPP on the local network, {remote} unless the user has an address")
        service = f"v90-{remote}"
    os.dup2(45, 0)
    os.dup2(45, 1)
    os.close(45)
    os.execv("/usr/sbin/pppd", [
        "pppd", "notty", "nodetach", "local", "silent",
        "auth", "require-pap", "papcrypt", "name", service,
        "noipdefault", "nodefaultroute", "proxyarp", "noipv6", "noccp", "novj",
        "multilink",
        "ifname", f"v90ppp{number}", f"{here}:{remote}", "ms-dns", dns,
        "lcp-max-configure", "120", "lcp-restart", "5", "ipcp-restart", "5",
        "lcp-echo-interval", "30", "lcp-echo-failure", "6",
        "debug", "hide-password", "logfd", "2"])


if __name__ == "__main__":
    if Path(sys.argv[0]).name == PRE_UP.name:
        pre_up(sys.argv[5])
    else:
        main()
