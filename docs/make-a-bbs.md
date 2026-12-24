# Make your own BBS

When a modem connects, the answerer starts one program and gives it the call.
Normally that program is `scripts/ppp-slirp.py`, which puts the caller on the
internet. Give it a program of your own and callers with a terminal program get
your BBS instead. It can be in any language; the example here is Python and
needs nothing installed.

## How it works

- `--pppd /path/to/program` names the program. It must be executable, and each
  call gets its own copy, so several callers can be on at once.
- The caller is **file descriptor 45**, a two-way socket. What you write goes to
  their screen; what you read is what they typed. The answerer does the modem
  part: training, error correction and compression.
- The program is started with pppd's arguments. Ignore them.
- Reading nothing (end of file) means the caller hung up.
- When your program ends, the call ends **at once**. Wait a few seconds after the
  last words, or the caller never sees them.
- What it prints to standard output or error goes to
  `pppd-call<number>.log` in the `--log-dir` folder, not to the caller.

Good to know about terminals:

- End lines with `\r\n`. The Enter key arrives as `\r`.
- Nothing shows what callers type unless you send it back.
- Colours are ANSI codes, such as `\x1b[1;33m` for yellow and `\x1b[0m` for
  normal.
- Dial-up networking (Windows, `pppd`) starts talking PPP by itself. The example
  notices, and hands the call to `ppp-slirp.py`, so the same number works for
  both.

## The code

Save this as `my-bbs.py`:

```python
#!/usr/bin/python3
"""A small BBS for V90AnswererSoftModem: a menu, a guestbook and the internet."""
import os
from pathlib import Path
import select
import socket
import sys
import time

NAME = "MY FIRST BBS"
GUESTBOOK = Path(__file__).resolve().with_name("guestbook.txt")
INTERNET = os.environ.get("PPP_PROGRAM", "/opt/v90/ppp-slirp.py")
IDLE = 300                                    # hang up after 5 quiet minutes
YELLOW, CYAN, NORMAL = "\x1b[1;33m", "\x1b[1;36m", "\x1b[0m"

call = socket.socket(fileno=os.dup(45))       # 45 itself stays open for PPP


def say(text=""):
    call.sendall((text + "\r\n").encode("ascii", "replace"))


def key():
    """One key from the caller. Ends the program if they left or fell asleep."""
    ready, _, _ = select.select([call], [], [], IDLE)
    data = call.recv(1) if ready else b""
    if not data:
        raise SystemExit
    return data.decode("latin-1")


def ask(question, longest=60):
    """A line of typing, shown as they type it."""
    call.sendall(question.encode())
    text = ""
    while True:
        k = key()
        if k == "\r":
            say()
            return text.strip()
        if k in "\b\x7f":
            if text:
                text = text[:-1]
                call.sendall(b"\b \b")
        elif " " <= k <= "~" and len(text) < longest:
            text += k
            call.sendall(k.encode())


def dialler():
    """Is this a computer that wants PPP? Looks at what came without taking it."""
    end = time.time() + 3
    while time.time() < end:
        if select.select([call], [], [], 0.2)[0]:
            data = call.recv(64, socket.MSG_PEEK)
            if not data:
                raise SystemExit
            if b"\x7e\xff" in data or b"\xff\x7d\x23" in data:
                return True
            time.sleep(0.1)
    return False


def internet():
    os.execv(INTERNET, [INTERNET, *sys.argv[1:]])      # this program becomes the PPP one


def guestbook(name):
    say()
    lines = GUESTBOOK.read_text().splitlines() if GUESTBOOK.exists() else []
    for line in lines[-15:]:
        say("  " + line)
    text = ask("Write something (Enter for nothing): ")
    if text:
        with GUESTBOOK.open("a") as f:
            f.write(f"{time.strftime('%d %b')} {name}: {text}\n")
        say("Thank you!")


def main():
    if dialler():
        internet()
    say(f"{NORMAL}\x1b[2J\x1b[H{YELLOW}*** {NAME} ***{NORMAL}")
    say()
    name = ask("What is your name? ", 20) or "Guest"
    say(f"Hello {name}!")
    while True:
        say()
        say(f"{CYAN}[G]{NORMAL} Guestbook")
        say(f"{CYAN}[T]{NORMAL} What time is it")
        say(f"{CYAN}[I]{NORMAL} Go on the internet (PPP)")
        say(f"{CYAN}[X]{NORMAL} Log off")
        choice = ask("Your choice: ", 1).upper()
        if choice == "G":
            guestbook(name)
        elif choice == "T":
            say(time.strftime("It is %H:%M on %A."))
        elif choice == "I":
            say("Start your PPP dialler now.")
            internet()
        elif choice == "X":
            say(f"Goodbye {name}, call again!")
            time.sleep(4)                     # let the last words reach them
            return


try:
    main()
except OSError:
    pass                                      # they hung up in the middle
```

To add something, write a function like `guestbook`, a line for it in the menu
and an `elif` for its key.

## Try it without a modem

This makes your own terminal the caller. Save it as `try-bbs.py` beside
`my-bbs.py`:

```python
import os, select, socket, subprocess, termios, tty

caller, bbs = socket.socketpair()
os.dup2(bbs.fileno(), 45)
subprocess.Popen(["./my-bbs.py"], pass_fds=[45])
bbs.close()
os.close(45)
before = termios.tcgetattr(0)
tty.setraw(0)                                 # every key goes straight to the BBS
try:
    while True:
        ready, _, _ = select.select([0, caller], [], [])
        if caller in ready:
            data = caller.recv(1000)
            if not data:
                break
            os.write(1, data)
        if 0 in ready:
            caller.sendall(os.read(0, 100))
except OSError:
    pass
finally:
    termios.tcsetattr(0, termios.TCSADRAIN, before)
```

```sh
chmod +x my-bbs.py
python3 try-bbs.py
```

The menu comes after three seconds, the time it waits for a PPP dialler. Choose
`X` to stop.

## Put it on your answerer

### Installed with setup.sh

1. Put `my-bbs.py` in a new folder, `deploy/my-bbs/`, and run
   `chmod +x deploy/my-bbs/my-bbs.py`. The guestbook is kept there too.
2. In `deploy/compose.yaml`, under `answerer:`, change the `--pppd` program and
   add the folder:

   ```yaml
       command: ["--listen", "127.0.0.1", "--port", "${ANSWERER_PORT}", "--v90", "--v34",
                 "--pppd", "/my-bbs/my-bbs.py",
       # ...the rest of command stays the same...
       volumes:
         - ./my-bbs:/my-bbs
         - ./logs:/var/log/v90
         - ./handoff:/handoff
   ```

3. Run `./setup.sh restart`. This ends any call that is on.

Later changes to `my-bbs.py` need no restart: the next call runs the new one.

`install.sh` will not update over a changed `compose.yaml`. Before an update run
`git stash`, and after it `git stash pop` and `./setup.sh restart`.

### Native build

```sh
PPP_PROGRAM="$PWD/scripts/ppp-slirp.py" ./build/sm_daemon --listen 127.0.0.1 --port 9093 \
    --v90 --v34 --pppd "$PWD/my-bbs.py" --log-dir /tmp/v90
```

Then dial in with a terminal program (HyperTerminal, PuTTY on the modem's serial
port, `minicom`): `ATDT` and your modem number.

## Before you let everybody in

Anyone who can dial your number can use what you write. Never put what a caller
typed into a shell command or a file name, keep a limit on how long texts can be,
and remove control characters from anything other callers will see. The example
does this in `ask`.

If a call connects and hangs up straight away, look at
`pppd-call<number>.log`: a mistake in the program shows up there.
