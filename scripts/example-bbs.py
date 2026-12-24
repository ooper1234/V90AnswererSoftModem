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
