#!/usr/bin/env bash
# Started with "sh file.sh" (dash on Debian/Ubuntu)? Go round again with bash.
# This line is plain sh so that it works before bash is running.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
# Installer for the V.90 modem server on Linux: gets the code (or updates a
# copy already there) and runs its setup.sh, which asks the questions,
# installs Docker if it has to, builds and starts everything.
#
#   bash update.sh                  updates the server folder this file is in
#   bash update.sh /opt/v90         updates, or installs into, another folder
#   bash update.sh --help           what it does
#   V90_BRANCH=main bash update.sh  a branch or tag other than main
#
# The Releases page has this same file as Linux_Install_V<version>.sh. On its
# own, outside a server folder, it installs into ~/V90AnswererSoftModem.
#
# Run it again later to update: your answers (deploy/generated/) and your BBS
# (deploy/bbs/) are kept. Setup offers to do that by itself every night.

set -euo pipefail

# Everything is inside main, called on the last line, so a half-downloaded
# copy of this file (curl ... | bash) runs nothing at all.

REPO=https://github.com/ooper1234/V90AnswererSoftModem
BRANCH=${V90_BRANCH:-main}
# This file's own name, as the person has it (a Release calls it
# Linux_Install_V<version>.sh); "bash" when it came through a pipe.
ME=${0##*/}
case $ME in bash|sh|-bash) ME=update.sh ;; esac

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
    C_B=$'\033[1m'; C_R=$'\033[31m'; C_G=$'\033[32m'; C_Y=$'\033[33m'; C_D=$'\033[2m'; C_0=$'\033[0m'
else
    C_B=; C_R=; C_G=; C_Y=; C_D=; C_0=
fi
bold() { printf '%s%s%s\n' "$C_B" "$*" "$C_0"; }
info() { printf '  %s\n' "$*"; }
good() { printf '  %s✓ %s%s\n' "$C_G" "$*" "$C_0"; }
hint() { printf '  %s%s%s\n' "$C_D" "$*" "$C_0"; }
warn() { printf '%s! %s%s\n' "$C_Y" "$*" "$C_0"; }
die()  { printf '%sError: %s%s\n' "$C_R" "$*" "$C_0" >&2; exit 1; }

usage() {
    cat <<EOF
V.90 modem server installer (Linux)

  bash $ME                 update the server folder this file is in, or
                           install into ~/V90AnswererSoftModem if it is in none
  bash $ME /opt/v90        install into another folder
  bash $ME --help          this text

It downloads the server's code from
  $REPO
and then runs its setup.sh, which asks a few questions and builds and starts
the server in Docker (it offers to install Docker if it is missing).

It asks what your callers get: the internet (PPP), a BBS and the internet, or
only a BBS. There is no ready-made BBS: you write it yourself or have an AI
write it (docs/make-a-bbs.md). You can change your answer later.

Run it again later to update to the newest version: your saved answers and
your BBS are kept. It can also update itself every night, if you say yes when
it asks (or later: ./setup.sh autoupdate on). Anything after the folder is
passed on to setup.sh.
EOF
}

# Something to fetch with: git if there is one, otherwise a tarball.
fetch_tarball() {
    local url="$REPO/archive/$BRANCH.tar.gz" tmp
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' RETURN
    info "Downloading $url"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$url" -o "$tmp/src.tar.gz" || die "The download failed. Check this machine's internet connection and try again."
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$tmp/src.tar.gz" "$url" || die "The download failed. Check this machine's internet connection and try again."
    else die "Nothing to download with. Install git, then run this again: sudo apt-get install git"; fi
    tar -xzf "$tmp/src.tar.gz" -C "$tmp" || die "The download was damaged. Run this again."
    local src
    for src in "$tmp"/*/; do break; done
    src=${src%/}
    [ -f "$src/setup.sh" ] || die "The download does not look like the modem server."
    mkdir -p "$DIR" || die "Could not create $DIR. Choose a folder you can write to: bash $ME /path/to/folder"
    # Over what is there, keeping its saved answers and anything generated.
    tar -C "$src" -cf - --exclude=./deploy/generated --exclude=./deploy/bbs . | tar -C "$DIR" -xf -
}

# A server set up for faxes only, by a version that still had them: newer ones
# answer modems only, so ask before the code it runs on is replaced.
FAX_URL=https://github.com/ooper1234/FaxSoftModemServer
TO_MODEM=n
ask_fax_only() {
    grep -qx 'LINE_MODE=fax' "$DIR/deploy/generated/settings.env" 2>/dev/null || return 0
    warn "The server in $DIR was set up for faxes only. Newer versions answer"
    warn "modems only; the fax server is now a project of its own:"
    warn "  $FAX_URL"
    local yn=n
    { read -r -p "  Turn this one into a modem server instead? [y/N] " yn </dev/tty; } 2>/dev/null || yn=n
    case $yn in
        [Yy]*) TO_MODEM=y; echo ;;
        *) info "Nothing was changed; it goes on receiving faxes as it is."; exit 0 ;;
    esac
}

# git (or at least curl or wget) to download with; offer to install git.
need_downloader() {
    command -v git >/dev/null 2>&1 || command -v curl >/dev/null 2>&1 \
        || command -v wget >/dev/null 2>&1 && return 0
    warn "This machine has nothing to download with (git, curl or wget)."
    command -v apt-get >/dev/null 2>&1 \
        || die "Install git with your system's package manager, then run this again."
    local yn
    read -r -p "  Install git now with apt (needs sudo)? [Y/n] " yn </dev/tty || yn=n
    case ${yn:-y} in
        [Yy]*) sudo apt-get update && sudo apt-get install -y git \
                   || die "Installing git failed (see above). Install it, then run this again." ;;
        *) die "Install git (sudo apt-get install git), then run this again." ;;
    esac
}

main() {
    case ${1-} in
        -h|--help|help) usage; exit 0 ;;
        -*) die "Unknown option '$1'. Run: bash $ME --help" ;;
    esac
    # In a server's folder, that server; as a file on its own, a new one.
    local here=
    if [ -f "$0" ]; then here=$(cd "$(dirname "$0")" && pwd); fi     # not through a pipe
    [ -n "$here" ] && [ -f "$here/update.sh" ] && [ -f "$here/setup.sh" ] || here=
    DIR=${1:-${here:-$HOME/V90AnswererSoftModem}}
    case $DIR in /*) ;; *) DIR=$PWD/$DIR ;; esac

    [ "$(uname -s)" = Linux ] || die "This installer is for Linux. On Windows, use the Windows_Install .exe
       from $REPO/releases/latest"

    bold "V.90 modem server installer"
    info "This puts a dial-up modem server on this machine, in three parts:"
    info "  1. downloads the server's code into the folder below"
    info "  2. asks a few questions about your setup (a few minutes), such as whether"
    info "     callers get PPP only, BBS + PPP or a BBS only, and automatic updates"
    info "  3. builds and starts it in Docker (offering to install Docker if needed)"
    echo
    warn "A BBS is not included: if you choose one, you have to write it yourself or"
    warn "have an AI write it for you. PPP (the internet) works by itself."
    echo
    info "Code:   $REPO ($BRANCH)"
    info "Folder: $DIR"
    hint "(To use another folder, stop now and run: bash $ME /path/to/folder)"
    echo
    info "You need: an internet connection, several GB of free disk space, and your"
    info "password for sudo if Docker still has to be installed."
    echo

    # Run with sudo, everything lands in root's home and belongs to root.
    if [ "$(id -u)" = 0 ] && [ -n "${SUDO_USER:-}" ] && [ -z "${1-}" ] && [ -z "$here" ]; then
        warn "You started this with sudo, so it would install into root's home ($DIR)."
        warn "Usually you want it in your own: stop now (Ctrl-C) and run it without sudo"
        warn "(it asks for sudo itself when it needs it)."
        echo
    fi

    if [ -t 0 ] || { [ -r /dev/tty ] && : </dev/tty; } 2>/dev/null; then
        local go
        read -r -p "  Press Enter to start, or Ctrl-C to cancel. " go </dev/tty || die "Cancelled."
        echo
    fi

    ask_fax_only
    need_downloader

    if [ -d "$DIR/.git" ]; then
        bold "Updating the copy in $DIR"
        command -v git >/dev/null 2>&1 || die "$DIR was downloaded with git, but git is not installed now.
       Install it (sudo apt-get install git) and run this again."
        git -C "$DIR" fetch --quiet origin "$BRANCH" \
            || die "Could not reach GitHub. Check this machine's internet connection and try again."
        if ! git -C "$DIR" diff --quiet || ! git -C "$DIR" diff --cached --quiet; then
            echo
            info "These files in $DIR have been edited since they were downloaded:"
            git -C "$DIR" status --short --untracked-files=no | sed 's/^/    /'
            echo
            info "Updating would overwrite those edits, so nothing was changed."
            info "First go to the folder:   cd $DIR"
            info "then either"
            info "  keep the edits aside:   git stash          (git stash pop brings them back)"
            info "  or throw them away:     git checkout -- ."
            info "and run this installer again. Your saved setup answers (deploy/generated/)"
            info "are kept either way."
            exit 1
        fi
        git -C "$DIR" checkout --quiet "$BRANCH" 2>/dev/null || git -C "$DIR" checkout --quiet -B "$BRANCH" "origin/$BRANCH"
        git -C "$DIR" merge --ff-only --quiet "origin/$BRANCH" \
            || die "$DIR has its own commits, so it cannot simply be updated to the newest version.
       Update it with git yourself, or install into a new folder: bash $ME /path/to/new/folder"
        good "Up to date."
    elif [ -e "$DIR/setup.sh" ]; then
        bold "Updating the copy in $DIR"
        fetch_tarball
        good "Up to date."
    elif [ -e "$DIR" ] && [ -n "$(ls -A "$DIR" 2>/dev/null)" ]; then
        die "$DIR already exists and has other files in it, so nothing was put there.
       Choose an empty or new folder: bash $ME /path/to/folder"
    else
        bold "Downloading into $DIR (this can take a minute)"
        if command -v git >/dev/null 2>&1; then
            git clone --quiet --branch "$BRANCH" "$REPO.git" "$DIR" \
                || die "The download failed. Check this machine's internet connection and try again."
        else
            fetch_tarball
        fi
        good "Downloaded."
    fi

    if [ "$TO_MODEM" = y ]; then sed -i 's/^LINE_MODE=fax$/LINE_MODE=modem/' "$DIR/deploy/generated/settings.env"; fi
    chmod +x "$DIR/setup.sh"
    cd "$DIR"
    if [ -n "${V90_INSTALL_ONLY:-}" ]; then
        echo
        info "V90_INSTALL_ONLY is set, so setup was not started. To start it:"
        info "  cd $DIR && ./setup.sh"
        exit 0
    fi
    echo
    bold "Starting setup"
    info "(Later, run it yourself to change settings: cd $DIR && ./setup.sh)"
    echo
    # Setup asks questions: read the answers from the keyboard even when this
    # script itself came through a pipe (curl ... | bash).
    if [ ! -t 0 ] && [ -r /dev/tty ] && : </dev/tty 2>/dev/null; then
        exec ./setup.sh "${@:2}" </dev/tty
    fi
    exec ./setup.sh "${@:2}"
}

main "$@"
