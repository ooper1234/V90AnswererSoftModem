# V90AnswererSoftModem

**The modem engine is a heavily modified
[BinModem](https://github.com/CasualArclamp/BinModem) 1.3.0; fax uses
BinModem 5.10.0 with a patch. See [License and credits](#license-and-credits).**

**V.92 PCM upstream and the Quick Connect answering side were written for this project by Claude, separately from BinModem's own V.92. They build on BinModem's V.90, V.34, V.8bis and error-correction code.**

**Run your own 56k dial-up ISP on a Linux box, with no modem hardware.**

Plug an old modem into a VoIP adapter (ATA), or point a SIP trunk at it, and
this server answers like an ISP's modem bank: V.90 and V.92 56k down to
300 bit/s, V.42 error correction with V.42bis/V.44 compression, and a PPP
internet connection for every caller. Fax machines can call the same number,
and their faxes arrive as PDFs at up to 33 600 bit/s (V.34 Super G3).

![Dialled in at 53.2 kbit/s, browsing Google in RetroZilla](docs/images/windows-xp-dialup-53k.jpg)

*A Windows XP laptop dialled in through this server: connected at 53.2
kbit/s.*

## Try it now

Dial the public test number from any modem: **+1-616-988-2103**.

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
then builds and starts Asterisk, the modem answerer and the fax answerer in
Docker. Installers for Linux and Windows are on the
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
| V.92 PCM upstream | up to 56 000 / 48 000 | V.8, caller offers V.92; needs `V92_PCM_UPSTREAM=1` | tested on CX93010 USB |
| V.92 Quick Connect, modem-on-hold | as V.90 | V.8 / V.8bis | Tested on CX93010 USB |
| U.S. Robotics x2 | up to 56 000 / 33 600 | caller's x2 marker in V.34 phase 2; needs `V90_X2=1`, mu-law only | Experimental |
| K56flex | 32 000–56 000 / V.34 upstream | V.8 bis selects it; needs `V90_K56=1` | Simulation-tested |
| V.34 | up to 33 600 | V.8, or fallback from failed V.90 training | Live-tested |
| V.32terbo | up to 19 200 | the caller's V.32bis rate signal, B13/B14 | Simulation-tested |
| V.32bis / V.32 | 14 400 / 9 600 | V.8, or a legacy caller's AA tone | Live-tested |
| V.22bis / V.22 | 2 400 / 1 200 | V.8, or the legacy probe | Live-tested |
| V.23 | 1 200 / 75 (or reversed) | V.8, `--v23`, or last in the legacy probe | Connects; PPP untested |
| Bell 103 | 300 / 300 | legacy probe (2225 Hz mark) | Connects |
| V.21 | 300 / 300 | legacy probe (1650 Hz mark) | Simulation-tested |
| U.S. Robotics HST | 14 400 / 450 (or 300) | caller's back channel heard during the legacy probe | Simulation-tested; see below |

**Error correction and compression:** V.42 LAPM with V.42bis or V.44 on
V.22bis and faster modes (V.42 on Bell 103 with `B103_V42=1`). HST carries
MNP error correction, with 256-octet frames that shrink on a noisy line.

**Legacy probe.** A caller that does not answer V.8 still hears the answer
tone. After it the server tries, in turn: V.32 (if the caller sent AA),
V.22bis (5 s), a Bell 103 mark (3 s), a V.21 mark (3 s), then V.23. A
caller's own tone at any point (Bell 103's 1270 Hz, V.21's 980 Hz, V.22's
1200 Hz or HST's back channel near 375 Hz) selects its mode straight away.

**HST** comes from BinModem, which rebuilt it from a Courier V.Everything's
firmware. Its training and pulse shapes are not the Courier's, so a real
U.S. Robotics Courier may not connect; BinModem dialling with `AT+MS=HST`
does. HST 16 800 and 4 800 are not implemented.

**Not supported:** B212, B202

## Fax on the same number

Modems and fax machines can share one number. Every call is answered as a
modem call. When the call turns out to be a fax, the audio pacer moves it,
mid-call, to the fax answerer (`faxd`). Two things move it:

- **A fax's calling tone (CNG):** 1100 Hz for half a second, heard in the
  call's first 30 seconds. Ordinary (Group 3) fax machines send it.
- **A fax's V.8 call menu:** a Super G3 machine offers V.34 fax in V.8. With
  `V90_FAX_HANDOFF=1`, the modem answerer leaves that menu unanswered and
  hands the call over.

Asterisk takes no part in this: its dialplan stays the plain modem route.
Asterisk's own fax detection (`FAXOPT(faxdetect)`) is not used; it broke
modem calls on the same line. The tone detector was checked against 2 190
recorded modem calls, and it never fired on one.

| Fax mode | Speed (bit/s) | Status |
|---|---|---|
| V.34 half-duplex (Super G3) | up to 33 600 | Live-tested over a SIP provider |
| V.17 | up to 14 400 | Live-tested |
| V.29, V.27 ter | 9 600, 4 800 | Simulation-tested |

It offers error correction (ECM) and JPEG (T.30 Annex E), so greyscale and
colour faxes arrive in greyscale and colour. `FAXD_COLOUR=0` turns that off
(black and white only, no ECM, as before 5.10.0). Colour and greyscale are
simulation-tested at V.34 and V.17.

`faxd` uses the fax engine of [BinModem](https://github.com/CasualArclamp/BinModem)
5.10.0 (T.30 with ECM). Its source is in [faxd/](faxd/). The Docker build
fetches BinModem at its `v5.10.0` tag, checks the commit, and applies
`faxd/binmodem-5.10.0.patch`. That patch adds `faxd` to the workspace, lets
the station name contain letters, and makes the V.34 receiver ride through a
network dropout in the middle of an error-correction block instead of taking
it for the end of the page (results then show `dropouts=`). With
`FAXD_CAPTURE=<dir>`, faxd keeps each call's incoming audio, and
`faxd --replay <file>` runs the call again offline.

Each fax goes in one folder, named by its call id:

| File | Holds |
|---|---|
| `<id>.txt` | `status` (SUCCESS, NOPAGES, FAILED or HUNGUP; RECEIVING while the call lasts), pages, `modulation` and `rate` (V.34 adds symbol rate, SNR and retrains), resolution, `ecm`, `colourpages`/`greypages` when some came in tone, and the sender's `station` |
| `<id>.tif` | The black and white pages, as one multi-page TIFF |
| `<id>.pdf` | Every page as a PDF, greyscale and colour ones as the JPEG they came in, made once the call ends |

The folder is `deploy/fax/` with setup.sh. With setup.sh's **fax only**
choice, Asterisk sends every call straight to the fax answerer, with the
call's id in its AudioSocket UUID.

Run by hand:

```sh
faxd --listen 127.0.0.1:9312 --dir /var/spool/fax --id SoftFax
```

- `--id` is the station name callers see (up to 20 characters).
- `--no-v34` offers only V.17 and slower.
- Point the pacer at it with `PACE_FAX_TARGET=127.0.0.1:9312`.
- The pacer and the answerer must share the handoff folder. That is
  `PACE_FAX_MARKER` (default `/monitor/handoff/fax`) for the pacer, and
  `V90_FAX_HANDOFF_DIR` for the answerer.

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
- **Running it again** shows your saved settings and offers to rebuild and
  start with them as they are, or to go through the questions again with
  your answers as the defaults.

It also asks what answers the calls:

| Choice | Calls are answered by | Containers |
|---|---|---|
| **a) Modem and fax** (default) | The modem; a fax is switched to the fax answerer automatically (see [Fax](#fax-on-the-same-number)) | Asterisk, pacer, modem answerer, fax answerer |
| **b) Fax only** | The fax answerer, straight from Asterisk | Asterisk, fax answerer |
| **c) Modem only** | The modem | Asterisk, pacer, modem answerer |

And what modem callers get:

| Choice | A caller gets |
|---|---|
| **a) PPP only** (default) | The internet |
| **b) BBS + PPP** | Your BBS in a terminal program, and the internet with a dial-up connection |
| **c) BBS only** | Your BBS, and no internet |

> **A BBS is not included.** If you choose one, you have to write it yourself or
> have an AI write it for you. Setup puts in a small example to start from;
> [Make your own BBS](docs/make-a-bbs.md) shows how, with a text to give to an AI.

With a fax, it asks for the station name the fax sends (`SoftFax` by
default). Then it writes the configuration, builds and starts those
containers, checks them, and prints the settings to type into your ATA.

Afterwards:

| Command | Does |
|---|---|
| `./setup.sh` | Change settings (your previous answers are the defaults) |
| `./setup.sh status` | What is running, registrations, recent calls and faxes |
| `./setup.sh status --show-password` | The same, plus the ATA's password |
| `./setup.sh logs` | Follow the logs |
| `./setup.sh update` | Update to the newest version now |
| `./setup.sh autoupdate on` / `off` | Update by itself every night, or not |
| `./setup.sh restart` / `stop` | Restart or stop it |
| `./setup.sh uninstall` | Remove the containers and images (settings stay) |

**Automatic updates** are off unless you say yes when it asks. Each night
between 4 and 6 it then looks for a newer version, builds it while the old one
keeps answering, waits until no call is on, and switches over. If the new
version does not build or start, it goes back to the one before and waits for
a newer one. Your settings and BBS are kept. What it did is in
`deploy/logs/update.log`. On Windows, run the installer again to update.

**Ready-made images.** On an ordinary PC (x86-64), setup downloads the
programs already built from [GitHub Packages](https://github.com/ooper1234?tab=packages&repo_name=V90AnswererSoftModem):
`ghcr.io/ooper1234/v90modem-asterisk`, `-answerer` and `-faxd`, tagged with the
commit they were built from. It builds them itself, which takes several
minutes, on other machines (such as a Raspberry Pi), if you edited the code in
a git checkout, or if there are none for your version yet. To always build:
`V90_BUILD=1 ./setup.sh`.

Settings and passwords are kept in `deploy/generated/`, readable only by
you. See
[Configuration](#configuration) to change things afterwards.

For your own Asterisk instead, or no Docker, install by hand:

## Install

### Native build

Install a current Rust toolchain (edition 2024, via https://rustup.rs),
GCC, CMake, Python 3 and either `slirp` or `ppp`. The BBS loads SQLite at
run time if it is there. On Ubuntu or Debian:

```sh
sudo apt-get update
sudo apt-get install build-essential cmake python3 libsqlite3-0 slirp ppp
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

The easiest way to change anything is to run `./setup.sh` again: every
question starts with your previous answer, so press Enter to keep it and
type only what changes. It rewrites the configuration and restarts the
containers.

It keeps these files in `deploy/generated/`:

| File | Holds |
|---|---|
| `settings.env` | Your answers, including passwords |
| `answerer.env` | The modem's options (the variables below) |
| `pjsip.conf` | Asterisk's SIP accounts: the ATA and the SIP provider |
| `extensions.conf` | Which numbers reach the modem |
| `rtp.conf` | The RTP audio port range |
| `stack.env` | The internal AudioSocket ports, which parts run (`COMPOSE_PROFILES`: `modem,fax`, `fax` or `modem`), and the fax answerer's settings |

To change a modem option that setup.sh does not ask about, edit
`deploy/generated/answerer.env` and run `./setup.sh restart`. Running
`./setup.sh` again rewrites that file, so set those options again after it.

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
| `V90_FAX_HANDOFF` | asked (fax) | Leave a fax's V.8 call menu for the fax answerer (see [Fax](#fax-on-the-same-number)) |
| `V90_FAX_HANDOFF_DIR` | `/handoff` | Where that hand-over is marked for the pacer |
| `PPP_USER`, `PPP_PASSWORD` | asked (login) | With SLiRP: the PAP login PPP callers must give; unset means no login |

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
lines). `PACE_FAX_TARGET` is the fax answerer's address; empty turns fax
off. After editing that file, run `./setup.sh restart`.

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
- Modem or fax mode on if the ATA has one (on a PAP2, dial `*99` before
  the number, for example `*995551000`).

## Dialling in

From Windows, create a **Dial-up** connection on the modem and dial the
modem number (`*995551000` on a PAP2). No username or password is needed
with the default SLiRP backend, unless you chose a dial-up login in
`setup.sh`: then enter that username and password. Set the connection's DNS
to `10.0.2.3`.

To make a modem prefer V.90, add an extra initialisation command such as:

```text
AT+MS=V90,0,300,33600,300,56000
```

A terminal program (`ATDT5551000`) shows CONNECT, but only a PPP dialler
gets a network connection. `CONNECT 115200` is the serial port's speed, not
the line's.

To greet those callers with a BBS of your own, choose it in `setup.sh` and see
[Make your own BBS](docs/make-a-bbs.md).

Several modems can call at once: each call runs in its own process with its
own training, error correction and PPP. Two modems can share one Windows
connection with [Multilink PPP](scripts/multilink/README.md).

## PPP options

- **SLiRP (default):** userspace, no root or kernel PPP needed. Callers get
  `10.0.2.15` and DNS `10.0.2.3`; traffic leaves through the server's own
  internet connection. No login, unless `PPP_USER` and `PPP_PASSWORD` are
  set in the answerer's environment (`setup.sh` asks): then PPP requires
  PAP with that username and password, and refuses any other ("Login
  incorrect").
- **Native pppd:** on a host with `/dev/ppp`, leave out `--pppd` and run as
  root with your own addresses (`--local-ip`, `--peer-ip`, `--dns1`).
  `--auth` requires PAP secrets. Set up IP forwarding and NAT yourself.

## Testing and troubleshooting

Run the tests:

```sh
cargo test --release --manifest-path third_party/BinModem/Cargo.toml -p binmodemffi -p datapump -p ec
cmake --build build --target legacy_detect_test && ./build/legacy_detect_test
python3 -m pytest server-files/tests     # the audio pacer, and handing callers to a BBS or PPP
docker build -f deploy/faxd/Dockerfile .  # builds faxd and runs its V.34 and G3 loopback tests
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
license and notices are in `third_party/BinModem/`. The fax answerer is
built on BinModem 5.10.0, which is also GPL-3.0-or-later. BinModem upstream:
https://github.com/CasualArclamp/BinModem

The optional SLiRP backend has its own license. This product includes
software developed by Danny Gasparovski (https://slirp.sourceforge.net/).
The Asterisk patches in `scripts/asterisk/` keep Asterisk's GPL version 2.
