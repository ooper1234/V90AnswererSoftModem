# Make your own BBS

There is no ready-made BBS in this project. The answerer does the modem part and
hands the caller to a program of yours: **you write it yourself, or have an AI
write it for you**. This page has a small example to start from and a text to
give to an AI.

## Turn it on

Run `./setup.sh` (or the installer from the Releases page, if you have not installed yet) and choose what
modem callers get:

| Choice | A caller gets |
|---|---|
| **a) PPP only** | The internet, as before |
| **b) BBS + PPP** | Your BBS in a terminal program; the internet for a computer that dials in |
| **c) BBS only** | Your BBS, and no internet |

With b or c, setup puts the example below in `deploy/bbs/my-bbs.py`. Write your own
BBS over it. The next caller gets the new one; nothing needs a restart. Updates
never touch that folder.

With b, the server listens for up to five seconds to see whether a computer starts
PPP. A person can press Enter to get the BBS sooner.

## How it works

- Each caller gets their own copy of your program, so several can be on at once.
- The caller is **file descriptor 45**, a two-way socket. What you write goes to
  their screen; what you read is what they typed. Training, error correction and
  compression are done for you.
- Reading nothing (end of file) means the caller hung up.
- When your program ends, the call ends. If it ends with **exit code 10**, the
  caller gets the internet (PPP) instead, if you chose BBS + PPP.
- `V90_SERVICE` in the environment is `both` or `bbs`, your choice in setup.
- What you print goes to `deploy/logs/pppd-call<number>.log`, not to the caller.
  Mistakes in the program show up there too.
- Files you write next to the program are kept. It runs as the owner of that
  folder, in the modem's container, which has Python 3 and nothing else to
  import.
- Another language works too: set `BBS_PROGRAM` in `deploy/generated/answerer.env`
  to a program that can run in the container, such as `/bbs/my-bbs`, and run
  `./setup.sh restart`. (Running `./setup.sh` again takes that line out.)

Good to know about terminals:

- End lines with `\r\n`. The Enter key arrives as `\r`.
- Nothing shows what callers type unless you send it back.
- Colours are ANSI codes, such as `\x1b[1;33m` for yellow and `\x1b[0m` for
  normal.

## Let an AI write it

Give an AI the text below, with your own wishes in the last part, and save its
answer as `deploy/bbs/my-bbs.py`. Read it and try it before you let callers in: you
are the one who puts it on the phone line.

```text
Write a BBS in one Python 3 file, using only the standard library.
- One copy of the program runs for each caller. The caller is file descriptor
  45: use socket.socket(fileno=45). Do not use input(), print() or a listening
  port for the caller.
- The caller has an 80x24 ANSI terminal on a slow modem. End lines with \r\n.
  Enter arrives as \r, Backspace as \x08 or \x7f. Echo what they type yourself.
- Reading b"" means they hung up: end the program. Also end it after 5 minutes
  without a key.
- When the program ends, the call ends. sys.exit(10) gives the caller the
  internet (PPP); offer that only if the environment variable V90_SERVICE is
  "both".
- Keep files next to the program. Several copies run at once, so use sqlite3
  or lock the files.
- Callers are strangers: limit how long texts can be, remove control characters
  from what they type, never put it in a shell command or a file name, and
  store passwords only as salted hashes (hashlib.scrypt).

What I want on my BBS:
(menus, message boards, games, the name, the colours...)
```

## The example

This is `scripts/example-bbs.py`:

```python
#!/usr/bin/env python3
"""A small BBS for V90AnswererSoftModem: a menu, a guestbook and the internet."""
import os
from pathlib import Path
import select
import socket
import sys
import time

NAME = "MY FIRST BBS"
GUESTBOOK = Path(__file__).resolve().with_name("guestbook.txt")
IDLE = 300                                    # hang up after 5 quiet minutes
YELLOW, CYAN, NORMAL = "\x1b[1;33m", "\x1b[1;36m", "\x1b[0m"

call = socket.socket(fileno=45)               # the caller


def say(text=""):
    call.sendall((text + "\r\n").encode("ascii", "replace"))


def key():
    """One key from the caller. Ends the program if they left or fell asleep."""
    ready, _, _ = select.select([call], [], [], IDLE)
    data = call.recv(1) if ready else b""
    if not data:
        sys.exit()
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
    internet = os.environ.get("V90_SERVICE") == "both"
    say(f"{NORMAL}\x1b[2J\x1b[H{YELLOW}*** {NAME} ***{NORMAL}")
    say()
    name = ask("What is your name? ", 20) or "Guest"
    say(f"Hello {name}!")
    while True:
        say()
        say(f"{CYAN}[G]{NORMAL} Guestbook")
        say(f"{CYAN}[T]{NORMAL} What time is it")
        if internet:
            say(f"{CYAN}[I]{NORMAL} Go on the internet (PPP)")
        say(f"{CYAN}[X]{NORMAL} Log off")
        choice = ask("Your choice: ", 1).upper()
        if choice == "G":
            guestbook(name)
        elif choice == "T":
            say(time.strftime("It is %H:%M on %A."))
        elif choice == "I" and internet:
            say("Start your PPP dialler now.")
            sys.exit(10)                      # 10 means: give this caller PPP
        elif choice == "X":
            say(f"Goodbye {name}, call again!")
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
`my-bbs.py`, and run `python3 try-bbs.py` in that folder. Choose `X` to stop.

```python
import os, select, socket, subprocess, termios, tty

caller, bbs = socket.socketpair()
os.dup2(bbs.fileno(), 45)
subprocess.Popen(["python3", "my-bbs.py"], pass_fds=[45],
                 env={**os.environ, "V90_SERVICE": "both"})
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

## Without setup.sh

Give `sm_daemon` the program that chooses between your BBS and PPP:

```sh
V90_SERVICE=both BBS_PROGRAM="$PWD/my-bbs.py" ./build/sm_daemon --listen 127.0.0.1 --port 9093 \
    --v90 --v34 --pppd "$PWD/scripts/answer-call.py" --log-dir /tmp/v90
```

## Before you let everybody in

Anyone who can dial your number can use what you write. Never put what a caller
typed into a shell command or a file name, keep a limit on how long texts can be,
and remove control characters from anything other callers will see. The example
does this in `ask`.
