#!/usr/bin/env bash
# Installer for the V.90 modem server on Linux: gets the code (or updates a
# copy already there) and runs its setup.sh, which asks the questions,
# installs Docker if it has to, builds and starts everything.
#
#   bash install.sh                 into ~/V90AnswererSoftModem
#   bash install.sh /opt/v90        somewhere else
#   V90_BRANCH=main bash install.sh a branch or tag other than main
#
# Run it again later to update: your answers (deploy/generated/) are kept.

set -euo pipefail

REPO=https://github.com/ooper1234/V90AnswererSoftModem
BRANCH=${V90_BRANCH:-main}
DIR=${1:-$HOME/V90AnswererSoftModem}

bold() { printf '\033[1m%s\033[0m\n' "$*"; }
info() { printf '  %s\n' "$*"; }
die()  { printf '\033[31mError: %s\033[0m\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = Linux ] || die "This installer is for Linux. On Windows, use Windows_Install.exe."

# Something to fetch with: git if there is one, otherwise a tarball.
fetch_tarball() {
    local url="$REPO/archive/$BRANCH.tar.gz" tmp
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' RETURN
    info "Downloading $url"
    if command -v curl >/dev/null 2>&1; then curl -fsSL "$url" -o "$tmp/src.tar.gz"
    elif command -v wget >/dev/null 2>&1; then wget -qO "$tmp/src.tar.gz" "$url"
    else die "Need git, curl or wget to download the code (for example: sudo apt-get install git)."; fi
    tar -xzf "$tmp/src.tar.gz" -C "$tmp"
    local src
    for src in "$tmp"/*/; do break; done
    src=${src%/}
    [ -f "$src/setup.sh" ] || die "The download does not look like the modem server."
    mkdir -p "$DIR"
    # Over what is there, keeping its saved answers and anything generated.
    tar -C "$src" -cf - --exclude=./deploy/generated . | tar -C "$DIR" -xf -
}

bold "V.90 modem server installer"
info "Code:   $REPO ($BRANCH)"
info "Folder: $DIR"
echo

if [ -d "$DIR/.git" ]; then
    bold "Updating the copy in $DIR"
    command -v git >/dev/null 2>&1 || die "$DIR is a git checkout but git is not installed."
    git -C "$DIR" fetch --quiet origin "$BRANCH"
    if ! git -C "$DIR" diff --quiet || ! git -C "$DIR" diff --cached --quiet; then
        die "$DIR has local changes. Commit or stash them, then run this again."
    fi
    git -C "$DIR" checkout --quiet "$BRANCH" 2>/dev/null || git -C "$DIR" checkout --quiet -B "$BRANCH" "origin/$BRANCH"
    git -C "$DIR" merge --ff-only --quiet "origin/$BRANCH" || die "Could not fast-forward $DIR to origin/$BRANCH."
elif [ -e "$DIR/setup.sh" ]; then
    bold "Updating the copy in $DIR"
    fetch_tarball
elif [ -e "$DIR" ] && [ -n "$(ls -A "$DIR" 2>/dev/null)" ]; then
    die "$DIR exists and is not empty. Give another folder: bash install.sh /path/to/folder"
else
    bold "Downloading into $DIR"
    if command -v git >/dev/null 2>&1; then
        git clone --quiet --branch "$BRANCH" "$REPO.git" "$DIR"
    else
        fetch_tarball
    fi
fi

chmod +x "$DIR/setup.sh"
echo
bold "Starting setup"
cd "$DIR"
if [ -n "${V90_INSTALL_ONLY:-}" ]; then
    info "V90_INSTALL_ONLY is set: not running setup.sh. Run it yourself: cd $DIR && ./setup.sh"
    exit 0
fi
exec ./setup.sh "${@:2}"
