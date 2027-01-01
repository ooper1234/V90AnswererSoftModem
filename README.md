# V90AnswererSoftModem

**The modem engine is a heavily modified
[BinModem](https://github.com/CasualArclamp/BinModem) 1.3.0. See [License and credits](#license-and-credits).**

**V.92 PCM upstream and the Quick Connect answering side were written for this project by Claude, separately from BinModem's own V.92. They build on BinModem's V.90, V.34, V.8bis and error-correction code.**

**Run your own 56k dial-up ISP on a Linux box, with no modem hardware.**

Plug an old modem into a VoIP adapter (ATA), or point a SIP trunk at it, and
this server answers like an ISP's modem bank: V.90 and V.92 56k down to
300 bit/s, V.42 error correction with V.42bis/V.44 compression, and a PPP
internet connection for every caller.

![Dialled in at 53.2 kbit/s, browsing Google in RetroZilla](docs/images/windows-xp-dialup-53k.jpg)

*A Windows XP laptop dialled in through this server: connected at 53.2
kbit/s.*

## Try it now

Dial the public test number from any modem: **+1-616-988-2103**.(down)

use "dialup" for both username and password for PPP internet connection.

You should hear the handshake, get CONNECT, then PPP and the internet. If you
try it, please open an issue with your modem model and the speed you got,
good or bad.

Theres 2 BBSes in my Test number:
1. tuxedocatlounge(both username and password)
2. fozztexx(both username and password)

## Run your own

```sh
git clone https://github.com/ooper1234/V90AnswererSoftModem.git
cd V90AnswererSoftModem
./setup.sh
```

`setup.sh` asks a few questions (ATA or SIP provider, ports, which modes),
then builds and starts Asterisk and the modem answerer in Docker. Installers for Linux and Windows are on the
[latest release](https://github.com/ooper1234/V90AnswererSoftModem/releases/latest).
See [Quick setup](#quick-setup-all-in-one) for the details.

**You need** Linux with Docker (or Windows with Docker Desktop) and a phone
line that stays G.711 u-law end to end: an ATA such as a Linksys PAP2 with a
modem on its phone port, or a SIP trunk that does not re-encode calls. See
[What you need](#what-you-need).

**Status:** experimental, but it works on live calls. V.90, V.92, V.34,
V.32bis and V.22bis are tested with real modems; long-call reliability
depends heavily on the phone line. Every mode and its test status is in the
table below.

## Modulations

Speeds are the most each mode carries; what a call reaches depends on the
line.

| Modulation | Down / up (bit/s) | How it is selected | Status |
|---|---|---|---|
| V.90 | up to 56 000 / 33 600 | V.8, caller offers V.90 | Main mode, live-tested on CX93010 USB |
| V.92 PCM upstream | up to 56 000 / 48 000 | V.8, caller offers V.92; needs `V92_PCM_UPSTREAM=1` | tested on CX93010 USB, US Robotics 5686 |
| V.92 Quick Connect, modem-on-hold | as V.90 | V.8 / V.8bis | Tested on CX93010 USB, US Robotics 5686 |
| U.S. Robotics x2 | up to 56 000 / 33 600 | caller's x2 marker in V.34 phase 2; needs `V90_X2=1`, mu-law only | Tested with US Robotics 5686 |
| K56flex | 32 000–56 000 / V.34 upstream | V.8 bis selects it; needs `V90_K56=1` | Simulation-tested |
| V.34 | up to 33 600 | V.8, or fallback from failed V.90 training | Live-tested with CX93010 USB, US Robotics 5686 |
| V.32terbo | up to 19 200 | the caller's V.32bis rate signal, B13/B14 | Simulation-tested |
| V.32bis / V.32 | 14 400 / 9 600 | V.8, or a legacy caller's AA tone | Live-tested with CX93010 USB |
| V.22bis / V.22 | 2 400 / 1 200 | V.8, or the legacy probe | Live-tested with CX93010 USB |
| V.23 | 1 200 / 75 (or reversed) | V.8, `--v23`, or last in the legacy probe | Connects; PPP untested |
| Bell 212A | 1 200 / 1 200 | legacy probe (2225 Hz mark) | Simulation-tested |
| Bell 202 | 1 200, one way at a time | caller's first words whenever the line is quiet, from pickup on, or its steady 1200 Hz mark; last resort after V.23; or `--b202` | Simulation-tested; see below |
| Bell 103 | 300 / 300 | caller's 1270 Hz, from the answer tone on; legacy probe (2225 Hz mark) | Tested with CX93010 USB, US Robotics 5686 |
| V.21 | 300 / 300 | caller's 980 Hz, from the answer tone on; legacy probe (1650 Hz mark) | Tested with CX93010 USB |
| U.S. Robotics HST | 14 400 / 450 (or 300) | caller's back channel heard during the legacy probe | Simulation-tested; see below |

**Error correction and compression:** V.42 LAPM with V.42bis or V.44 on
V.22bis and faster modes (V.42 on Bell 103 with `B103_V42=1`). HST carries
MNP error correction, with 256-octet frames that shrink on a noisy line.

**Legacy probe.** A caller that does not answer V.8 still hears the answer
tone. After it the server tries, in turn: V.32 (if the caller sent AA),
V.22bis (4 s), V.32 again with its own opening signal (3 s), the Bell mark
for 103 and 212A (3 s), a V.21 mark (2.5 s), then V.23. A caller's own signal
(Bell 103's 1270 Hz, Bell 212A's scrambled marks, V.21's 980 Hz, V.22's
1200 Hz or HST's back channel near 375 Hz) selects its mode straight away.
Bell 103, V.21, HST and Bell 202 are listened for from pickup on, V.8 bis and
the answer tone included, and the line goes quiet for 0.2 s between probes. A
plain 1200 Hz tone held for 4 s is a Bell 202 caller.

**HST** comes from BinModem, which rebuilt it from a Courier V.Everything's
firmware. Its training and pulse shapes are not the Courier's, so a real
U.S. Robotics Courier may not connect; BinModem dialling with `AT+MS=HST`
does. HST 16 800 and 4 800 are not implemented.

**Bell 202** is half duplex: both ends use the same tones, so each sends only
while the other is quiet, and the server waits for the caller to drop its
carrier before it answers. A caller that keeps its carrier on hears nothing.
A caller that waits in silence for something to do (BinModem's `AT+MS=B202`)
is heard the next time the line goes quiet: about 2 s into the call if it has
something to send at once, and within 5 s after that if it sends later. If it
sends nothing, the server speaks first about 28 s in, once V.21 and V.23 have gone unanswered. `--b202` answers
in Bell 202 only, at once. There is no error correction, and the
optional 387 Hz reverse channel is not implemented.

## What you need

- A Linux machine with Docker, or Windows with Docker Desktop (see below).
- Asterisk with `app_audiosocket`.
- A phone line into Asterisk that stays G.711 end to end: an ATA (such as a
  Linksys PAP2) with a modem on its phone port, or a SIP trunk that does
  not re-encode calls. 56k modes need an exact u-law path.

## Quick setup (all in one)

The Releases page has an installer for each system. Each one downloads the
code (or updates the copy it made before, keeping your answers) and then
runs `setup.sh`, which asks the questions, builds and starts everything.

Get them from the [latest release](https://github.com/ooper1234/V90AnswererSoftModem/releases/latest).

**Linux** (the script offers to install Docker on Debian or Ubuntu): download
`Linux_Install_<version>.sh`, then

```sh
bash Linux_Install_*.sh    # into ~/V90AnswererSoftModem; or: bash Linux_Install_*.sh /opt/v90
```

**Windows**: download `Windows_Install_<version>.exe` and run it. It needs
[Docker Desktop](https://www.docker.com/products/docker-desktop/) 4.34 or
later with host networking on (Settings > Resources > Network > *Enable
host networking*), because the containers use host networking to be on
your local network. It checks both, offers to install Docker Desktop with
winget, puts the code in `%USERPROFILE%\V90AnswererSoftModem` (or
`--dir D:\v90`), and runs `setup.sh` in a small helper container. Allow
Docker Desktop through Windows Firewall on private networks when asked.
Run it with `status`, `logs`, `restart`, `stop` or `uninstall` after it to do what
`./setup.sh` does with them. Windows is new and less tested than Linux.

Or by hand, on Linux:

```sh
git clone https://github.com/ooper1234/V90AnswererSoftModem.git
cd V90AnswererSoftModem
./setup.sh
```

To build the Release files (Go 1.22+): `tools/setup-windows/build.sh v1.0.1`
writes `dist/Windows_Install_V1.0.1.exe`, `dist/Linux_Install_V1.0.1.sh` and
`dist/SHA256SUMS`.

It asks for everything it needs: this machine's address, whether modems
call through an ATA or a SIP provider (or both), the ATA's account or the
provider's details, ports, and which optional modes to turn on (x2, V.92
PCM upstream, Quick Connect and V.8bis), and whether PPP callers must log in
with a username and password. Press Enter to take the suggested answer in
brackets; a mistyped answer is simply asked again.

- **Providers:** SignalWire and Callcentric are built in (pick one and give
  your account details); any other SIP provider works with its server,
  username and password.
- **Behind a router**, it looks up your public address and suggests it.
- **Ports** in use by something else are pointed out while you are asked,
  with a chance to choose others.
- **Running it again** opens [the menu](#the-menu).

Then it writes the configuration, builds and starts the containers, checks them, and prints the settings to type into your ATA.

### The menu

Once the server is set up, `./setup.sh` opens a menu, like an old BBS. Type a
letter and press Enter:

```
   [M] Modem Config           x2, PCM upstream, Quick Connect
   [S] SIP Config             ATA (2 lines), Callcentric
   [I] Internet Config        through this server
   [U] User Config            3 users
   [N] Network Config         192.168.1.50, SIP port 5060
   [R] Recording              off
   [P] Plugins                2

   [T] Status                 what is running, recent calls
   [L] Live Log               watch calls as they happen
   [H] How to Connect         what to type into the ATA and the PC
   [C] Server Control         restart, stop, update and more
```

Changed settings wait until you choose **A** (Apply Changes), so the server
restarts only once; **X** undoes them. Users count from the next call, without
a restart. If there is newer code than the server was built from (after running
an installer again, say), it offers to build it first.

The same things as single commands:

| Command | Does |
|---|---|
| `./setup.sh` | The menu (the first time: the questions) |
| `./setup.sh status` | What is running, registrations, recent calls |
| `./setup.sh status --show-password` | The same, plus the ATA's password |
| `./setup.sh logs` | Follow the logs |
| `./setup.sh user add NAME` | Add a PPP user (also `user list`, `user password NAME`, `user remove NAME`) |
| `./setup.sh plugin` | The [plugins](#plugins) (also `plugin add FILE`, `plugin on NAME`, `plugin off NAME`, `plugin set NAME`, `plugin remove NAME`) |
| `./setup.sh ppp lan` / `slirp` | Put callers on your local network (pppd), or behind the server (SLiRP) |
| `./setup.sh apply` | Use what you changed in `deploy/generated/settings.env`, with no questions |
| `./setup.sh rebuild` | Build it again and start it, with the saved settings |
| `./setup.sh update` | Update to the newest version now |
| `./setup.sh autoupdate on` / `off` | Update by itself every night, or not |
| `./setup.sh restart` / `stop` | Restart or stop it |
| `./setup.sh uninstall` | Remove the containers and images (settings stay) |

**Automatic updates** are off unless you say yes when it asks. Each night
between 4 and 6 it then looks for a newer version, builds it while the old one
keeps answering, waits until no call is on, and switches over. If the new
version does not build or start, it goes back to the one before and waits for
a newer one. Your settings are kept. What it did is in
`deploy/logs/update.log`. On Windows, run the installer again to update.

Settings and passwords are kept in `deploy/generated/`, readable only by
you. The first build takes several minutes. See
[Configuration](#configuration) to change things afterwards.

### Plugins

Drop a plugin's `.zip` in the `plugins/` folder, and the server reads it from
the next call on. Plugins can be programs for callers, react to calls, add new
kinds of modems, run in the background, and have settings in the menu. Four
examples come with it, one of which puts callers through to a virtual machine
or DOSBox. [How to use and write them](plugins/README.md).

For your own Asterisk instead, or no Docker, install by hand:

## Install

### Native build

Install a current Rust toolchain (edition 2024, via https://rustup.rs),
GCC, CMake, Python 3 and either `slirp` or `ppp`. On Ubuntu or Debian:

```sh
sudo apt-get update
sudo apt-get install build-essential cmake python3 slirp ppp
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
git clone https://github.com/ooper1234/V90AnswererSoftModem.git
cd V90AnswererSoftModem
sh scripts/build-v90.sh
```

That builds `build/sm_daemon`. Start it with PPP through userspace SLiRP
(no root needed):

```sh
./build/sm_daemon --listen 127.0.0.1 --port 9093 --v90 --v34 \
    --pppd "$PWD/scripts/ppp-slirp.py" \
    --local-ip 10.0.2.2 --peer-ip 10.0.2.15 --dns1 10.0.2.3 \
    --log-dir /tmp/v90 --debug
```

`./build/sm_daemon --help` lists every option.

### Docker

```sh
docker build -t v90-answerer .
docker run -d --name v90-answerer --network container:<your-asterisk-container> v90-answerer
```

The image starts the same command as above. Sharing Asterisk's network
namespace lets AudioSocket reach `127.0.0.1:9093`.

### Optional modes

Turn on x2, V.92 PCM upstream, Quick Connect or V.8bis with environment
variables; see [Modem options](#modem-options).

## Configuration

### With setup.sh

The easiest way to change anything is [the menu](#the-menu) that
`./setup.sh` opens. Applying a change there rewrites the configuration and
restarts the containers.

It keeps these files in `deploy/generated/`:

| File | Holds |
|---|---|
| `settings.env` | Your answers, including passwords |
| `answerer.env` | The modem's options (the variables below) |
| `pjsip.conf` | Asterisk's SIP accounts: the ATA and the SIP provider |
| `extensions.conf` | Which numbers reach the modem |
| `rtp.conf` | The RTP audio port range |
| `stack.env` | The internal AudioSocket ports |

To change a modem option that setup.sh does not ask about, edit
`deploy/generated/answerer.env` and run `./setup.sh restart`. Applying
changes in the menu rewrites that file, so set those options again after it.

`deploy/` also has examples of `settings.env`, `answerer.env` and `stack.env`,
with every option commented out and no real passwords, for setting the server
up by hand.

### Modem options

The answerer reads these environment variables (`answerer.env` with
setup.sh, `-e` with Docker, or the shell when run natively). `1` turns an
option on and `0` off.

| Variable | setup.sh | Effect |
|---|---|---|
| `V90_X2` | asked | Answer U.S. Robotics x2 callers (mu-law lines only) |
| `V90_K56` | asked | Answer K56flex callers, selected by V.8 bis (simulation-tested). An alternative to `V90_X2`, not a setting to combine with it |
| `V92_PCM_UPSTREAM` | asked | Offer V.92 PCM upstream |
| `V92_PCM_ECHO` | `1` | `1`: design the upload for a line with echo (safe on every line). `auto`: decide per call from the echo canceller, faster on echo-free digital lines |
| `V92_QUICK_CONNECT`, `V92_QC_ANSWER` | asked (Quick Connect) | Answer V.92 Quick Connect |
| `V8BIS_ENABLE` | asked (V.8bis) | Answer with V.8bis signalling |
| `V92_QC_V8BIS` | follows V.8bis | `0`: Quick Connect only after the answer tone, not inside V.8bis |
| `V92_QC_DELAY_COMPENSATION` | `1` | Accept late Quick Connect replies on long-delay lines |
| `V90_COMPRESSION` | on | `0` keeps V.42 but turns compression off |
| `V90_ERROR_CONTROL` | on | `0` turns V.42 off (testing only) |
| `B103_V42` | off | V.42 on Bell 103 |
| `V22_V42` | on | `0` turns V.42 off on V.22bis |
| `ECHO_TAPS` | `256` | Length of the echo canceller |
| `PPP_USER`, `PPP_PASSWORD` | asked (login) | With SLiRP: the PAP login PPP callers must give; unset means no login, unless there are [users](#several-users) |

### Command-line options

The answerer program (`sm_daemon`) also takes options; setup.sh sets them
in `deploy/compose.yaml`. The main ones:

| Option | Does |
|---|---|
| `--listen ADDR`, `--port N` | Where it waits for Asterisk's AudioSocket |
| `--v90` | V.90/V.92 with the BinModem engine (implies `--binmodem`) |
| `--v34` | Offer V.34 (and the legacy modes) |
| `--pppd PATH` | The PPP program: `scripts/ppp-slirp.py` for SLiRP, or pppd |
| `--local-ip`, `--peer-ip`, `--dns1`, `--dns2` | PPP addresses for each caller |
| `--auth` | Require a PAP login (needs pap-secrets) |
| `--log-dir DIR` | Folder for per-call logs |
| `--echo --no-ppp` | Byte-for-byte echo instead of PPP, for testing |
| `--v23`, `--v32bis`, ... | Answer only that one mode |
| `--debug` | More detail in the logs |

`sm_daemon --help` lists them all.

### Audio pacer

With setup.sh, calls pass through `server-files/audio_pace.py`, which
evens out late and lost packets. Its settings are in `deploy/compose.yaml`
(`PACE_TX_LEAD` is how many 20 ms frames it keeps ready; `5` suits most
lines). After editing that file, run `./setup.sh restart`.

## Asterisk setup

Send the modem number to the answerer with AudioSocket:

```ini
[from-ata]
exten => 5551000,1,Answer()
 same => n,AudioSocket(00000000-0000-0000-0000-000000000090,127.0.0.1:9093)
 same => n,Hangup()
```

`127.0.0.1` works when Asterisk and the answerer share a machine or network
namespace. Example endpoint and dialplan files are in `asterisk/`; replace
their example credentials. Keep the AudioSocket port reachable only by
Asterisk.

Allow only `ulaw` on the modem's endpoint and turn off direct media. For
calls over the internet, a steady audio clock matters: the patched
`app_audiosocket` in [scripts/asterisk](scripts/asterisk/README.md) keeps
the modem's sample timing through lost packets.

### ATA settings

On the ATA's modem port:

- Codec G.711 **u-law** only.
- Silence suppression, echo cancellation and echo suppression off.
- A small fixed jitter buffer.
- Modem mode on if the ATA has one (on a PAP2, dial `*99` before
  the number, for example `*995551000`).

## Dialling in

From Windows, create a **Dial-up** connection on the modem and dial the
modem number (`*995551000` on a PAP2). No username or password is needed
with the default SLiRP backend, unless you chose a dial-up login in
`setup.sh` or added users: then enter that username and password. Set the
connection's DNS to `10.0.2.3`.

To make a modem prefer V.90, add an extra initialisation command such as:

```text
AT+MS=V90,0,300,33600,300,56000
```

A terminal program (`ATDT5551000`) shows CONNECT, but only a PPP dialler
gets a network connection. `CONNECT 115200` is the serial port's speed, not
the line's.

Several modems can call at once: each call runs in its own process with its
own training, error correction and PPP.

### Two modems as one connection (multilink)

Two modems on one computer can share a connection that is up to twice as fast.
At home:

1. Run `./setup.sh`, and turn on the second local line in SIP Config. Each
   line gets its own SIP login; a two-line ATA such as the PAP2 takes both.
2. Choose "On your local network" in Internet Config as well (see
   [below](#callers-on-your-local-network)): SLiRP cannot join calls. Then
   apply the changes.
3. On the computer, turn on multilink for both modems and dial the same number
   with the same PPP username on each. In Windows, tick both modems in the
   connection's properties and "All devices call the same numbers".

The two calls then get one address between them. If one drops, the other goes
on. (The [older separate backend](scripts/multilink/README.md) does this
without the local network.)

### Several users

To give each person their own login, run this in the server's folder, with
their username in place of `mike`:

```sh
./setup.sh user add mike
```

It then asks for mike's password, twice. Nothing shows while you type, and the
password does not go in the command itself. Usernames can have letters, digits
and `.` `_` `@` `-`, but no spaces, so no quotes are needed. Capitals count:
`Mike` and `mike` are two users. Run it again for the next person.

| Command | Does |
|---|---|
| `./setup.sh user add mike` | Add mike, and ask for a password |
| `./setup.sh user password mike` | Change mike's password later |
| `./setup.sh user remove mike` | Remove mike |
| `./setup.sh user list` | Show who can log in |

Or edit `deploy/generated/ppp/users.env` yourself, with a line for each user:

```sh
mike=password
anna="a password with spaces"
joe=password 192.168.1.245
```

(The address after joe's password is for [callers on your local
network](#callers-on-your-local-network) only.) Both ways work together, but
`setup.sh` stores passwords hashed, which is better. Keep the file to yourself
either way, as a hash from it is enough to log in.

A change counts from the next call, without a restart. With at least one user
(or the login that `setup.sh` asks for, which goes on working) every PPP
caller has to log in; with none, anyone gets online. A line that cannot be
read is skipped, and `./setup.sh logs` says so. An update keeps the users.

### Callers on your local network

Normally callers are hidden behind the server (SLiRP): they reach the internet
and your network, but nothing can connect to them. For LAN games, say, `setup.sh`
can put them on your local network instead, each with an address there. Run
`./setup.sh ppp lan` (and `./setup.sh ppp slirp` to go back), and give a range
of free addresses outside your router's DHCP range, like
`192.168.1.240-192.168.1.249`. Each caller gets a free one. To give someone
always the same one, also outside that range if you like:

```sh
./setup.sh user add mike 192.168.1.245
./setup.sh user address mike 192.168.1.246    # change it
./setup.sh user address mike any              # any free one again
```

Good to know:

- Every caller must log in, and is then on your network like any computer
  there. Only add people you trust.
- It needs Linux on your own network: not Docker Desktop on Windows, and not a
  rented server. It uses the real `pppd` and the kernel's PPP.
- Broadcasts are not passed on, so a game may not show up in a list of LAN
  games. Join by typing the other computer's IP address.

### Recording calls

`setup.sh` can record calls (Recording in the menu; off by default). Then every call's sound
goes to `deploy/recordings/`, as three WAV files named after the time it
started (UTC): both sides together, and `-caller` and `-server` alone. That is
about 3 MB for each minute. Nothing is deleted by itself, so tidy up now and
then; with less than 1 GB of disk space left, calls are not recorded.

Many places require you to tell callers that they are recorded. What a caller
sends, passwords too, can be worked out from a recording, so take care whom you
give one.

## PPP options

- **SLiRP (default):** userspace, no root or kernel PPP needed. Callers get
  `10.0.2.15` and DNS `10.0.2.3`; traffic leaves through the server's own
  internet connection. No login, unless `PPP_USER` and `PPP_PASSWORD` are
  set in the answerer's environment (`setup.sh` asks) or there are users in
  the file `PPP_USERS_FILE` (default `/etc/v90-ppp/users.env`; see
  [Several users](#several-users)): then PPP requires PAP with one of those
  logins, and refuses any other ("Login incorrect").
- **Native pppd:** on a host with `/dev/ppp`, leave out `--pppd` and run as
  root with your own addresses (`--local-ip`, `--peer-ip`, `--dns1`).
  `--auth` requires PAP secrets. Set up IP forwarding and NAT yourself.

## Testing and troubleshooting

Run the tests:

```sh
cargo test --release --manifest-path third_party/BinModem/Cargo.toml -p binmodemffi -p datapump -p ec
cmake --build build --target legacy_detect_test && ./build/legacy_detect_test
python3 -m pytest server-files/tests     # the audio pacer
```

For a byte-for-byte echo endpoint instead of PPP, run a second daemon on
another port with `--echo --no-ppp` and point a separate extension at it.

If a modem connects but no data flows, check the per-call logs in the
`--log-dir` folder, the PPP child log there, and the AudioSocket address
and port. If DNS fails, check the client's DNS setting.

More detail on each mode is in [docs](docs/): V.8, V.22bis, V.23, V.32,
V.34, V.42, V.90/V.92.

## License and credits

GNU GPL v3; see `LICENSE`. The vendored BinModem is GPL-3.0-or-later; its
license and notices are in `third_party/BinModem/`. BinModem upstream:
https://github.com/CasualArclamp/BinModem

The optional SLiRP backend has its own license. This product includes
software developed by Danny Gasparovski (https://slirp.sourceforge.net/).
The Asterisk patches in `scripts/asterisk/` keep Asterisk's GPL version 2.
