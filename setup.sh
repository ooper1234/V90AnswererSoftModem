#!/usr/bin/env bash
# All-in-one setup for the V.90 modem server: Asterisk (with the patched
# AudioSocket), the audio pacer and the modem answerer, in Docker. Run "./setup.sh help" for the
# commands. Answers are saved in deploy/generated/settings.env (readable only
# by you), so running it again offers them as defaults.

set -Eeuo pipefail
cd "$(dirname "$0")"
ROOT=$PWD
DEPLOY=$ROOT/deploy
GEN=$DEPLOY/generated
SETTINGS=$GEN/settings.env
# How the person runs this: the Windows installer runs it for them and says
# what to type instead.
CMD=${V90_SETUP_CMD:-./setup.sh}

# Colours only on a terminal, and never with NO_COLOR set.
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
    C_B=$'\033[1m'; C_Y=$'\033[33m'; C_R=$'\033[31m'; C_G=$'\033[32m'; C_D=$'\033[2m'; C_C=$'\033[36m'; C_0=$'\033[0m'
else
    C_B=; C_Y=; C_R=; C_G=; C_D=; C_C=; C_0=
fi
bold() { printf '%s%s%s\n' "$C_B" "$*" "$C_0"; }
info() { printf '  %s\n' "$*"; }
hint() { printf '  %s%s%s\n' "$C_D" "$*" "$C_0"; }
good() { printf '  %s✓ %s%s\n' "$C_G" "$*" "$C_0"; }
warn() { printf '%s! %s%s\n' "$C_Y" "$*" "$C_0"; }
die()  { printf '%sError: %s%s\n' "$C_R" "$*" "$C_0" >&2; exit 1; }

# What has happened so far, for the messages when something stops it.
STAGE=asking
COMMAND=${1:-setup}
IN_MENU=n   # y: the menu is on (further down)
IN_PART=n   # y: doing one thing chosen there, and then back to it
# Ctrl-C at a password leaves what is typed next hidden, too.
show_typing() { if [ -t 0 ]; then stty echo 2>/dev/null || true; fi; }
on_interrupt() {
    show_typing
    echo
    if [ "$IN_PART" = y ]; then
        case $STAGE in asking|done) warn "Stopped." ;; *) warn "Stopped while $STAGE." ;; esac
        exit 130
    fi
    if [ "$IN_MENU" = y ]; then
        ! changed || warn "The changes you had not applied are dropped."
        exit 130
    fi
    [ "$COMMAND" = setup ] || exit 130
    case $STAGE in
        asking) warn "Stopped. Nothing was changed." ;;
        *) warn "Stopped while $STAGE. Run $CMD again to finish: your answers are saved." ;;
    esac
    exit 130
}
on_error() {
    local code=$? line=$1
    echo
    if [ "$IN_PART" = y ]; then
        warn "That stopped unexpectedly (line $line of setup.sh, exit code $code)."
        exit "$code"
    fi
    if [ "$COMMAND" != setup ]; then
        warn "'$CMD $COMMAND' stopped unexpectedly (line $line of setup.sh, exit code $code)."
        warn "$CMD logs may show why."
        exit "$code"
    fi
    warn "Setup stopped unexpectedly (line $line of setup.sh, exit code $code)."
    [ "$STAGE" = asking ] && warn "Nothing was changed." \
        || warn "It stopped while $STAGE. Your answers are saved: run $CMD again to finish."
    warn "If it happens again, $CMD logs may show why."
    exit "$code"
}
trap on_interrupt INT
trap 'on_error $LINENO' ERR

# The answers ran out (Ctrl-D, or no keyboard attached): stop instead of
# asking the same question for ever.
no_input() {
    echo
    [ "$IN_MENU" = n ] || die "No answer could be read (input ended)."
    if [ "$STAGE" = asking ]; then die "No answer could be read (input ended). Nothing was changed.
       Run $CMD in a terminal so it can ask its questions."; fi
    die "No answer could be read (input ended)."
}

# ask VAR "Question" default
ask() {
    local var=$1 q=$2 def=${3-} ans
    if [ -n "$def" ]; then read -r -p "  $q [$def]: " ans || no_input; else read -r -p "  $q: " ans || no_input; fi
    printf -v "$var" '%s' "${ans:-$def}"
}

# ask_check VAR "Question" default regex "what is allowed": asks again until
# the answer fits, instead of stopping the whole setup over a typo.
ask_check() {
    local var=$1 q=$2 def=$3 re=$4 msg=$5
    while true; do
        ask "$var" "$q" "$def"
        [[ ${!var} =~ $re ]] && return
        warn "$msg"
    done
}

# ask_yes VAR "Question" y|n
ask_yes() {
    local var=$1 q=$2 def=$3 ans
    while true; do
        read -r -p "  $q [$( [ "$def" = y ] && echo Y/n || echo y/N )]: " ans || no_input
        ans=${ans:-$def}
        case $ans in
            [Yy]*) printf -v "$var" y; return ;;
            [Nn]*) printf -v "$var" n; return ;;
        esac
        warn "Please answer y (yes) or n (no), or press Enter for the one in capitals."
    done
}

# The two 56k protocols are alternatives: both are offered to the same
# callers, and the answerer answers K56flex before x2, so with both on an x2
# caller is answered as V.34 instead of x2. Ask which one to answer when the
# two are both asked for.
pick_one_56k() {
    [ "$X2" = y ] && [ "$K56" = y ] || return 0
    warn "x2 and K56flex are both on, and both answer 56k callers."
    warn "The answerer takes K56flex first, so x2 callers would get V.34."
    while true; do
        ask PICK "Which one should this server answer -- x2 or K56flex?" ""
        case ${PICK:-} in
            [Xx]2) X2=y; K56=n; return 0 ;;
            [Kk]56[Ff]lex|[Kk]56) X2=n; K56=y; return 0 ;;
            *) warn "Type x2 or K56flex." ;;
        esac
    done
}

# ask_choice VAR "Question" default letters...: one of the letters shown
ask_choice() {
    local var=$1 q=$2 def=$3 _choice l; shift 3
    while true; do
        ask _choice "$q" "$def"
        for l in "$@"; do
            if [ "${_choice,,}" = "$l" ]; then printf -v "$var" '%s' "$l"; return; fi
        done
        warn "Please type one of: $*"
    done
}

IPV4='^((25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])$'
CIDR='^((25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])/([0-9]|[12][0-9]|3[0-2])$'
HOST='^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?(:[0-9]{1,5})?$'

private_ip() { [[ $1 =~ ^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.) ]]; }

# This network's public address, asked of a public "what is my IP" service.
# Only a suggestion: the person setting up can type another.
detect_public_ip() {
    local ip=""
    if command -v curl >/dev/null 2>&1; then ip=$(curl -fsS -m 5 https://api.ipify.org 2>/dev/null || true)
    elif command -v wget >/dev/null 2>&1; then ip=$(wget -qO- -T 5 https://api.ipify.org 2>/dev/null || true); fi
    [[ $ip =~ $IPV4 ]] && echo "$ip"
}

# section "Title": a heading numbered in the order the sections are shown
SECTION=0
section() {
    SECTION=$((SECTION + 1))
    printf '%s\n' "${C_D}────────────────────────────────────────────────────────────────────${C_0}"
    bold "Step $SECTION: $1"
}

# The network an address is on, from "192.168.1.50/24": 192.168.1.0/24.
network_of() {
    local ip=${1%/*} bits=${1#*/} a b c d n mask
    [[ $1 == */* ]] && [[ $bits =~ ^[0-9]+$ ]] && [ "$bits" -le 32 ] || return 1
    IFS=. read -r a b c d <<< "$ip"
    n=$(( (a << 24) | (b << 16) | (c << 8) | d ))
    mask=$(( bits == 0 ? 0 : (0xFFFFFFFF << (32 - bits)) & 0xFFFFFFFF ))
    n=$(( n & mask ))
    echo "$(( n >> 24 & 255 )).$(( n >> 16 & 255 )).$(( n >> 8 & 255 )).$(( n & 255 ))/$bits"
}

# ask_password VAR "Question": one that must be given (blank keeps the saved one)
ask_password() {
    local var=$1 q=$2 cur=${!1-} ans
    while true; do
        if [ -n "$cur" ]; then read -r -s -p "  $q (typing is hidden) [Enter keeps the saved one]: " ans || no_input
        else read -r -s -p "  $q (typing is hidden): " ans || no_input; fi
        echo
        if [ -n "$ans" ]; then printf -v "$var" '%s' "$ans"; return; fi
        [ -n "$cur" ] && return
        warn "The password is needed."
    done
}

# ask_secret VAR "Question" (blank keeps the saved one, or makes one up)
ask_secret() {
    local var=$1 q=$2 cur=${!1-} ans
    if [ -n "$cur" ]; then read -r -s -p "  $q (typing is hidden) [Enter keeps the saved one]: " ans || no_input
    else read -r -s -p "  $q (typing is hidden) [Enter makes one up]: " ans || no_input; fi
    echo
    if [ -n "$ans" ]; then printf -v "$var" '%s' "$ans"
    elif [ -z "$cur" ]; then printf -v "$var" '%s' "$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | cut -c1-16)"
    fi
}

valid_port() { [[ $1 =~ ^[0-9]+$ ]] && [ "$1" -ge 1024 ] && [ "$1" -le 65535 ]; }

OUR_PORTS=
our_ports() {
    OURS=$("${DOCKER[@]}" ps -q --filter name=^v90modem-asterisk$ 2>/dev/null || true)
    [ -z "${PACER_PORT:-}" ] || OUR_PORTS="${SIP_PORT:-} $PACER_PORT $((PACER_PORT + 1))"
}
port_busy() { # proto port
    # Ports our own running stack holds are not in anyone's way.
    [ -n "${OURS:-}" ] && [[ " $OUR_PORTS " == *" $2 "* ]] && return 1
    local flag; [ "$1" = udp ] && flag=-lun || flag=-ltn
    ss $flag 2>/dev/null | awk '{print $4}' | grep -qE "[:.]$2\$"
}

# The ports that follow from the three that are asked.
derive_ports() {
    RTP_END=$((RTP_START + 99)); ANSWERER_PORT=$((PACER_PORT + 1))
}

# Why the chosen ports cannot be used, or nothing if they can.
ports_problem() {
    local p
    for p in "$SIP_PORT" "$RTP_START" "$PACER_PORT"; do
        valid_port "$p" || { echo "$p is not a usable port (use 1024-65535)."; return; }
    done
    [ "$RTP_START" -le 65436 ] || { echo "The RTP ports must start at 65436 or lower (100 are used)."; return; }
    derive_ports
    port_busy udp "$SIP_PORT" && { echo "UDP port $SIP_PORT is already in use (another SIP server or phone app?)."; return; }
    port_busy tcp "$PACER_PORT" && { echo "TCP port $PACER_PORT is already in use."; return; }
    port_busy tcp "$ANSWERER_PORT" && { echo "TCP port $ANSWERER_PORT is already in use."; return; }
    return 0
}

find_docker() {
    if ! command -v docker >/dev/null 2>&1; then
        warn "Docker is not installed."
        if command -v apt-get >/dev/null 2>&1; then
            local yn; ask_yes yn "Install Docker now with apt (needs sudo)?" y
            [ "$yn" = y ] || die "Docker is needed. Install it and run ./setup.sh again."
            sudo apt-get update
            sudo apt-get install -y docker.io docker-compose-v2 2>/dev/null \
                || sudo apt-get install -y docker.io docker-compose
            sudo systemctl enable --now docker 2>/dev/null || true
        else
            die "Install Docker and the compose plugin (https://docs.docker.com/engine/install/), then run ./setup.sh again."
        fi
    fi
    if docker info >/dev/null 2>&1; then DOCKER=(docker)
    elif command -v sudo >/dev/null 2>&1 && sudo -n docker info >/dev/null 2>&1; then DOCKER=(sudo docker)
    elif command -v sudo >/dev/null 2>&1 && {
            info "Your user cannot use Docker by itself, so it is used through sudo."
            info "If sudo asks, type your login password (the typing stays hidden)."
            hint "(To skip this next time: sudo usermod -aG docker \$USER, then log out and in.)"
            sudo docker info >/dev/null 2>&1; }; then DOCKER=(sudo docker)
    elif command -v systemctl >/dev/null 2>&1; then
        warn "Docker is installed but not running."
        local yn; ask_yes yn "Start Docker now (needs sudo)?" y
        [ "$yn" = y ] || die "Docker must be running. Start it and run ./setup.sh again."
        sudo systemctl enable --now docker || die "Docker would not start (see: sudo systemctl status docker)."
        sleep 2
        if docker info >/dev/null 2>&1; then DOCKER=(docker); else DOCKER=(sudo docker); fi
    else die "Docker is installed but not running. Start it and run ./setup.sh again."; fi
    if "${DOCKER[@]}" compose version >/dev/null 2>&1; then COMPOSE=("${DOCKER[@]}" compose)
    elif command -v docker-compose >/dev/null 2>&1; then
        if [ "${DOCKER[0]}" = sudo ]; then COMPOSE=(sudo docker-compose); else COMPOSE=(docker-compose); fi
    else die "Docker Compose is missing. On Debian or Ubuntu: sudo apt-get install docker-compose-v2
       (elsewhere, install Docker's compose plugin), then run $CMD again."; fi
}

# Callers on the local network (scripts/ppp-lan.py) need the kernel's PPP, which
# Docker Desktop's machine is no place for: that is not on the local network.
can_lan() { [ -z "${V90_SETUP_CMD:-}" ] && [ "$(uname -s)" = Linux ]; }
on_lan() { [ "${PPP_LAN:-n}" = y ]; }
kernel_ppp() {
    on_lan && [ ! -c /dev/ppp ] || return 0
    info "Turning on PPP in the kernel (needs sudo)."
    sudo modprobe ppp_generic 2>/dev/null && [ -c /dev/ppp ] \
        || die "This kernel has no PPP, so callers cannot be on your local network. (On Ubuntu:
       sudo apt-get install linux-modules-extra-\$(uname -r).) Or run $CMD and choose n there."
    echo ppp_generic | sudo tee /etc/modules-load.d/v90modem.conf >/dev/null || true
}

# Building needs room: warn (but go on) when the disk Docker uses is nearly full.
check_disk() {
    local root free_kb
    root=$("${DOCKER[@]}" info -f '{{.DockerRootDir}}' 2>/dev/null) || return 0
    free_kb=$(df -Pk "$root" 2>/dev/null | awk 'NR == 2 {print $4}') || return 0
    [[ $free_kb =~ ^[0-9]+$ ]] || return 0
    if [ "$free_kb" -lt $((5 * 1024 * 1024)) ]; then
        warn "Only $((free_kb / 1024 / 1024)) GB is free where Docker keeps its files ($root)."
        warn "The build needs several GB and may fail if the disk fills up."
    fi
}

compose() {
    local files=(-f "$DEPLOY/compose.yaml")
    if on_lan && [ -f "$DEPLOY/compose.lan.yaml" ]; then files+=(-f "$DEPLOY/compose.lan.yaml"); fi
    if [ "${RECORD:-n}" = y ] && [ -f "$DEPLOY/compose.record.yaml" ]; then files+=(-f "$DEPLOY/compose.record.yaml"); fi
    "${COMPOSE[@]}" "${files[@]}" --env-file "$GEN/stack.env" "$@"
}

# Faxes were part of this server once (on the modem's number, or alone).
# They have a project of their own now, as a modem's tones and a fax's are too
# alike to share a number.
FAX_URL=https://github.com/ooper1234/FaxSoftModemServer
was_fax_only() { [ "${LINE_MODE:-}" = fax ]; }
# The last version that answered faxes: an older installer may have put this
# one over it. Goes back to it where git can do that without losing anything.
LAST_FAX=d2fb2c087
keep_fax_only() {
    if git -C "$ROOT" merge-base --is-ancestor HEAD "origin/$BRANCH" 2>/dev/null \
        && git -C "$ROOT" merge-base --is-ancestor "$LAST_FAX" HEAD 2>/dev/null \
        && git -C "$ROOT" diff --quiet HEAD && git -C "$ROOT" reset --quiet --keep "$LAST_FAX"; then
        info "It goes on receiving faxes, on the last version that could (${LAST_FAX:0:7})."
    else
        info "The fax server goes on running, but this version cannot control it. The last"
        info "one that could: https://github.com/ooper1234/V90AnswererSoftModem/archive/$LAST_FAX.zip"
        info "(unpack it over $ROOT; your settings and faxes stay)."
    fi
}
drop_faxd() {
    if "${DOCKER[@]}" container inspect v90modem-faxd >/dev/null 2>&1; then
        "${DOCKER[@]}" rm -f v90modem-faxd >/dev/null 2>&1 || true
        warn "Faxes are no longer answered here: that is now $FAX_URL"
        info "(it needs a phone number of its own). The faxes you have stay in $DEPLOY/fax/."
    fi
}

# Callers could get a BBS once. A server set up for one is not turned into
# something else by itself: without the BBS, callers get the internet.
was_bbs() { [ "${SERVICE:-ppp}" != ppp ]; }
BBS_GONE="This server was set up with a BBS for callers, and there is no BBS in this version."

need_setup() { [ -f "$GEN/stack.env" ] || die "Not set up yet. Run ./setup.sh first."; }

# --- the questions ----------------------------------------------------------

# Each subject has a function of its own: the first setup asks them all, one
# after the other, and the menu asks the one that is chosen there.

# This machine's address and network, as far as they can be found out.
find_network() {
    [ -z "${FOUND_IP+x}" ] || return 0
    # setup.exe on Windows runs this in a container inside Docker Desktop's
    # VM, where the routes are the VM's: it passes the PC's own LAN address
    # and network in V90_LAN_IP and V90_LAN_NET instead.
    if [ -n "${V90_LAN_IP:-}" ]; then
        FOUND_IP=$V90_LAN_IP
        FOUND_NET=${V90_LAN_NET:-}
    else
        FOUND_IP=$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<NF;i++) if($i=="src") print $(i+1)}' | head -1)
        FOUND_NET=$(ip -4 -o addr show 2>/dev/null | awk -v ip="${FOUND_IP:-x}" '$4 ~ "^"ip"/" {print $4}' | head -1)
    fi
    if [ -n "$FOUND_NET" ]; then FOUND_NET=$(network_of "$FOUND_NET" || echo "$FOUND_NET"); fi
}

ask_ata() {
    info "An ATA (\"analog telephone adapter\", such as a Linksys PAP2) is a small box"
    info "with a phone socket. Plug a real modem into it, and it can dial this"
    info "server over your home network, with no phone company involved."
    hint "No ATA? Answer n. Callers can still reach you through a SIP provider."
    ask_yes USE_ATA "Do you want a local ATA line?" "${USE_ATA:-y}"
    if [ "$USE_ATA" = y ]; then
        echo
        info "The ATA logs in to this server with a username and password. Choose them"
        info "here; at the end you will be shown exactly what to type into the ATA."
        ask_check ATA_USER "SIP username for the ATA" "${ATA_USER:-modem1}" '^[A-Za-z0-9_.-]{1,32}$' \
            "Use letters, digits, '.', '_' or '-' in the username."
        ATA_PASS_MADE=n
        [ -z "${ATA_PASS:-}" ] && ATA_PASS_MADE=y
        ask_secret ATA_PASS "SIP password for the ATA"
        ask_check MODEM_NUMBER "Number the modem dials" "${MODEM_NUMBER:-5551000}" '^[0-9]{1,20}$' \
            "The number must be digits only."
    fi
}

ask_ata2() {
    info "A second line lets two modems call at the same time. One computer can join"
    info "both calls into one faster connection (multilink); for that, callers must"
    info "also be on your local network (see how callers get online). A PAP2 has two"
    info "phone sockets."
    ask_yes USE_ATA2 "Add a second local line?" "${USE_ATA2:-n}"
    ATA2_PASS_MADE=n
    if [ "$USE_ATA2" = y ]; then
        while true; do
            ask_check ATA2_USER "SIP username for the second line" "${ATA2_USER:-modem2}" '^[A-Za-z0-9_.-]{1,32}$' \
                "Use letters, digits, '.', '_' or '-' in the username."
            [ "$ATA2_USER" = "$ATA_USER" ] || break
            warn "Each line needs a username of its own."; ATA2_USER=
        done
        [ -z "${ATA2_PASS:-}" ] && ATA2_PASS_MADE=y
        ask_secret ATA2_PASS "SIP password for the second line"
    fi
}

ask_network() {
    find_network
    if [ -n "$FOUND_IP" ]; then
        info "This machine looks like it is ${FOUND_IP} on the network ${FOUND_NET:-(unknown)}."
        info "That is almost always right: just press Enter twice."
    else
        info "This machine's network address could not be found. Your router's list of"
        info "connected devices shows it, as does: ip -4 addr"
    fi
    ask_check LAN_IP "This server's address on your network" "${LAN_IP:-$FOUND_IP}" "$IPV4" \
        "Type an IPv4 address, such as 192.168.1.50."
    hint "The network is written as its first address and its size: 192.168.1.0/24"
    hint "covers every address from 192.168.1.0 to 192.168.1.255."
    local net_q="Your local network"
    [ "$USE_ATA" = y ] && net_q="Your local network (only devices on it may log in as the ATA)"
    ask_check LAN_NET "$net_q" "${LAN_NET:-${FOUND_NET:-192.168.1.0/24}}" "$CIDR" \
        "Type a network with its size, such as 192.168.1.0/24."
}

ask_trunk() {
    info "A SIP provider is a company that sells phone numbers that ring over the"
    info "internet (SignalWire, Callcentric and many others). With one, anyone can dial"
    info "this server from an ordinary phone line, anywhere."
    hint "Only using your own ATA at home? Answer n."
    local trunk_def=${USE_TRUNK:-n}
    [ "$USE_ATA" = n ] && [ -z "${USE_TRUNK:-}" ] && trunk_def=y
    while true; do
        ask_yes USE_TRUNK "Use a SIP provider?" "$trunk_def"
        [ "$USE_ATA" = y ] || [ "$USE_TRUNK" = y ] && break
        warn "Calls need a way in: with no local ATA line, a SIP provider is needed."
        trunk_def=y
    done
    if [ "$USE_TRUNK" = y ]; then
        echo
        info "a) SignalWire   b) Callcentric   c) another provider"
        hint "Have your account's SIP details ready: they are on the provider's website."
        local prov_def=c p
        case ${TRUNK_PROVIDER:-${TRUNK_HOST:-}} in
            signalwire|*signalwire*) prov_def=a ;;
            callcentric|*callcentric*) prov_def=b ;;
        esac
        ask_choice p "Which provider?" "$prov_def" a b c
        case $p in
            a)
                TRUNK_PROVIDER=signalwire
                info "From your SignalWire space: the SIP domain, and a SIP endpoint's"
                info "username and password."
                local sw_def=${TRUNK_HOST-}
                [[ $sw_def == *signalwire* ]] || sw_def=""
                ask_check TRUNK_HOST "SIP domain (such as yourspace.sip.signalwire.com)" "$sw_def" '^[A-Za-z0-9-]+\.sip\.signalwire\.com(:[0-9]{1,5})?$' \
                    "That is the part ending in .sip.signalwire.com."
                ask_check TRUNK_USER "SIP endpoint username" "${TRUNK_USER-}" '^[^[:space:]@:]+$' \
                    "The username is needed (no spaces, @ or :)."
                TRUNK_AUTH_USER=$TRUNK_USER
                ask_password TRUNK_PASS "SIP endpoint password"
                TRUNK_REGISTER=y; TRUNK_SRTP=y
                ;;
            b)
                TRUNK_PROVIDER=callcentric
                info "From your Callcentric account: your 1777 number and its SIP password"
                info "(the SIP password, not the website one)."
                TRUNK_HOST=sip.callcentric.net
                ask_check TRUNK_USER "Callcentric number (1777...)" "${TRUNK_USER-}" '^1777[0-9]{7}(1[0-9]{2})?$' \
                    "That is 1777 and 7 digits (and an extension's 3 digits after, if you use one)."
                TRUNK_AUTH_USER=$TRUNK_USER
                ask_password TRUNK_PASS "SIP password"
                TRUNK_REGISTER=y; TRUNK_SRTP=n
                ;;
            c)
                TRUNK_PROVIDER=other
                info "From your provider's account page:"
                ask_check TRUNK_HOST "Provider's SIP server (host or host:port)" "${TRUNK_HOST-}" "$HOST" \
                    "Type a server name such as sip.example.com, or sip.example.com:5060."
                ask_check TRUNK_USER "Account username / number" "${TRUNK_USER-}" '^[^[:space:]@:]+$' \
                    "The username is needed (no spaces, @ or :)."
                ask_check TRUNK_AUTH_USER "Authentication username (often the same)" "${TRUNK_AUTH_USER:-$TRUNK_USER}" '^[^[:space:]]+$' \
                    "The authentication username is needed (no spaces)."
                ask_password TRUNK_PASS "Account password"
                ask_yes TRUNK_REGISTER "Register with the provider (needed for most accounts)?" "${TRUNK_REGISTER:-y}"
                info "Some providers encrypt the call's sound (called SRTP). Their setup page"
                info "says so if they do. Not sure? Answer n; if calls then ring but never"
                info "connect, run $CMD again and change this to y."
                ask_yes TRUNK_SRTP "Does the provider encrypt the sound (SRTP)?" "${TRUNK_SRTP:-n}"
                ;;
        esac
    fi
}

ask_public() {
    if private_ip "$LAN_IP"; then
        local pub_def=${PUBLIC_IP-}
        if [ -z "$pub_def" ]; then
            info "Looking up this network's public address..."
            pub_def=$(detect_public_ip || true)
        fi
        info "This server is behind a router, so the provider has to be told your"
        info "internet (public) address. The one found is suggested: press Enter to use it."
        hint "If your internet address changes now and then, a dynamic-DNS name such as"
        hint "myhome.duckdns.org can be typed instead."
        ask_check PUBLIC_IP "Public internet address" "$pub_def" "$IPV4|$HOST|^none$" \
            "Type an IPv4 address such as 203.0.113.7, a host name, or none."
    else
        ask_check PUBLIC_IP "Public internet address (none if this server has its own)" "${PUBLIC_IP:-none}" "$IPV4|$HOST|^none$" \
            "Type an IPv4 address, a host name, or none."
    fi
    if [ "$PUBLIC_IP" = none ]; then PUBLIC_IP=""; fi
}

ask_ports() {
    SIP_PORT=${SIP_PORT:-5060}; RTP_START=${RTP_START:-10000}; PACER_PORT=${PACER_PORT:-9310}
    derive_ports
    info "The server uses these network ports (numbered doors on this machine):"
    printf '    %-18s %s\n' "$SIP_PORT (UDP)" "where calls arrive (SIP)" \
        "$RTP_START-$RTP_END (UDP)" "the calls' sound" \
        "$PACER_PORT-$ANSWERER_PORT (TCP)" "inside this machine only, between its parts"
    hint "Change them only if another program already uses one; you will be told if so."
    local problem keep
    problem=$(ports_problem || true)
    if [ -z "$problem" ]; then
        ask_yes keep "Use these ports?" y
    else
        warn "$problem"
        keep=n
    fi
    [ "$keep" = y ] || change_ports
}

change_ports() {
    local problem=x
    while [ -n "$problem" ]; do
        ask_check SIP_PORT "SIP port (UDP)" "$SIP_PORT" '^[0-9]+$' "Type a port number."
        ask_check RTP_START "First call audio port (UDP; 100 are used)" "$RTP_START" '^[0-9]+$' "Type a port number."
        ask_check PACER_PORT "First internal port (TCP; 2 are used)" "$PACER_PORT" '^[0-9]+$' "Type a port number."
        problem=$(ports_problem || true)
        [ -z "$problem" ] || warn "$problem"
    done
    derive_ports
}

ask_modes() {
    local keep
    info "The everyday modes (V.90 56k, V.34 33.6k, V.32bis, V.22bis, V.23, V.21, HST"
    info "and Bell 103, 212A and 202) are always on. These extras can be switched on or off:"
    X2=${X2:-y}; K56=${K56:-n}; PCM_UP=${PCM_UP:-y}; QC=${QC:-y}; V8BIS=${V8BIS:-n}
    modes_list
    if [ "$X2$K56$PCM_UP$QC$V8BIS" = ynyyn ]; then hint "These are the recommended settings."; fi
    ask_yes keep "Keep these?" y
    if [ "$keep" = n ]; then
        echo
        info "x2 is U.S. Robotics' own 56k, from before V.90 (it needs the call to stay"
        info "u-law all the way, as an ATA at home does)."
        ask_yes X2 "Answer x2 callers?" "$X2"
        info "K56flex is the other early 56k, used by Rockwell and Lucent modems."
        info "Only one of x2 and K56flex can be on."
        ask_yes K56 "Answer K56flex callers? (experimental)" "$K56"
        pick_one_56k
        info "V.92 PCM upstream lets V.92 modems upload faster than 33.6k."
        ask_yes PCM_UP "Turn on V.92 PCM upstream? (experimental)" "$PCM_UP"
        info "V.92 Quick Connect makes a modem's second and later calls connect faster."
        ask_yes QC "Turn on V.92 Quick Connect?" "$QC"
        info "V.8bis is another way for modems to start a call. Callers connect without it;"
        info "turning it on is experimental and has not been tested on live calls."
        ask_yes V8BIS "Turn on V.8bis answering? (experimental)" "$V8BIS"
    else
        pick_one_56k
    fi
}

ask_login() {
    info "Once a modem connects, the caller's computer starts its internet connection"
    info "(PPP), which can ask for a username and password."
    if [ "$PPP_LAN" = y ]; then
        info "Callers on your local network must always log in."
        info "  y: choose a username and password here. You can add more users later."
        info "  n: only the users you have added get in ($CMD user add NAME)."
    else
        info "  n: anyone who calls gets online; the dialer's username and password are"
        info "     left blank (simplest). If you have added users ($CMD user add"
        info "     NAME), everyone must log in all the same."
        info "  y: callers must type the username and password you choose here."
    fi
    while true; do
        ask_yes PPP_LOGIN "Require a username and password?" "$([ "$PPP_LAN" = y ] && echo y || echo "${PPP_LOGIN:-n}")"
        [ "$PPP_LOGIN" = n ] && [ "$PPP_LAN" = y ] && [ "$(user_count)" = 0 ] || break
        warn "There are no other users yet ($CMD user add NAME), so this one is needed."
    done
    if [ "$PPP_LOGIN" = y ]; then
        ask_check PPP_USER "Dial-up username" "${PPP_USER:-dialup}" '^[A-Za-z0-9_.@-]{1,64}$' \
            "Use letters, digits, '.', '_', '@' or '-' in the username."
        while true; do
            ask_password PPP_PASSWORD "Dial-up password"
            [[ $PPP_PASSWORD =~ ^[^\'[:cntrl:]]{1,64}$ ]] && break
            warn "Use up to 64 characters, without ' or control characters."
            PPP_PASSWORD=
        done
    else
        PPP_USER=; PPP_PASSWORD=
    fi
}

ask_recording() {
    info "The server can keep the sound of every call, in deploy/recordings: useful to"
    info "find out why a call went wrong. It takes about 3 MB for each minute, nothing"
    info "is deleted by itself, and it stops recording when the disk is nearly full."
    info "Many places require you to tell callers that they are recorded, and what a"
    info "caller sends (passwords too) can be worked out from a recording."
    ask_yes RECORD "Record calls?" "${RECORD:-n}"
}

questions() {
    SECTION=0
    section "A local ATA line"
    ask_ata
    if [ "$USE_ATA" = y ]; then echo; ask_ata2; fi

    echo; section "This server's place on your network"
    ask_network

    echo; section "A phone number from a SIP provider"
    ask_trunk
    if [ "$USE_TRUNK" = y ]; then
        ask_public
        info "Every call to your provider number will be answered by this server."
    else
        PUBLIC_IP=""
    fi

    echo; section "Ports"
    ask_ports

    echo; section "Modem modes"
    ask_modes

    echo; section "How callers get online"
    ask_lan
    ask_login

    echo; section "Call recording"
    ask_recording

    if can_autoupdate; then
        echo; section "Automatic updates"
        info "Once a night this machine can look for a newer version of the server and"
        info "install it. It waits while a call is on, keeps your settings,"
        info "and goes back to the version before if the new one does not start."
        info "The code comes from $(update_source)."
        ask_yes AUTO_UPDATE "Update automatically?" "${AUTO_UPDATE:-n}"
    fi
}

# An IPv4 address as a number, and whether one is in a network (A.B.C.D/N).
ip_number() { local a b c d; IFS=. read -r a b c d <<< "$1"; echo $(( (10#$a << 24) + (10#$b << 16) + (10#$c << 8) + 10#$d )); }
in_net() {
    local bits=${2#*/} mask
    mask=$(( bits == 0 ? 0 : (0xffffffff << (32 - bits)) & 0xffffffff ))
    [ $(( $(ip_number "$1") & mask )) = $(( $(ip_number "${2%/*}") & mask )) ]
}

# What is wrong with a range of addresses for callers, if anything.
pool_problem() {
    local first=${1%-*} last=${1#*-} here
    [[ $first =~ $IPV4 && $last =~ $IPV4 ]] || { echo "Type two addresses with a - between them."; return; }
    in_net "$first" "$LAN_NET" && in_net "$last" "$LAN_NET" || { echo "Both must be in your local network, $LAN_NET."; return; }
    first=$(ip_number "$first"); last=$(ip_number "$last"); here=$(ip_number "$LAN_IP")
    [ "$first" -le "$last" ] && [ $((last - first)) -lt 256 ] || { echo "The first must be the lower one, with 256 addresses at most."; return; }
    if [ "$here" -ge "$first" ] && [ "$here" -le "$last" ]; then echo "$LAN_IP is this server's own address."; fi
}

# What keeps callers off the local network with the settings as they are, if
# anything. Typed by hand they have not been checked yet.
lan_problem() {
    local problem
    on_lan || return 0
    can_lan || { echo "Callers can be on your local network only with a server on Linux."; return; }
    [ -n "$PPP_LAN_POOL" ] || { echo "PPP_LAN_POOL is empty: it says which free addresses callers get."; return; }
    problem=$(pool_problem "$PPP_LAN_POOL")
    if [ -n "$problem" ]; then echo "PPP_LAN_POOL=$PPP_LAN_POOL: $problem"; return; fi
    if [ "$PPP_LOGIN" != y ] && [ "$(user_count)" = 0 ]; then echo "Callers on your local network must log in, and there is no user yet."; fi
}
check_lan() {
    local problem; problem=$(lan_problem)
    [ -z "$problem" ] || die "$problem
       This asks for what is missing: $CMD ppp lan"
}

ask_lan() {
    if ! can_lan; then PPP_LAN=n; return 0; fi
    info "Callers can get online in one of two ways:"
    info "  n: through this server, which hides them: they reach the internet and your"
    info "     network, but nothing can connect to them (simplest)."
    info "  y: as a computer on your local network, with an address of their own there."
    info "     For LAN games, for instance. Only for callers you trust, and only if"
    info "     this server is on your own network (not a rented one)."
    ask_yes PPP_LAN "Put callers on your local network?" "${PPP_LAN:-n}"
    [ "$PPP_LAN" = y ] || return 0
    ask_pool
    echo
}

ask_pool() {
    local problem
    info "Each caller gets one of a few addresses. Choose free ones, outside those your"
    info "router gives out by itself (its DHCP range)."
    while true; do
        ask_check PPP_LAN_POOL "Addresses for callers (first-last)" "${PPP_LAN_POOL:-${LAN_IP%.*}.240-${LAN_IP%.*}.249}" '^[0-9.]+-[0-9.]+$' \
            "Type two addresses, like 192.168.1.240-192.168.1.249."
        problem=$(pool_problem "$PPP_LAN_POOL")
        [ -n "$problem" ] || break
        warn "$problem"; PPP_LAN_POOL=
    done
}

onoff() { [ "$1" = y ] && echo on || echo off; }
yesno() { [ "$1" = y ] && echo yes || echo no; }

# The optional modem modes, one per line, as they are now.
modes_list() {
    printf '    %-20s %-4s %s\n' \
        "x2" "$(onoff "$X2")" "U.S. Robotics 56k" \
        "K56flex" "$(onoff "$K56")" "Rockwell/Lucent 56k (experimental)" \
        "V.92 PCM upstream" "$(onoff "$PCM_UP")" "faster uploads (experimental)" \
        "V.92 Quick Connect" "$(onoff "$QC")" "faster repeat calls" \
        "V.8bis answering" "$(onoff "$V8BIS")" "(experimental)"
}

# row "Label" "value"
row() { printf '  %-20s %s\n' "$1" "$2"; }

summary() {
    echo; bold "Your settings"
    row "This server" "$LAN_IP (local network $LAN_NET)"
    if [ "$USE_ATA" = y ]; then row "Local ATA" "logs in as $ATA_USER$([ "$USE_ATA2" != y ] || echo " and $ATA2_USER"); the modem dials $MODEM_NUMBER"
    else row "Local ATA" "none"; fi
    if [ "$USE_TRUNK" = y ]; then
        row "SIP provider" "$TRUNK_USER at $TRUNK_HOST"
        row "" "logs in: $(yesno "$TRUNK_REGISTER"), encrypted sound: $(yesno "$TRUNK_SRTP")"
        if [ -n "$PUBLIC_IP" ]; then row "Public address" "$PUBLIC_IP"; fi
    else row "SIP provider" "none"; fi
    row "Ports" "SIP $SIP_PORT/udp, sound $RTP_START-$RTP_END/udp"
    row "Extra modem modes" "x2 $(onoff "$X2"), K56flex $(onoff "$K56"), PCM upstream $(onoff "$PCM_UP"),"
    row "" "Quick Connect $(onoff "$QC"), V.8bis $(onoff "$V8BIS")"
    if on_lan; then row "Callers' addresses" "$PPP_LAN_POOL, on your local network"; fi
    if [ "$PPP_LOGIN" = y ]; then row "Dial-up login" "username $PPP_USER (password set)$(more_users)"
    elif [ "$(user_count)" != 0 ]; then row "Dial-up login" "$(user_count) user(s) ($CMD user list)"
    else row "Dial-up login" "none (anyone who calls gets online)"; fi
    row "Call recording" "$([ "$RECORD" = y ] && echo "on, in deploy/recordings" || echo off)"
    if can_autoupdate; then row "Automatic updates" "$(onoff "${AUTO_UPDATE:-n}")"; fi
    return 0
}

# --- PPP users ---------------------------------------------------------------

# Besides the one login setup asks for: a line each, name=password, perhaps with
# an address after it. The answerer reads the file for every call
# (scripts/ppp_users.py).
USERS=$GEN/ppp/users.env

user_names() { if [ -f "$USERS" ]; then awk -F= '!/^[ \t]*(#|\r?$)/ { gsub(/[ \t]/, "", $1); print $1 }' "$USERS"; fi; }
user_count() { user_names | awk 'END { print NR }'; }
more_users() { local n; n=$(user_count); [ "$n" = 0 ] || printf ', and %s more user(s)' "$n"; }
has_user() { user_names | awk -v n="$1" '$0 == n { f = 1 } END { exit !f }'; }
# The secret of a user, as it stands in the file, and the address after it.
user_rest() { awk -v n="$1" '{ i = index($0, "="); k = substr($0, 1, i - 1); gsub(/[ \t]/, "", k)
    if (i && k == n) { r = substr($0, i + 1); gsub(/^[ \t]+|[ \t\r]+$/, "", r); print r; exit } }' "$USERS"; }
user_address() { user_rest "$1" | awk 'NF > 1 && $NF ~ /^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$/ { print $NF }'; }

# The file, with how to write it; and the users of the first version that had
# any, which kept them as name:hash in another file. That one stays until the
# new version runs: without it the old one would let anyone in.
start_users() {
    mkdir -p "$GEN/ppp"
    [ ! -f "$USERS" ] || return 0
    { cat <<'EOF'
# PPP users, one on each line. A change counts from the next call.
#   mike=password
#   anna="a password with spaces"
#   joe=password 192.168.1.245
# The address is for callers on your local network only: always that one.
# "setup.sh user add NAME" adds a user too, and stores the password hashed.
EOF
      if [ -f "$GEN/ppp/users" ]; then sed 's/:/=/' "$GEN/ppp/users"; fi; } > "$USERS.new.$$"
    chmod 600 "$USERS.new.$$"
    mv -f "$USERS.new.$$" "$USERS"
}

# The crypt(3) hash of a password, which goes in through a pipe so that no
# list of running programs shows it.
hash_password() {
    if command -v openssl >/dev/null 2>&1; then printf '%s\n' "$1" | openssl passwd -6 -stdin
    else printf '%s' "$1" | python3 -W ignore -c 'import crypt, sys; print(crypt.crypt(sys.stdin.read(), crypt.METHOD_SHA512))' 2>/dev/null
    fi
}

# save_user NAME [SECRET [ADDRESS]]: replaces or adds the user, or without SECRET removes it.
# All at once, so that a call never finds half a file.
save_user() {
    local new=$USERS.new.$$
    umask 077
    { awk -F= -v n="$1" '{ k = $1; gsub(/[ \t]/, "", k) } k != n || !/=/' "$USERS"
      if [ -n "${2-}" ]; then printf '%s=%s\n' "$1" "$2${3:+ $3}"; fi; } > "$new"
    mv -f "$new" "$USERS"
}

new_password() { # VAR
    local _p _again
    while true; do
        read -r -s -p "  Password for this user (typing is hidden): " _p || no_input; echo
        if ! [[ $_p =~ ^[^[:cntrl:]]{1,64}$ ]]; then warn "Use 1 to 64 characters."; continue; fi
        read -r -s -p "  The same again: " _again || no_input; echo
        [ "$_p" = "$_again" ] && break
        warn "Those were not the same."
    done
    printf -v "$1" '%s' "$_p"
}

cmd_user() {
    local what=${1-} name=${2-} address=${3-} pass hash yn
    need_setup; load_settings
    if [ -w "$GEN" ]; then (umask 077; start_users); fi
    case $what in
        list)
            [ $# = 1 ] || die "Type: $CMD user list" ;;
        add|password|remove|address)
            case $what in
                add) [ $# = 2 ] || [ $# = 3 ] || die "Type: $CMD user add NAME, or $CMD user add NAME ADDRESS" ;;
                address) [ $# = 3 ] || die "Type: $CMD user address NAME ADDRESS, or $CMD user address NAME any" ;;
                *) [ $# = 2 ] || die "Type: $CMD user $what NAME" ;;
            esac
            [[ $name =~ ^[A-Za-z0-9_.@-]{1,64}$ ]] \
                || die "Use letters, digits, '.', '_', '@' or '-' in the username."
            if [ "$PPP_LOGIN" = y ] && [ "$name" = "$PPP_USER" ]; then
                die "$name is the login chosen in setup. To change it: $CMD, then User Config."
            fi
            if [ -n "$address" ] && [ "$address" != any ]; then
                on_lan || die "Callers have addresses of their own only on your local network. To put
       them there: $CMD ppp lan"
                [[ $address =~ $IPV4 ]] && in_net "$address" "$LAN_NET" && [ "$address" != "$LAN_IP" ] \
                    || die "$address is not a free address in your local network, $LAN_NET."
                for yn in $(user_names); do
                    [ "$yn" = "$name" ] || [ "$(user_address "$yn")" != "$address" ] || die "$yn has $address already."
                done
            fi
            [ "$address" != any ] || address=
            [ -w "$GEN/ppp" ] && [ -f "$USERS" ] \
                || die "Cannot write in $GEN/ppp. If it belongs to root: sudo chown -R $(id -un) $GEN/ppp" ;;
        *) die "Type one of:
  $CMD user add NAME        a new PPP user (asks for a password)
  $CMD user password NAME   change a user's password
  $CMD user remove NAME     remove a user
  $CMD user list            who can log in
Only with callers on your local network:
  $CMD user add NAME ADDRESS       a new user who always gets that address
  $CMD user address NAME ADDRESS   the same for a user there is (any: a free one)" ;;
    esac
    case $what in
        list)
            if [ "$PPP_LOGIN" = y ]; then row "$PPP_USER" "chosen in setup"; fi
            for yn in $(user_names); do row "$yn" "$(user_address "$yn")"; done
            if [ "$PPP_LOGIN" != y ] && [ "$(user_count)" = 0 ]; then
                info "No users: anyone who calls gets online without a login."
            fi
            return 0 ;;
        add)
            ! has_user "$name" || die "There is a user $name already. New password: $CMD user password $name"
            if [ "$PPP_LOGIN" != y ] && [ "$(user_count)" = 0 ]; then
                info "Now anyone who calls gets online without a login. With a first user,"
                info "every caller needs a username and password."
                ask_yes yn "Go on?" y
                [ "$yn" = y ] || { info "Nothing changed."; return 0; }
            fi ;;
        *) has_user "$name" || die "There is no user $name. $CMD user list shows them." ;;
    esac
    if [ "$what" = remove ]; then
        if [ "$PPP_LOGIN" != y ] && [ "$(user_count)" = 1 ]; then
            warn "$name is the last user. Without any, anyone who calls gets online without a login."
            if on_lan; then warn "(On your local network nobody gets in, then.)"; fi
            ask_yes yn "Remove it all the same?" n
            [ "$yn" = y ] || { info "Nothing changed."; return 0; }
        fi
        save_user "$name"
        good "Removed $name. A call that is on now goes on until it ends."
    elif [ "$what" = address ]; then
        hash=$(user_rest "$name")
        if [ -n "$(user_address "$name")" ]; then hash=$(sed -E 's/[ \t]+[0-9.]+$//' <<< "$hash"); fi
        save_user "$name" "$hash" "$address"
        good "$name gets ${address:-a free address} from now on."
    else
        [ "$what" = add ] || address=$(user_address "$name")
        new_password pass
        hash=$(hash_password "$pass") || hash=
        [[ $hash == '$6$'* ]] || die "The password could not be stored: install openssl and try again. Nothing was changed."
        save_user "$name" "$hash" "$address"
        if [ "$what" = add ]; then good "Added $name."; else good "New password for $name."; fi
    fi
    find_docker
    # A server started by an older version does not have the folder with the users.
    if [ "$("${DOCKER[@]}" inspect -f '{{.State.Running}}' v90modem-answerer 2>/dev/null)" != true ]; then
        info "The server is not running; it counts from the next start."
    elif "${DOCKER[@]}" exec v90modem-answerer sh -c 'grep -q v90-ppp /proc/mounts && test -f ppp_users.py' 2>/dev/null; then
        info "It counts from the next call on."
    else
        warn "The running server is from before there were several users. To rebuild it:"
        warn "$CMD rebuild. Until then this has no effect."
    fi
}

# --- plugins ------------------------------------------------------------------

# Zip files in plugins/, read by scripts/v90_plugins.py for every call, so that
# nothing here needs a restart. The settings of each, and which are off, are in
# deploy/generated/plugins.
PLUGINS=$ROOT/plugins
PLUGIN_STATE=$GEN/plugins

start_plugins() {
    mkdir -p "$PLUGINS" "$PLUGIN_STATE" "$DEPLOY/plugin-data"
    [ -f "$PLUGIN_STATE/off" ] || : > "$PLUGIN_STATE/off"
}

# The program that reads them, in the server's own image: this machine needs no
# Python. plugin_tool TTY|- COMMAND...
plugin_tool() {
    local tty=(); if [ "$1" = TTY ] && [ -t 0 ] && [ -t 1 ]; then tty=(-it); fi; shift
    "${DOCKER[@]}" run --rm "${tty[@]}" --network host -v "$PLUGINS:/opt/v90/plugins:ro" -v "$PLUGIN_STATE:/etc/v90-plugins:ro" \
        -v "$DEPLOY/plugin-data:/var/lib/v90-plugins" --entrypoint python3 v90modem-answerer /opt/v90/v90_plugins.py "$@"
}

# What there is, into PLUGIN_LIST: records of fields with \037 between them
#   plugin NAME on|off TITLE VERSION DOES DESCRIPTION FILE
#   setting NAME KEY TYPE LABEL VALUE CHOICES    page NAME ID TITLE    bad FILE PROBLEM
PLUGIN_LIST=
read_plugins() {
    "${DOCKER[@]}" run --rm --network none --entrypoint test v90modem-answerer -f /opt/v90/v90_plugins.py 2>/dev/null \
        || die "The server has to be built first, with the version that has plugins: $CMD rebuild"
    PLUGIN_LIST=$(plugin_tool - describe) || die "The plugins could not be read (see above)."
}
# plugin_records KIND [NAME]
plugin_records() { awk -F $'\037' -v k="$1" -v n="${2-}" '$1 == k && (n == "" || $2 == n)' <<< "$PLUGIN_LIST"; }
has_plugin() { [ -n "$(plugin_records plugin "$1")" ]; }
plugins_now() {
    local zips=("$PLUGINS"/*.[zZ][iI][pP] "$PLUGINS"/*/) n=0 z off
    for z in "${zips[@]}"; do if [ -e "$z" ] && [ "$z" != "$PLUGINS/examples/" ]; then n=$((n + 1)); fi; done
    off=$(grep -c . "$PLUGIN_STATE/off" 2>/dev/null || true)
    case $n in 0) echo "none" ;; *) echo "$n${off:+$([ "$off" = 0 ] || echo ", $off off")}" ;; esac
}

show_plugins() {
    local name on title version does text file problem any=n
    while IFS=$'\037' read -r _ name on title version does text file; do
        [ -n "$name" ] || continue
        any=y; row "$name" "$on  $title${version:+ $version} ($does)"
    done <<< "$(plugin_records plugin)"
    while IFS=$'\037' read -r _ file problem; do
        [ -n "$file" ] || continue
        any=y; warn "$file is not used: $problem"
    done <<< "$(plugin_records bad)"
    [ "$any" = y ] || info "No plugins yet. Put a plugin's zip file in $PLUGINS"
}

# A whole new file at once, as a call may be reading the old one.
plugin_switch() { # NAME on|off
    local new=$PLUGIN_STATE/off.new.$$
    { grep -vxF -- "$1" "$PLUGIN_STATE/off" || true; if [ "$2" = off ]; then echo "$1"; fi; } > "$new"
    mv -f "$new" "$PLUGIN_STATE/off"
}
plugin_setting() { # NAME KEY VALUE
    local file=$PLUGIN_STATE/$1.conf new=$PLUGIN_STATE/$1.conf.new.$$
    (umask 077; { if [ -f "$file" ]; then grep -v "^$2=" "$file" || true; fi; printf '%s=%s\n' "$2" "$3"; } > "$new")
    mv -f "$new" "$file"
}

# set_plugin NAME KEY [VALUE]: asks for it when it is not given.
set_plugin() {
    local name=$1 key=$2 kind label value choices new
    IFS=$'\037' read -r _ _ _ kind label value choices <<< "$(awk -F $'\037' -v n="$name" -v k="$key" '$1 == "setting" && $2 == n && $3 == k' <<< "$PLUGIN_LIST")"
    [ -n "$kind" ] || die "$name has no setting $key."
    if [ $# -gt 2 ]; then new=$3
    elif [ "$kind" = secret ]; then
        read -r -s -p "  $label (typing is hidden; Enter keeps it, - empties it): " new || no_input; echo
        [ -n "$new" ] || { info "Nothing changed."; return 0; }
        [ "$new" != - ] || new=
    elif [ "$kind" = yesno ]; then ask_yes new "$label?" "$value"
    else
        [ "$kind" != choice ] || info "One of: $choices"
        ask new "$label" "$value"
    fi
    case $kind in
        number) [[ $new =~ ^-?[0-9]+(\.[0-9]+)?$ ]] || die "$key is a number." ;;
        yesno) case ${new,,} in y|yes|on|1) new=y ;; n|no|off|0) new=n ;; *) die "$key is y or n." ;; esac ;;
        choice) [[ " $choices " = *" $new "* && -n $new && $new != *" "* ]] || die "$key is one of: $choices" ;;
    esac
    [[ $new != *[[:cntrl:]]* ]] || die "That has characters in it that cannot be kept."
    plugin_setting "$name" "$key" "$new"
    good "Saved. It counts from the next call."
}

add_plugin() { # FILE|FOLDER
    local from=${1%/} new name title version found old yn
    from=${from/#\~/$HOME}
    [ -e "$from" ] || die "There is no $from."
    if [ -d "$from" ]; then new=$PLUGINS/.new.$$
    else [[ ${from,,} = *.zip ]] || die "A plugin is a .zip file, or a folder with plugin.json in it."; new=$PLUGINS/.new.$$.zip; fi
    cp -r -- "$from" "$new" || die "It could not be copied to $PLUGINS."
    chmod -R u+rwX,go+rX "$new"
    if [ -d "$new" ]; then rm -rf -- "$new/__pycache__"; fi
    if ! found=$(plugin_tool - check "/opt/v90/plugins/${new##*/}" 2>&1); then
        rm -rf -- "$new"
        die "That is not a plugin that works here: $(tail -1 <<< "$found")"
    fi
    IFS=$'\037' read -r name title version <<< "$found"
    old=$(plugin_records plugin "$name" | awk -F $'\037' '{ print $8 }')
    echo
    info "$title${version:+ $version}"
    warn "A plugin can do whatever this server can: read its settings, hear the calls,"
    warn "use your network. Add only what you trust."
    ask_yes yn "$(if [ -n "$old" ]; then echo "Put it in the place of the $name there is?"; else echo "Add it?"; fi)" y
    if [ "$yn" != y ]; then rm -rf -- "$new"; info "Nothing changed."; return 0; fi
    if [ -n "$old" ]; then rm -rf -- "${PLUGINS:?}/$old"; fi
    if [ -d "$new" ]; then rm -rf -- "${PLUGINS:?}/$name"; mv -- "$new" "$PLUGINS/$name"; else mv -f -- "$new" "$PLUGINS/$name.zip"; fi
    good "Added $name. It counts from the next call."
}

remove_plugin() { # NAME
    local file yn; file=$(plugin_records plugin "$1" | awk -F $'\037' '{ print $8 }')
    [ -n "$file" ] && [ -e "$PLUGINS/$file" ] || die "There is no plugin $1."
    ask_yes yn "Remove $1 ($PLUGINS/$file)?" n
    [ "$yn" = y ] || { info "Nothing changed."; return 0; }
    rm -rf -- "${PLUGINS:?}/$file"
    plugin_switch "$1" on
    rm -f -- "$PLUGIN_STATE/$1.conf"
    good "Removed $1."
    if [ -d "$DEPLOY/plugin-data/$1" ]; then info "The files it has written stay in $DEPLOY/plugin-data/$1"; fi
}

cmd_plugin() {
    local what=${1-list} name=${2-}
    find_docker; need_setup; (umask 077; start_plugins)
    case $what in
        list) [ $# -le 1 ] || die "Type: $CMD plugin" ;;
        add|remove|on|off) [ $# = 2 ] || die "Type: $CMD plugin $what $([ "$what" = add ] && echo FILE || echo NAME)" ;;
        set) [ $# = 1 ] || [ $# = 2 ] || [ $# = 3 ] || [ $# = 4 ] || die "Type: $CMD plugin set NAME KEY VALUE" ;;
        *) die "Type one of:
  $CMD plugin                      the plugins there are
  $CMD plugin add FILE             add a plugin: a .zip file, or a folder
  $CMD plugin on NAME, off NAME    use it, or not
  $CMD plugin set NAME             its settings; set NAME KEY VALUE changes one
  $CMD plugin remove NAME          remove it" ;;
    esac
    read_plugins
    case $what in
        list) show_plugins ;;
        add) add_plugin "$name" ;;
        *)  [ -n "$name" ] || die "Type: $CMD plugin $what NAME"
            has_plugin "$name" || die "There is no plugin $name. $CMD plugin shows them."
            case $what in
                on|off) plugin_switch "$name" "$what"; good "$name is $what from the next call." ;;
                remove) remove_plugin "$name" ;;
                set)
                    if [ $# = 2 ]; then
                        local key kind value
                        while IFS=$'\037' read -r _ _ key kind _ value _; do
                            [ -z "$key" ] || row "$key" "$(if [ "$kind" = secret ] && [ -n "$value" ]; then echo "(hidden)"; else echo "$value"; fi)"
                        done <<< "$(plugin_records setting "$name")"
                    else set_plugin "$name" "${@:3}"; fi ;;
            esac ;;
    esac
}

# --- writing the configs ----------------------------------------------------

# A SIP login for pjsip.conf: ata_login USER PASSWORD
ata_login() {
    cat <<EOF

; An ATA line: u-law only, from your local network only.
[$1-auth]
type=auth
auth_type=userpass
username=$1
password=$2

[$1]
type=aor
max_contacts=1
remove_existing=yes
qualify_frequency=30

[$1]
type=endpoint
transport=transport-udp
context=from-ata
disallow=all
allow=ulaw
auth=$1-auth
aors=$1
direct_media=no
rtp_symmetric=yes
force_rport=yes
rewrite_contact=yes
ice_support=no
timers=no
deny=0.0.0.0/0.0.0.0
permit=$LAN_NET
EOF
}

# What is saved in settings.env (and AUTO_UPDATE, which works by itself).
SETTING_NAMES=(LAN_IP LAN_NET PUBLIC_IP USE_ATA ATA_USER ATA_PASS USE_ATA2 ATA2_USER ATA2_PASS MODEM_NUMBER USE_TRUNK TRUNK_HOST
    TRUNK_USER TRUNK_AUTH_USER TRUNK_PASS TRUNK_REGISTER TRUNK_SRTP TRUNK_PROVIDER SIP_PORT RTP_START PACER_PORT X2 K56 PCM_UP QC V8BIS
    PPP_LOGIN PPP_USER PPP_PASSWORD PPP_LAN PPP_LAN_POOL PPP_LAN_DNS RECORD)

write_configs() {
    umask 077
    mkdir -p "$GEN" "$DEPLOY/logs"
    if [ "$RECORD" = y ]; then mkdir -p "$DEPLOY/recordings"; fi
    start_users
    start_plugins
    chmod 700 "$GEN"

    # Saved answers, for the next run.
    {
        for v in "${SETTING_NAMES[@]}" AUTO_UPDATE; do
            printf '%s=%q\n' "$v" "${!v-}"
        done
    } > "$SETTINGS"

    {
        printf 'PACER_PORT=%s\nANSWERER_PORT=%s\n' "$PACER_PORT" "$ANSWERER_PORT"
        if [ "$RECORD" = y ]; then echo "RECORD_GID=$(stat -c %g "$DEPLOY")"; fi
    } > "$GEN/stack.env"

    yes1() { [ "$1" = y ] && echo 1 || echo 0; }
    cat > "$GEN/answerer.env" <<EOF
# The live server's settings for the V.92 build.
ECHO_TAPS=256
V90_ECHO_TRACKING=0
V8BIS_ENABLE=$(yes1 "$V8BIS")
V90_PRIME_HANDOVER=1
V90_TRN1D=2.0
BM_EC_HEALTH=1
V92_RENEG_TRN2D=0
V92_QUICK_CONNECT=$(yes1 "$QC")
V92_QC_ANSWER=$(yes1 "$QC")
# With V.8bis off, Quick Connect is answered only after the answer tone.
V92_QC_V8BIS=$(yes1 "$V8BIS")
V92_QC_DELAY_COMPENSATION=1
V90_X2=$(yes1 "$X2")
# K56flex: the other 56k, chosen by V.8bis. The answerer answers it before
# x2, so the two are alternatives rather than settings to combine.
V90_K56=$(yes1 "$K56")
V92_PCM_UPSTREAM=$(yes1 "$PCM_UP")
V92_PCM_ECHO=$(yes1 "$PCM_UP")
EOF
    # The dial-up login, single-quoted so Compose takes it as it is.
    if [ "$PPP_LOGIN" = y ]; then
        printf "# PPP asks callers for this login (PAP).\nPPP_USER='%s'\nPPP_PASSWORD='%s'\n" "$PPP_USER" "$PPP_PASSWORD" >> "$GEN/answerer.env"
    fi
    if on_lan; then
        printf '# Callers go on the local network, through pppd.\nPPP_LAN_POOL=%s\nPPP_LAN_IP=%s\nPPP_LAN_DNS=%s\n' \
            "$PPP_LAN_POOL" "$LAN_IP" "$PPP_LAN_DNS" >> "$GEN/answerer.env"
    fi

    cat > "$GEN/rtp.conf" <<EOF
[general]
rtpstart=$RTP_START
rtpend=$RTP_END
strictrtp=yes
EOF

    {
        cat <<EOF
; Written by setup.sh. Run ./setup.sh again to change it.
[global]
type=global
user_agent=V90 modem server

[transport-udp]
type=transport
protocol=udp
bind=0.0.0.0:$SIP_PORT
local_net=$LAN_NET
local_net=127.0.0.0/8
EOF
        if [ -n "$PUBLIC_IP" ]; then
            printf 'external_media_address=%s\nexternal_signaling_address=%s\nexternal_signaling_port=%s\n' "$PUBLIC_IP" "$PUBLIC_IP" "$SIP_PORT"
        fi
        if [ "$USE_ATA" = y ]; then
            ata_login "$ATA_USER" "$ATA_PASS"
            if [ "$USE_ATA2" = y ]; then ata_login "$ATA2_USER" "$ATA2_PASS"; fi
        fi
        if [ "$USE_TRUNK" = y ]; then
            local host=${TRUNK_HOST%%:*}
            cat <<EOF

; The SIP provider.
[trunk-auth]
type=auth
auth_type=userpass
username=$TRUNK_AUTH_USER
password=$TRUNK_PASS

[trunk]
type=aor
contact=sip:$TRUNK_HOST

[trunk]
type=endpoint
transport=transport-udp
context=from-trunk
disallow=all
allow=ulaw
outbound_auth=trunk-auth
aors=trunk
$( [ "${TRUNK_SRTP:-n}" = y ] && echo "media_encryption=sdes" || echo "; plain RTP (media_encryption=sdes for a provider that encrypts)" )
from_user=$TRUNK_USER
from_domain=$host
direct_media=no
rtp_symmetric=yes
force_rport=yes
rewrite_contact=yes
ice_support=no
timers=no

[trunk-identify]
type=identify
endpoint=trunk
match=$host
EOF
            # Callcentric sends calls from more addresses than its registrar's.
            if [ "${TRUNK_PROVIDER:-}" = callcentric ]; then
                printf 'match=204.11.192.0/22\nmatch=199.87.144.0/21\n'
            fi
            if [ "$TRUNK_REGISTER" = y ]; then
                cat <<EOF

[trunk-registration]
type=registration
transport=transport-udp
outbound_auth=trunk-auth
server_uri=sip:$TRUNK_HOST
client_uri=sip:$TRUNK_USER@$host
contact_user=$TRUNK_USER
retry_interval=60
forbidden_retry_interval=600
expiration=300
EOF
            fi
        fi
    } > "$GEN/pjsip.conf"

    {
        cat <<EOF
; Written by setup.sh. Run ./setup.sh again to change it.
[general]
static=yes
writeprotect=yes

EOF
        cat <<EOF

; Every call ends up here: answered by the modem through the pacer.
[modem]
EOF
        if [ "$RECORD" = y ]; then
            # Both sides together, and each alone. Not with under 1 GB left.
            cat <<'EOF'
exten => s,1,Set(FREE=0${FILTER(0-9,${SHELL(df --output=avail -k /recordings | tail -1)})})
 same => n,Answer()
 same => n,GotoIf($[${FREE} < 1000000]?full)
 same => n,Set(REC=/recordings/${STRFTIME(${EPOCH},,%Y-%m-%d_%H-%M-%S)}_${UNIQUEID})
 same => n,MixMonitor(${REC}.wav,r(${REC}-caller.wav)t(${REC}-server.wav))
 same => n,Goto(answered)
 same => n(full),Log(WARNING,Not recording this call: under 1 GB of disk space left)
 same => n(answered),NoOp()
EOF
        else
            echo 'exten => s,1,Answer()'
        fi
        # The caller's number goes along in the call's id, for the plugins.
        cat <<'EOF'
 same => n,Set(NUM=${IF($["${CALLERID(num)}" =~ "^[+]?[0-9]+$"]?${FILTER(0-9,${CALLERID(num)})}:)}ffffffffffffffff)
EOF
        cat <<EOF
 same => n,AudioSocket(9000\${NUM:0:4}-\${NUM:4:4}-\${NUM:8:4}-\${NUM:12:4}-000000000090,127.0.0.1:$PACER_PORT)
 same => n,Hangup()
EOF
        if [ "$USE_ATA" = y ]; then
            cat <<EOF

[from-ata]
exten => $MODEM_NUMBER,1,Goto(modem,s,1)
; A PAP2's *99 modem-mode prefix.
exten => *99$MODEM_NUMBER,1,Goto(modem,s,1)
EOF
        fi
        if [ "$USE_TRUNK" = y ]; then
            cat <<EOF

[from-trunk]
; Whatever the provider puts in the request: a number, +number, or the
; account's username (SignalWire sends calls to the SIP username).
exten => _X.,1,Goto(modem,s,1)
exten => _+X.,1,Goto(modem,s,1)
exten => _[a-zA-Z].,1,Goto(modem,s,1)
exten => _[a-zA-Z],1,Goto(modem,s,1)
exten => s,1,Goto(modem,s,1)
EOF
        fi
    } > "$GEN/extensions.conf"

    # Asterisk reads these inside its container as its own user; the folder
    # around them stays yours alone.
    chmod 644 "$GEN/pjsip.conf" "$GEN/extensions.conf" "$GEN/rtp.conf"
}

# --- after starting ---------------------------------------------------------

wait_ready() {
    local i
    for i in $(seq 1 30); do
        if "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "core show version" >/dev/null 2>&1; then return 0; fi
        sleep 2
    done
    return 1
}

check() {
    local ok=1
    echo; bold "Checking that everything works"
    if "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "module show like app_audiosocket" 2>/dev/null | grep -q Running; then
        good "Asterisk (the phone exchange) is running."
    else warn "Asterisk or its AudioSocket module is not running."; ok=0; fi
    if "${DOCKER[@]}" exec v90modem-answerer sh -c "cat /proc/net/tcp" 2>/dev/null | awk '{print $2, $4}' \
        | grep -qi ":$(printf '%04X' "$ANSWERER_PORT") 0A"; then
        good "The modem answerer is ready for calls."
    else warn "The modem answerer is not ready yet."; ok=0; fi
    if [ "${USE_TRUNK:-n}" = y ] && [ "${TRUNK_REGISTER:-n}" = y ]; then
        local reg=""
        info "Logging in to the SIP provider (up to 20 seconds)..."
        for _ in $(seq 1 10); do
            reg=$("${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "pjsip show registrations" 2>/dev/null | grep -E 'trunk-registration' || true)
            echo "$reg" | grep -q Registered && break
            sleep 2
        done
        if echo "$reg" | grep -q Registered; then good "Logged in to the SIP provider."
        else
            warn "Not logged in to the SIP provider yet. Check its server name, username and"
            warn "password (to retype them: $CMD, then SIP Config)."
            ok=0
        fi
    fi
    [ $ok = 1 ]
}

# What to do now, in numbered steps. "again" leaves out the one-time note
# about a password made up during setup.
instructions() {
    local n=0 when=${1-}
    step() { n=$((n + 1)); echo; bold "  $n. $1"; }
    ata_row() { printf '       %-20s %s\n' "$1" "$2"; }
    echo; bold "What to do next"
    if [ "${USE_ATA:-n}" = y ]; then
        step "Set up the ATA"
        info "   Open the ATA's settings page (for a PAP2, type its address into a web"
        info "   browser) and, on the line the modem is plugged into, set:"
        ata_row "Proxy / SIP server" "$LAN_IP:$SIP_PORT"
        ata_row "User ID" "$ATA_USER"
        if [ "${ATA_PASS_MADE:-n}" = y ] && [ "$when" != again ]; then
            ata_row "Password" "$ATA_PASS   <- made up for you: write it down"
        else
            ata_row "Password" "the one you chose ($(if [ "$IN_MENU" = y ]; then echo "SIP Config shows it"; else echo "$CMD status --show-password shows it"; fi))"
        fi
        if [ "$USE_ATA2" = y ]; then
            ata_row "Second line: User ID" "$ATA2_USER (the rest is the same)"
            if [ "${ATA2_PASS_MADE:-n}" = y ] && [ "$when" != again ]; then
                ata_row "             Password" "$ATA2_PASS   <- made up for you: write it down"
            else
                ata_row "             Password" "the one you chose"
            fi
        fi
        ata_row "Codec" "G.711 u-law only"
        ata_row "Jitter buffer" "small and fixed"
        info "   and turn OFF silence suppression, echo cancellation and echo suppression."
        info "   Then the modem dials $MODEM_NUMBER (on a PAP2: *99$MODEM_NUMBER)."
        if [ "$USE_ATA2" = y ]; then info "   Both lines dial the same number."; fi
    fi
    if [ "${USE_TRUNK:-n}" = y ]; then
        step "Let calls in through your router"
        info "   In your router's settings (often under \"Port forwarding\"), send these to"
        info "   this server, $LAN_IP:"
        info "     UDP port $SIP_PORT, and UDP ports $RTP_START to $RTP_END"
        info "   If the router has a \"SIP ALG\" option, turn it off: it breaks calls."
        info "   Callers then dial your number from the SIP provider."
    fi
    if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q 'Status: active'; then
        step "Open this machine's firewall"
        info "   This machine's firewall (ufw) is on. Allow the call ports with:"
        info "     sudo ufw allow $SIP_PORT/udp && sudo ufw allow $RTP_START:$RTP_END/udp"
    else
        step "Check this machine's firewall"
        info "   If it has one turned on, allow UDP port $SIP_PORT and UDP $RTP_START-$RTP_END."
    fi
    step "Set up the dial-up connection on the calling computer"
    if [ "${PPP_LOGIN:-n}" = y ]; then
        info "   Username: $PPP_USER   Password: the one you chose"
        info "   (another username for each person: $CMD user add NAME)"
    elif [ "$(user_count)" != 0 ]; then
        info "   Username and password: as made with $CMD user add NAME."
    else
        info "   Leave the username and password blank."
    fi
    info "   DNS server: $(if on_lan; then echo "$PPP_LAN_DNS"; else echo 10.0.2.3; fi)"
    if on_lan; then
        info "   Two modems on one computer can share a connection: turn on multilink there."
        info "   Each caller gets one of the addresses $PPP_LAN_POOL. To give"
        info "   someone always the same one: $CMD user address NAME ADDRESS."
    fi
    [ "$IN_MENU" = n ] || return 0
    echo
    bold "Useful commands"
    row "  $CMD status" "is it running? recent calls"
    row "  $CMD logs" "watch calls as they happen"
    row "  $CMD" "the menu: change settings, users and more"
    if can_autoupdate; then row "  $CMD update" "update now"; fi
    row "  $CMD help" "all the commands"
}

load_settings() {
    if [ -f "$SETTINGS" ]; then
        bash -n "$SETTINGS" 2>/dev/null || die "$SETTINGS has a mistake in it:
$(bash -n "$SETTINGS" 2>&1 | head -2 || true)"
        set -a; . "$SETTINGS"; set +a
    fi
    # Typed by hand, yes and no come in many ways.
    local v
    for v in USE_ATA USE_ATA2 USE_TRUNK TRUNK_REGISTER TRUNK_SRTP X2 K56 PCM_UP QC V8BIS PPP_LOGIN PPP_LAN RECORD AUTO_UPDATE; do
        case ${!v-} in
            [Yy]|[Yy][Ee][Ss]|[Tt][Rr][Uu][Ee]|[Oo][Nn]|1) printf -v "$v" y ;;
            [Nn]|[Nn][Oo]|[Ff][Aa][Ll][Ss][Ee]|[Oo][Ff][Ff]|0) printf -v "$v" n ;;
            '') ;;
            *) die "$v=${!v} in $SETTINGS: it can be y or n." ;;
        esac
    done
    # Answers that older versions of this script did not save.
    if [ -z "${TRUNK_SRTP:-}" ]; then   # SignalWire encrypts the audio
        case ${TRUNK_HOST:-} in *signalwire*) TRUNK_SRTP=y ;; *) TRUNK_SRTP=n ;; esac
    fi
    : "${PUBLIC_IP:=}" "${TRUNK_PROVIDER:=}" "${TRUNK_REGISTER:=y}"
    : "${X2:=y}" "${K56:=n}" "${PCM_UP:=y}" "${QC:=y}" "${V8BIS:=n}"
    : "${PPP_LOGIN:=n}" "${PPP_USER:=}" "${PPP_PASSWORD:=}"
    : "${USE_ATA2:=n}" "${ATA2_USER:=}" "${ATA2_PASS:=}"
    : "${PPP_LAN:=n}" "${PPP_LAN_POOL:=}" "${PPP_LAN_DNS:=1.1.1.1}"
    : "${RECORD:=n}" "${AUTO_UPDATE:=}"
}

# --- updates ----------------------------------------------------------------

BRANCH=${V90_BRANCH:-$(git -C "$ROOT" symbolic-ref --quiet --short HEAD 2>/dev/null || echo main)}
TIMER=v90modem-update
UPDATE_LOG=$DEPLOY/logs/update.log

# Updating by itself needs a copy made with git, and systemd or cron. (The
# Windows installer runs this in a helper container, which has neither.)
can_autoupdate() {
    [ -z "${V90_SETUP_CMD:-}" ] && [ -d "$ROOT/.git" ] && command -v git >/dev/null 2>&1 \
        && { [ -d /run/systemd/system ] || command -v crontab >/dev/null 2>&1; }
}

update_source() { git -C "$ROOT" remote get-url origin 2>/dev/null | sed -E 's#//[^/@]*@#//#'; }

# In the group by now, even if this login is from before that.
in_docker_group() { id -nG "$(id -un)" | tr ' ' '\n' | grep -qx docker && command -v sg >/dev/null 2>&1; }

# Turn the nightly update on or off, as AUTO_UPDATE says. It runs as the
# person who set the server up, not as root.
apply_autoupdate() {
    can_autoupdate || return 0
    if [ "${AUTO_UPDATE:-n}" = y ] && ! docker info >/dev/null 2>&1 && ! in_docker_group; then
        echo
        info "Updating at night cannot stop to ask for a password, so your user ($(id -un))"
        info "has to be allowed to use Docker without one. Docker can change anything on"
        info "this machine, so that is as good as being an administrator."
        local yn; ask_yes yn "Allow it (sudo usermod -aG docker $(id -un))?" y
        if [ "$yn" != y ] || ! sudo usermod -aG docker "$(id -un)"; then
            warn "Then updates are not automatic. Update by hand with: $CMD update"
            AUTO_UPDATE=n
            sed -i 's/^AUTO_UPDATE=.*/AUTO_UPDATE=n/' "$SETTINGS"
        fi
    fi
    local on=${AUTO_UPDATE:-n} units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
    if [ -d /run/systemd/system ] && systemctl --user show-environment >/dev/null 2>&1; then
        if [ "$on" = y ]; then
            mkdir -p "$units"
            printf '[Unit]\nDescription=Update the V.90 modem server\n\n[Service]\nType=oneshot\nExecStart=/usr/bin/env bash "%s" update --auto\n' \
                "$ROOT/setup.sh" > "$units/$TIMER.service"
            printf '[Unit]\nDescription=Update the V.90 modem server every night\n\n[Timer]\nOnCalendar=*-*-* 04:00\nRandomizedDelaySec=2h\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n' \
                > "$units/$TIMER.timer"
            systemctl --user daemon-reload && systemctl --user enable --now "$TIMER.timer" >/dev/null 2>&1 \
                || { warn "The nightly update could not be switched on."; return 0; }
            # Without this a user's timers stop when they log out.
            loginctl enable-linger "$(id -un)" >/dev/null 2>&1 \
                || warn "Updates run only while you are logged in. To change that: sudo loginctl enable-linger $(id -un)"
        elif [ -e "$units/$TIMER.timer" ]; then
            systemctl --user disable --now "$TIMER.timer" >/dev/null 2>&1 || true
            rm -f "$units/$TIMER.timer" "$units/$TIMER.service"
            systemctl --user daemon-reload || true
        fi
    elif command -v crontab >/dev/null 2>&1; then
        local old new
        old=$(crontab -l 2>/dev/null || true)
        new=$(printf '%s\n' "$old" | grep -v "# $TIMER\$" || true)
        if [ "$on" = y ]; then
            new=$(printf '%s\n%d %d * * * bash "%s" update --auto # %s' "$new" $((RANDOM % 60)) $((4 + RANDOM % 2)) "$ROOT/setup.sh" "$TIMER")
        fi
        [ "$new" = "$old" ] || printf '%s\n' "$new" | sed '/./,$!d' | crontab -
    elif [ "$on" = y ]; then
        warn "Neither systemd nor cron can be used here, so updates are not automatic."
        return 0
    fi
    if [ "$on" = y ]; then good "Automatic updates are on (every night, between 4 and 6). $CMD autoupdate off stops them."; fi
}

calls_now() {
    "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "core show channels count" 2>/dev/null | awk '/active call/ {print $1; exit}'
}

# Is every part that should run still running, a little after starting?
parts_up() {
    local c want=(v90modem-asterisk v90modem-pacer v90modem-answerer)
    wait_ready || return 1
    sleep 10
    for c in "${want[@]}"; do
        [ "$("${DOCKER[@]}" inspect -f '{{.State.Running}} {{.RestartCount}}' "$c" 2>/dev/null)" = "true 0" ] || return 1
    done
}

IMAGES=(v90modem-asterisk v90modem-answerer)

# update [--auto]: fetch, build, and swap in the new version. The calls keep
# being answered by the old one until the new one is built.
cmd_update() {
    local auto=n old new i
    [ "${1-}" = --auto ] && auto=y
    need_setup
    if [ "$auto" = y ] && [ -z "${V90_IN_GROUP:-}" ] && ! docker info >/dev/null 2>&1 && in_docker_group; then
        export V90_IN_GROUP=1 V90_ROOT=$ROOT
        exec sg docker -c 'bash "$V90_ROOT/setup.sh" update --auto'
    fi
    [ -d "$ROOT/.git" ] && command -v git >/dev/null 2>&1 \
        || die "This copy was not made with git, so run: bash update.sh"
    exec 9>"$GEN/update.lock"
    if command -v flock >/dev/null 2>&1; then flock -n 9 || die "An update is already running."; fi
    if [ "$auto" = y ]; then
        mkdir -p "$DEPLOY/logs"
        [ "$(stat -c %s "$UPDATE_LOG" 2>/dev/null || echo 0)" -lt 2000000 ] || mv -f "$UPDATE_LOG" "$UPDATE_LOG.old"
        exec >> "$UPDATE_LOG" 2>&1 </dev/null
        echo "--- $(date '+%F %T')"
        export GIT_TERMINAL_PROMPT=0
        docker info >/dev/null 2>&1 || die "Docker cannot be used without a password by $(id -un), so nothing was updated.
       To allow it: sudo usermod -aG docker $(id -un), then log in again."
    fi
    find_docker; load_settings; derive_ports
    if [ "$auto" = y ] && [ "$("${DOCKER[@]}" inspect -f '{{.State.Running}}' v90modem-asterisk 2>/dev/null)" != true ]; then
        info "The server is stopped, so it is left alone."; return 0
    fi
    git -C "$ROOT" fetch --quiet origin "$BRANCH" || die "Could not reach the server's code. Nothing was changed."
    old=$(git -C "$ROOT" rev-parse HEAD); new=$(git -C "$ROOT" rev-parse FETCH_HEAD)
    if [ "$old" = "$new" ] || git -C "$ROOT" merge-base --is-ancestor "$new" "$old"; then good "Already the newest version."; return 0; fi
    if [ "$auto" = y ] && [ "$(cat "$GEN/update.failed" 2>/dev/null)" = "$new" ]; then
        info "Version ${new:0:9} did not start last time; waiting for a newer one."; return 0
    fi
    if ! git -C "$ROOT" diff --quiet HEAD; then
        die "Files here have been edited, so nothing was updated. See them with: git -C $ROOT status"
    fi
    bold "Updating from ${old:0:9} to ${new:0:9}"
    git -C "$ROOT" log --format='  - %s' -n 20 "$old..$new" | cat
    [ "$auto" = y ] || check_disk
    # The running version is kept as :previous; the one before that goes.
    for i in "${IMAGES[@]}"; do
        local before; before=$("${DOCKER[@]}" image inspect -f '{{.Id}}' "$i:previous" 2>/dev/null || true)
        "${DOCKER[@]}" tag "$i" "$i:previous" 2>/dev/null || continue
        [ -z "$before" ] || "${DOCKER[@]}" rmi "$before" >/dev/null 2>&1 || true
    done
    git -C "$ROOT" merge --ff-only --quiet "$new" || die "This copy has its own commits, so it cannot simply be updated."
    # The rest is done by the new version's own setup.sh.
    exec bash "$ROOT/setup.sh" finish-update "$old" "$auto"
}

finish_update() {
    local old=$1 auto=$2 i restart=n
    find_docker; load_settings; derive_ports
    if was_fax_only; then
        # Never turn a fax line into a modem line by itself.
        git -C "$ROOT" rev-parse HEAD > "$GEN/update.failed"
        git -C "$ROOT" reset --quiet --keep "$old"
        warn "This server answers faxes only, and newer versions are for modems only. It was"
        warn "not updated and goes on as it is. The fax server is now: $FAX_URL"
        return 0
    fi
    if was_bbs; then
        # Nor give callers the internet where they had a BBS.
        git -C "$ROOT" rev-parse HEAD > "$GEN/update.failed"
        git -C "$ROOT" reset --quiet --keep "$old"
        warn "Newer versions have no BBS, and this server gives callers one. It was not"
        warn "updated and goes on as it is. To update it: run $CMD, choose b, then PPP only,"
        warn "and after that $CMD update."
        return 0
    fi
    cp -p "$SETTINGS" "$SETTINGS.before"      # write_configs may drop what only the old version asks
    write_configs
    if compose build; then
        # Not in the middle of anyone's call: wait for up to 3 hours.
        for i in $(seq 1 360); do
            [ "$(calls_now || true)" = "" ] || [ "$(calls_now || true)" = 0 ] && break
            [ "$i" != 1 ] || info "A call is on; waiting for it to end."
            sleep 30
        done
        if [ "$i" != 360 ]; then
            if compose up -d --force-recreate && parts_up; then
                drop_faxd
                rm -f "$GEN/update.failed" "$GEN/ppp/users"
                save_stamp
                good "Updated."
                return 0
            fi
            warn "The new version did not start properly."
            restart=y
            git -C "$ROOT" rev-parse HEAD > "$GEN/update.failed"
        else warn "There was a call on all the time; trying again tomorrow."; fi
    else warn "The new version could not be built."; git -C "$ROOT" rev-parse HEAD > "$GEN/update.failed"; fi
    info "Going back to the version before."
    git -C "$ROOT" reset --quiet --keep "$old"
    mv -f "$SETTINGS.before" "$SETTINGS"
    for i in "${IMAGES[@]}"; do
        if "${DOCKER[@]}" image inspect "$i:previous" >/dev/null 2>&1; then "${DOCKER[@]}" tag "$i:previous" "$i"; fi
    done
    # Without a restart the old version is still running, perhaps with a call.
    exec bash "$ROOT/setup.sh" back-to-previous "$restart"
}

cmd_setup() {
    load_settings
    if ! is_set_up; then
        bold "V.90 modem server setup"
        info "This sets up a dial-up server: modems call it and get online through it."
        info "It runs in Docker."
        echo
    fi
    find_docker
    our_ports

    if was_fax_only; then
        warn "This server was set up for faxes only. That is now a project of its own:"
        warn "  $FAX_URL"
        local yn; ask_yes yn "Turn this one into a modem server instead?" n
        [ "$yn" = y ] || { keep_fax_only; exit 0; }
        LINE_MODE=
    fi

    if was_bbs; then
        warn "$BBS_GONE"
        warn "Callers get the internet (PPP) from now on. Your own files in deploy/bbs stay."
        if is_set_up; then pause; fi
        SERVICE=ppp
    fi

    if is_set_up; then cmd_menu; return 0; fi

    bold "How this works"
    info "1. A few questions (a few minutes)."
    info "   - Press Enter to take the suggestion shown in [brackets]."
    info "   - [Y/n] means Enter is yes; [y/N] means Enter is no."
    info "   - A mistyped answer is simply asked again."
    info "   - Ctrl-C quits at any time; nothing is changed until you confirm."
    info "2. You check a summary and confirm."
    info "3. It builds and starts the server, then shows what to do next."
    echo
    info "Good to have at hand:"
    info "  - for a SIP provider: your account's SIP server, username and password"
    info "  - for an ATA: access to its settings page (you type the server's details"
    info "    into it at the end)"
    echo
    questions
    summary
    echo
    info "Nothing has been changed yet."
    local go; ask_yes go "Save these settings, then build and start the server?" y
    [ "$go" = y ] || { info "Nothing changed. Run $CMD again whenever you like."; exit 0; }
    build_server
    apply_autoupdate
    instructions
    echo
    info "Run $CMD again at any time: it opens a menu to change things."
}

# Every answer that a server cannot do without is there.
is_set_up() {
    [ -f "$SETTINGS" ] && [ -n "${LAN_IP:-}" ] && [ -n "${LAN_NET:-}" ] && [ -n "${SIP_PORT:-}" ] \
        && [ -n "${RTP_START:-}" ] && [ -n "${PACER_PORT:-}" ] && [ -n "${USE_ATA:-}" ] && [ -n "${USE_TRUNK:-}" ]
}

# A fingerprint of the code the server is made of. The one of the last build is
# kept, to notice that an installer has put newer code here since.
code_stamp() {
    (cd "$ROOT" && LC_ALL=C find setup.sh Dockerfile CMakeLists.txt deploy/compose*.yaml deploy/asterisk scripts server-files src third_party \
        \( -name target -o -name __pycache__ -o -name build \) -prune -o -type f ! -name '*.so' ! -name '*.log' ! -name '*.db' -print0 2>/dev/null \
        | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -c1-64) || true
}
code_is_new() { [ "$(cat "$GEN/built" 2>/dev/null || true)" != "$(code_stamp)" ]; }
save_stamp() { code_stamp > "$GEN/built"; }

# Asks first when starting anew would end someone's call.
may_end_calls() {
    local n yn
    n=$(calls_now || true)
    [ -n "$n" ] && [ "$n" != 0 ] || return 0
    warn "There is a call on now, and this ends it."
    ask_yes yn "Go on?" n
    [ "$yn" = y ]
}

# Save the settings, build the server and start it.
build_server() {
    may_end_calls || { info "Nothing changed on the running server."; exit 0; }
    STAGE="saving the settings"
    write_configs
    drop_faxd
    echo; bold "Building the server"
    info "The first build downloads and compiles a lot, so it takes a while (longer on"
    info "a slow machine or connection). Lots of text scrolling by is normal. Later"
    info "builds are much quicker."
    check_disk
    echo
    STAGE="building"
    kernel_ppp
    compose build || die "The build failed. The messages just above say why (most often: no internet
       connection, or a full disk). Your answers are saved: fix that, and run $CMD
       again."
    echo; bold "Starting the server"
    STAGE="starting"
    compose up -d --force-recreate || die "The server would not start (see the messages above, or $CMD logs)."
    save_stamp
    info "Waiting for it to come up..."
    wait_ready || warn "Asterisk is slow to start."
    sleep 3
    STAGE=done
    if check; then
        rm -f "$GEN/ppp/users"      # users.env has them (start_users)
        echo; printf '%s%s%s\n' "$C_G$C_B" "All set: the server is running." "$C_0"
    else
        echo; warn "The server is running, but something above needs a look."
        warn "$CMD logs shows what each part is doing (Ctrl-C stops watching)."
    fi
}

cmd_rebuild() {
    local problem
    [ $# = 0 ] || die "Type: $CMD rebuild"
    load_settings
    is_set_up || die "Not set up yet. Run $CMD first."
    ! was_fax_only || die "This server was set up for faxes only. Run $CMD."
    ! was_bbs || die "$BBS_GONE Run $CMD."
    find_docker; derive_ports; our_ports
    (umask 077; start_users)
    problem=$(settings_problem); [ -z "$problem" ] || die "$problem"
    build_server
}

# Use the settings as they are now, without questions or a build.
apply_settings() {
    local image=v90modem-answerer
    "${DOCKER[@]}" image inspect "$image" >/dev/null 2>&1 || die "The server has not been built yet: $CMD rebuild"
    may_end_calls || { info "Nothing changed on the running server."; exit 0; }
    kernel_ppp
    STAGE="saving the settings"
    write_configs
    if on_lan && ! "${DOCKER[@]}" run --rm --network none --entrypoint test "$image" -f /opt/v90/ppp-lan.py; then
        info "The running version is too old for this, so the new one is built first."
        STAGE="building"
        compose build || die "The build failed (see the messages above)."
        save_stamp
    fi
    STAGE="starting"
    compose up -d --force-recreate --no-build || die "The server would not start (see the messages above, or $CMD logs)."
    wait_ready || warn "Asterisk is slow to start."
    sleep 3
    STAGE=done
    check || warn "Something above needs a look. $CMD logs shows what each part is doing."
}

cmd_apply() {
    [ $# = 0 ] || die "Type: $CMD apply"
    find_docker; need_setup; load_settings; derive_ports
    ! was_fax_only || die "This server was set up for faxes only. Run $CMD."
    ! was_bbs || die "$BBS_GONE Run $CMD."
    (umask 077; start_users)
    check_lan
    summary; echo
    apply_settings
    apply_autoupdate
    echo; good "The settings in deploy/generated/settings.env are in use."
}

ppp_now() {
    if on_lan; then row "PPP" "lan: on your local network, through pppd ($PPP_LAN_POOL)"
    else row "PPP" "slirp: hidden behind this server"; fi
}

cmd_ppp() {
    local what=${1-} name pass hash problem
    need_setup; load_settings
    case $what in
        lan) [ $# -le 2 ] || die "Type: $CMD ppp lan, or $CMD ppp lan FIRST-LAST" ;;
        slirp) [ $# = 1 ] || die "Type: $CMD ppp slirp" ;;
        "") ppp_now
            echo
            info "$CMD ppp lan     callers on your local network (pppd): LAN games, multilink"
            info "$CMD ppp slirp   callers hidden behind this server (SLiRP): the simple way"
            return 0 ;;
        *) die "Type $CMD ppp lan, or $CMD ppp slirp." ;;
    esac
    ! was_fax_only || die "This server was set up for faxes only. Run $CMD."
    ! was_bbs || die "$BBS_GONE Run $CMD."
    find_docker; derive_ports
    (umask 077; start_users)
    if [ "$what" = slirp ]; then PPP_LAN=n
    else
        can_lan || die "This needs a server on Linux, on your own network."
        PPP_LAN=y
        if [ $# = 2 ]; then
            problem=$(pool_problem "$2"); [ -z "$problem" ] || die "$2: $problem"
            PPP_LAN_POOL=$2
        else ask_pool; fi
        if [ "$PPP_LOGIN" != y ] && [ "$(user_count)" = 0 ]; then
            echo
            info "Callers must log in to be on your network. Choose the first login"
            info "(more later: $CMD user add NAME)."
            ask_check name "Username" dialup '^[A-Za-z0-9_.@-]{1,64}$' "Use letters, digits, '.', '_', '@' or '-' in the username."
            new_password pass
            hash=$(hash_password "$pass") || hash=
            [[ $hash == '$6$'* ]] || die "The password could not be stored: install openssl and try again. Nothing was changed."
            (save_user "$name" "$hash")
        fi
    fi
    echo
    apply_settings
    echo; ppp_now
}

show_status() {
    bold "Parts of the server"; compose ps
    echo; bold "Phone connections"
    "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "pjsip show contacts" 2>/dev/null | grep -E 'Contact:' \
        || info "(no ATA or other device is logged in)"
    "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "pjsip show registrations" 2>/dev/null | grep -E 'Registered|Rejected|Unregistered|Failed' || true
    "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "core show channels count" 2>/dev/null | grep -i 'active call' || true
    echo; bold "Recent modem calls (last 24 hours)"
    "${DOCKER[@]}" logs --since 24h v90modem-answerer 2>&1 | grep -E 'DATA MODE|call summary' | tail -10 \
        || info "(none)"
}

show_passwords() {
    bold "Passwords"
    if [ "${USE_ATA:-n}" = y ]; then row "ATA password" "$ATA_PASS"; fi
    if [ "${USE_ATA:-n}" = y ] && [ "$USE_ATA2" = y ]; then row "Second line" "$ATA2_PASS"; fi
    if [ "${PPP_LOGIN:-n}" = y ]; then row "Dial-up login" "$PPP_USER / $PPP_PASSWORD"; fi
    if [ "${USE_ATA:-n}" != y ] && [ "${PPP_LOGIN:-n}" != y ]; then info "(no passwords to show)"; fi
}

cmd_status() {
    find_docker; need_setup; load_settings
    derive_ports
    show_status
    if [ "${1-}" = --show-password ]; then echo; show_passwords; fi
    instructions again
}

# --- the menu ---------------------------------------------------------------

# What a server that is set up already shows, in the manner of a BBS. Settings
# changed here wait until they are applied, all with one restart. Users, and
# what is under Server Control, change at once.

settings_now() { local v; for v in "${SETTING_NAMES[@]}"; do printf '%s=%q\n' "$v" "${!v-}"; done; }
settings_saved() { (unset "${SETTING_NAMES[@]}"; load_settings; settings_now); }
changed() { [ "$(settings_now)" != "$SAVED" ]; }

# What keeps the server from working with these settings, if anything.
settings_problem() {
    if [ "$USE_ATA" != y ] && [ "$USE_TRUNK" != y ]; then
        echo "Calls need a way in: turn on the local line or a SIP provider (SIP Config)."; return; fi
    if [ "$USE_ATA" = y ] && { [ -z "${ATA_USER:-}" ] || [ -z "${ATA_PASS:-}" ] || [ -z "${MODEM_NUMBER:-}" ]; }; then
        echo "The local line needs a username, a password and a number (SIP Config)."; return; fi
    if [ "$USE_TRUNK" = y ] && { [ -z "${TRUNK_HOST:-}" ] || [ -z "${TRUNK_USER:-}" ] || [ -z "${TRUNK_PASS:-}" ]; }; then
        echo "The SIP provider needs a server, a username and a password (SIP Config)."; return; fi
    local problem; problem=$(ports_problem || true)
    if [ -n "$problem" ]; then echo "$problem (Network Config)"; return; fi
    lan_problem
}

BAR=══════════════════════════════════════════════════════════════════
THIN=──────────────────────────────────────────────────────────────────
NOTE=       # shown once, above the question

# screen "Title": a clean screen with the title in a box
screen() {
    if [ -t 1 ]; then printf '\033[H\033[2J'; else echo; fi
    printf '%s╔%s╗\n║%s  %-34s%28s  %s║\n╚%s╝%s\n' "$C_C" "$BAR" "$C_0$C_B" "$1" "V.90 MODEM SERVER" "$C_0$C_C" "$BAR" "$C_0"
}
rule() { printf ' %s%s%s\n' "$C_C" "$THIN" "$C_0"; }
# item KEY "Name" "how it is now"
item() { local now=${3-}; printf '   %s[%s]%s %-22s %s%s%s\n' "$C_C$C_B" "$1" "$C_0" "$2" "$C_D" "${now:0:46}" "$C_0"; }

# The line to choose on: menu_key VAR
menu_key() {
    local _k
    rule
    if [ -n "$NOTE" ]; then warn "$NOTE"; NOTE=; fi
    if changed; then warn "You have changes that are not in use yet. A in the main menu applies them."; fi
    read -r -p "  Your choice: " _k || no_input
    _k=${_k//[[:space:]]/}
    printf -v "$1" '%s' "${_k,,}"
}
no_such() { if [ -n "$1" ]; then NOTE="There is no $1 here."; fi; }
pause() { echo; read -r -p "  Press Enter to go on " _ || no_input; }

# Do one thing outside the menu, so that a mistake or Ctrl-C there comes back
# to it. PART is how it ended.
run_part() {
    echo
    trap - ERR; trap : INT; set +e
    (
        IN_PART=y; STAGE=asking
        trap on_interrupt INT; trap 'on_error $LINENO' ERR; set -e
        "$@"
    )
    PART=$?
    show_typing
    set -e; trap 'on_error $LINENO' ERR; trap on_interrupt INT
}

server_state() {
    local up n
    up=$("${DOCKER[@]}" inspect -f '{{.State.Running}}' v90modem-asterisk v90modem-pacer v90modem-answerer 2>/dev/null | grep -c true || true)
    case $up in
        3)  n=$(calls_now || true)
            case ${n:-?} in
                0) echo "${C_G}running${C_0}, no calls now" ;;
                1) echo "${C_G}running${C_0}, 1 call now" ;;
                '?') echo "${C_Y}starting${C_0}" ;;
                *) echo "${C_G}running${C_0}, $n calls now" ;;
            esac ;;
        0)  echo "${C_R}stopped${C_0} (start it in Server Control)" ;;
        *)  echo "${C_Y}only partly running${C_0} (see Status)" ;;
    esac
}

provider_name() {
    case ${TRUNK_PROVIDER:-} in signalwire) echo SignalWire ;; callcentric) echo Callcentric ;; *) echo "$TRUNK_HOST" ;; esac
}
sip_now() {
    local t=
    if [ "$USE_ATA" = y ]; then t="ATA"; [ "$USE_ATA2" != y ] || t="ATA (2 lines)"; fi
    if [ "$USE_TRUNK" = y ]; then t="${t:+$t, }$(provider_name)"; fi
    echo "${t:-none}"
}
modes_now() {
    local t=
    [ "$X2" != y ] || t+=", x2"
    [ "$K56" != y ] || t+=", K56flex"
    [ "$PCM_UP" != y ] || t+=", PCM upstream"
    [ "$QC" != y ] || t+=", Quick Connect"
    [ "$V8BIS" != y ] || t+=", V.8bis"
    t=${t#, }; echo "${t:-none of the extras}"
}
users_now() {
    local n; n=$(user_count)
    if [ "$PPP_LOGIN" = y ]; then n=$((n + 1)); fi
    case $n in 0) echo "no login needed" ;; 1) echo "1 user" ;; *) echo "$n users" ;; esac
}

cmd_menu() {
    local k
    IN_MENU=y
    derive_ports
    (umask 077; start_users)
    SAVED=$(settings_saved)
    if code_is_new; then
        screen "Welcome back"
        echo
        info "The code here has not been built yet, or is newer than the server that runs."
        local yn; ask_yes yn "Build it and start it now, with your saved settings?" y
        if [ "$yn" = y ]; then
            run_part menu_build
            pause
        else NOTE="The new code is not in use yet: Server Control, Rebuild."; fi
    fi
    while true; do
        screen "Main Menu"
        printf '\n   Server  %s\n' "$(server_state)"
        if [ "$USE_ATA" = y ]; then printf '   Dial    %s on the local line\n' "$MODEM_NUMBER"; fi
        if [ "$USE_TRUNK" = y ]; then printf '   Dial    your %s number (%s)\n' "$(provider_name)" "$TRUNK_USER"; fi
        echo
        item M "Modem Config" "$(modes_now)"
        item S "SIP Config" "$(sip_now)"
        item I "Internet Config" "$(if on_lan; then echo "on your local network"; else echo "through this server"; fi)"
        item U "User Config" "$(users_now)"
        item N "Network Config" "$LAN_IP, SIP port $SIP_PORT"
        item R "Recording" "$(onoff "$RECORD")"
        item P "Plugins" "$(plugins_now)"
        echo
        item T "Status" "what is running, recent calls"
        item L "Live Log" "watch calls as they happen"
        item H "How to Connect" "what to type into the ATA and the PC"
        item C "Server Control" "restart, stop, update and more"
        echo
        if changed; then
            item A "Apply Changes" "use them now (restarts the server)"
            item X "Undo Changes" "back to what is in use"
        fi
        item Q "Quit"
        menu_key k
        case $k in
            m) menu_modem ;;
            s) menu_sip ;;
            i) menu_internet ;;
            u) menu_users ;;
            n) menu_network ;;
            r) menu_recording ;;
            p) menu_plugins ;;
            t) screen "Status"; run_part show_status; pause ;;
            l) screen "Live Log"; run_part cmd_logs ;;
            h) screen "How to Connect"; if changed; then echo; warn "This goes by the changes you have not applied yet."; fi
               instructions again; pause ;;
            c) menu_control ;;
            a) if changed; then menu_apply; else NOTE="There is nothing to apply."; fi ;;
            x) if changed; then menu_undo; else NOTE="There is nothing to undo."; fi ;;
            q)  menu_quit
                if [ "$LEAVE" = y ]; then break; fi ;;
            *) no_such "$k" ;;
        esac
    done
    echo; info "Goodbye! Run $CMD to come back."
    printf '\n  %sNO CARRIER%s\n' "$C_D" "$C_0"
}

menu_build() {
    local problem; problem=$(settings_problem)
    [ -z "$problem" ] || die "$problem"
    build_server
    apply_autoupdate
}

menu_apply() {
    local yn problem
    screen "Apply Changes"
    problem=$(settings_problem)
    if [ -n "$problem" ]; then echo; warn "$problem"; pause; return 0; fi
    summary; echo
    ask_yes yn "Use these settings now? It restarts the server." y
    [ "$yn" = y ] || return 0
    if code_is_new; then run_part build_server; else run_part apply_settings; fi
    SAVED=$(settings_saved)
    our_ports
    if changed; then echo; warn "The changes are still waiting."
    elif [ "$PART" = 0 ]; then echo; good "Your changes are in use."
    else echo; warn "Your changes are saved, but the server did not start with them."; fi
    pause
}

menu_undo() {
    unset "${SETTING_NAMES[@]}"
    load_settings; derive_ports
    NOTE="Your changes are undone."
}

# LEAVE is y when there is nothing more to do here.
menu_quit() {
    local k=d
    if changed; then
        echo
        info "a) Apply your changes   d) drop them and quit   b) back to the menu"
        ask_choice k "There are changes that are not in use yet" b a d b
    fi
    LEAVE=n
    case $k in
        a) menu_apply; if ! changed; then LEAVE=y; fi ;;
        d) LEAVE=y ;;
    esac
}

menu_modem() {
    local k
    while true; do
        screen "Modem Config"
        echo
        info "Always on: V.90, V.34, V.32bis, V.22bis, V.23, V.21, HST, Bell 103/212A/202"
        info "Type a number to switch one of these on or off:"
        echo
        item 1 "x2" "$(onoff "$X2")   U.S. Robotics 56k"
        item 2 "K56flex" "$(onoff "$K56")   Rockwell/Lucent (experimental)"
        item 3 "V.92 PCM upstream" "$(onoff "$PCM_UP")   faster uploads (experimental)"
        item 4 "V.92 Quick Connect" "$(onoff "$QC")   faster repeat calls"
        item 5 "V.8bis answering" "$(onoff "$V8BIS")   (experimental)"
        echo
        item 6 "Recommended" "x2, PCM upstream and Quick Connect"
        item B "Back"
        menu_key k
        case $k in
            1) flip X2; if [ "$X2$K56" = yy ]; then K56=n; NOTE="K56flex is off now: only one of x2 and K56flex can be on."; fi ;;
            2) flip K56; if [ "$X2$K56" = yy ]; then X2=n; NOTE="x2 is off now: only one of x2 and K56flex can be on."; fi ;;
            3) flip PCM_UP ;;
            4) flip QC ;;
            5) flip V8BIS ;;
            6) X2=y; K56=n; PCM_UP=y; QC=y; V8BIS=n ;;
            b|q) return 0 ;;
            *) no_such "$k" ;;
        esac
    done
}
flip() { if [ "${!1}" = y ]; then printf -v "$1" n; else printf -v "$1" y; fi; }

menu_sip() {
    local k
    while true; do
        screen "SIP Config"
        echo
        info "How calls reach this server."
        echo
        item 1 "Local line (ATA)" "$(if [ "$USE_ATA" = y ]; then echo "$ATA_USER, dials $MODEM_NUMBER"; else echo off; fi)"
        item 2 "Second local line" "$(if [ "$USE_ATA" = y ] && [ "$USE_ATA2" = y ]; then echo "$ATA2_USER"; else echo off; fi)"
        item 3 "SIP provider" "$(if [ "$USE_TRUNK" = y ]; then echo "$(provider_name), $TRUNK_USER"; else echo off; fi)"
        echo
        item 4 "Show the passwords" "of the local lines"
        item B "Back"
        menu_key k
        case $k in
            1)  screen "Local line (ATA)"; echo; ask_ata
                if [ "$USE_ATA" != y ] && [ "$USE_TRUNK" != y ]; then
                    USE_ATA=y; NOTE="Calls need a way in: set up a SIP provider before turning this off."; fi ;;
            2)  if [ "$USE_ATA" = y ]; then screen "Second local line"; echo; ask_ata2
                else NOTE="Turn on the first local line before the second."; fi ;;
            3)  screen "SIP provider"; echo; ask_trunk
                if [ "$USE_TRUNK" = y ]; then ask_public; else PUBLIC_IP=; fi ;;
            4)  screen "Passwords"; echo
                if [ "$USE_ATA" = y ]; then
                    row "$ATA_USER" "$ATA_PASS"
                    if [ "$USE_ATA2" = y ]; then row "$ATA2_USER" "$ATA2_PASS"; fi
                else info "(no local line)"; fi
                pause ;;
            b|q) return 0 ;;
            *) no_such "$k" ;;
        esac
    done
}

menu_internet() {
    local k
    while true; do
        screen "Internet Config"
        echo
        info "How callers get online once their modem has connected."
        echo
        item 1 "Through this server" "$(on_lan || echo "<- in use  ")hidden, simplest (SLiRP)"
        if can_lan; then
            item 2 "On your local network" "$(! on_lan || echo "<- in use  ")LAN games, multilink (pppd)"
            if on_lan; then
                echo
                item 3 "Callers' addresses" "$PPP_LAN_POOL"
                item 4 "DNS server for callers" "$PPP_LAN_DNS"
            fi
        fi
        item B "Back"
        menu_key k
        case $k in
            1)  PPP_LAN=n ;;
            2)  if can_lan; then
                    if [ -z "$PPP_LAN_POOL" ]; then screen "Callers' addresses"; echo; ask_pool; fi
                    PPP_LAN=y
                    if [ "$PPP_LOGIN" != y ] && [ "$(user_count)" = 0 ]; then
                        NOTE="Callers must log in for this: add a user in User Config."; fi
                else no_such "$k"; fi ;;
            3)  if on_lan; then screen "Callers' addresses"; echo; ask_pool; else no_such "$k"; fi ;;
            4)  if on_lan; then screen "DNS server for callers"; echo
                    ask_check PPP_LAN_DNS "DNS server" "$PPP_LAN_DNS" "$IPV4" "Type an IPv4 address, such as 1.1.1.1."
                else no_such "$k"; fi ;;
            b|q) return 0 ;;
            *) no_such "$k" ;;
        esac
    done
}

menu_users() {
    local k name address u
    while true; do
        screen "User Config"
        echo
        if [ "$PPP_LOGIN" = y ]; then printf '     %-24s %s\n' "$PPP_USER" "main login"; fi
        for u in $(user_names); do printf '     %-24s %s\n' "$u" "$(user_address "$u")"; done
        if [ "$PPP_LOGIN" != y ] && [ "$(user_count)" = 0 ]; then
            if on_lan; then info "No users yet, and callers on your local network must log in."
            else info "No users: anyone who calls gets online without a login."; fi
        fi
        echo
        item 1 "Add a user"
        item 2 "Change a password"
        item 3 "Remove a user"
        if on_lan; then item 4 "Fixed address" "always the same address for a user"; fi
        item 5 "Main login" "$(if [ "$PPP_LOGIN" = y ]; then echo "on"; else echo off; fi)"
        item B "Back"
        echo
        hint "1 to $(if on_lan; then echo 4; else echo 3; fi) count from the next call, with no restart. 5 waits until you apply it."
        menu_key k
        case $k in
            1)  ask_user name "Name of the new user" || continue
                run_part cmd_user add "$name"; pause ;;
            2|3)
                ask_user name "Which user" || continue
                if [ "$PPP_LOGIN" = y ] && [ "$name" = "$PPP_USER" ]; then
                    NOTE="$name is the main login: choose 5 to change it or turn it off."; continue; fi
                run_part cmd_user "$([ "$k" = 2 ] && echo password || echo remove)" "$name"; pause ;;
            4)  if ! on_lan; then no_such "$k"; continue; fi
                if [[ $'\n'$SAVED$'\n' != *$'\nPPP_LAN=y\n'* ]]; then
                    NOTE="First apply that callers go on your local network."; continue; fi
                ask_user name "Which user" || continue
                ask address "Address (or any, for a free one)" any
                run_part cmd_user address "$name" "$address"; pause ;;
            5)  screen "Main login"; echo; ask_login ;;
            b|q) return 0 ;;
            *) no_such "$k" ;;
        esac
    done
}
# ask_user VAR "Question": false when none is typed
ask_user() { ask "$1" "$2 (Enter: go back)" ""; [ -n "${!1}" ]; }

menu_network() {
    local k
    while true; do
        screen "Network Config"
        echo
        item 1 "This server" "$LAN_IP, network $LAN_NET"
        if [ "$USE_TRUNK" = y ]; then item 2 "Public address" "${PUBLIC_IP:-none}"; fi
        item 3 "Ports" "SIP $SIP_PORT, sound $RTP_START-$RTP_END"
        item B "Back"
        menu_key k
        case $k in
            1)  screen "This server"; echo; ask_network ;;
            2)  if [ "$USE_TRUNK" = y ]; then screen "Public address"; echo; ask_public; else no_such "$k"; fi ;;
            3)  screen "Ports"; echo
                info "Change them only if another program needs one. If your router forwards"
                info "them, or an ATA has the SIP port in it, change it there too."
                change_ports ;;
            b|q) return 0 ;;
            *) no_such "$k" ;;
        esac
    done
}

menu_recording() {
    screen "Recording"
    echo
    if [ -d "$DEPLOY/recordings" ]; then
        info "Recordings so far: $(du -sh "$DEPLOY/recordings" 2>/dev/null | cut -f1 || true), in $DEPLOY/recordings"
        echo
    fi
    ask_recording
}

# The list is read in a part of its own, as reading it can fail.
load_plugin_list() {
    run_part save_plugin_list
    PLUGIN_LIST=$(cat "$GEN/plugin-list" 2>/dev/null || true); rm -f "$GEN/plugin-list"
}
save_plugin_list() { (umask 077; start_plugins); read_plugins; (umask 077; printf '%s\n' "$PLUGIN_LIST" > "$GEN/plugin-list"); }

menu_plugins() {
    local k names name on title version does text file problem n e
    while true; do
        screen "Plugins"
        load_plugin_list
        if [ "$PART" != 0 ]; then pause; return 0; fi
        names=()
        while IFS=$'\037' read -r _ name on title version does text file; do
            [ -n "$name" ] || continue
            names+=("$name"); item "${#names[@]}" "$title" "$on   $does"
        done <<< "$(plugin_records plugin)"
        while IFS=$'\037' read -r _ file problem; do
            [ -z "$file" ] || warn "$file is not used: $problem"
        done <<< "$(plugin_records bad)"
        if [ "${#names[@]}" = 0 ]; then info "None yet. Put a plugin's zip file in this folder, or choose A or E:"
        else echo; hint "Zip files in this folder are read by themselves, from the next call on:"; fi
        hint "$PLUGINS"
        echo
        item A "Add a plugin" "from a .zip file, or a folder"
        item E "Add an example" "guestbook, call log, virtual machine, modem"
        item B "Back"
        menu_key k
        case $k in
            a)  ask file "The .zip file or folder (Enter: go back)" ""
                if [ -n "$file" ]; then run_part add_plugin "$file"; pause; fi ;;
            e)  screen "Examples"; echo; n=()
                for e in "$PLUGINS"/examples/*/; do e=${e%/}; n+=("$e"); item "${#n[@]}" "${e##*/}" \
                    "$(sed -nE 's/^ *"description": "(.*)",?$/\1/p' "$e/plugin.json" 2>/dev/null)"; done
                echo; ask k "Which one (Enter: go back)" ""
                if [[ $k =~ ^[1-9][0-9]?$ ]] && [ "$k" -le "${#n[@]}" ]; then run_part add_plugin "${n[k - 1]}"; pause; fi ;;
            b|q) return 0 ;;
            *)  if [[ $k =~ ^[1-9][0-9]?$ ]] && [ "$k" -le "${#names[@]}" ]; then menu_plugin "${names[k - 1]}"; else no_such "$k"; fi ;;
        esac
    done
}

menu_plugin() {
    local name=$1 k keys pages on title version does text key kind label value choices page
    while true; do
        IFS=$'\037' read -r _ _ on title version does text _ <<< "$(plugin_records plugin "$name")"
        [ -n "$title" ] || return 0
        screen "${title:0:33}"
        echo
        if [ -n "$text" ]; then info "${text:0:66}"; echo; fi
        item O "On or off" "$on"
        keys=(); pages=()
        while IFS=$'\037' read -r _ _ key kind label value choices; do
            [ -n "$key" ] || continue
            keys+=("$key")
            if [ "$kind" = secret ] && [ -n "$value" ]; then value="(hidden)"; fi
            if [ "$kind" = yesno ]; then value=$(yesno "$value"); fi
            printf '   %s[%s]%s %s: %s%s%s\n' "$C_C$C_B" "${#keys[@]}" "$C_0" "$label" "$C_D" "${value:0:40}" "$C_0"
        done <<< "$(plugin_records setting "$name")"
        while IFS=$'\037' read -r _ _ page label; do
            [ -n "$page" ] || continue
            pages+=("$page"); item "$((${#keys[@]} + ${#pages[@]}))" "$label"
        done <<< "$(plugin_records page "$name")"
        echo
        item R "Remove it"
        item B "Back"
        menu_key k
        case $k in
            o)  run_part plugin_switch "$name" "$([ "$on" = on ] && echo off || echo on)" ;;
            r)  run_part remove_plugin "$name"; pause ;;
            b|q) return 0 ;;
            *)  if ! [[ $k =~ ^[1-9][0-9]?$ ]] || [ "$k" -gt $((${#keys[@]} + ${#pages[@]})) ]; then no_such "$k"; continue; fi
                if [ "$k" -le "${#keys[@]}" ]; then run_part set_plugin "$name" "${keys[k - 1]}"
                else screen "${title:0:33}"; run_part plugin_tool TTY page "$name" "${pages[k - 1 - ${#keys[@]}]}"; fi
                pause ;;
        esac
        load_plugin_list
    done
}

menu_control() {
    local k
    while true; do
        screen "Server Control"
        printf '\n   Server  %s\n\n' "$(server_state)"
        item 1 "Restart" "also starts it when it is stopped"
        item 2 "Stop" "no calls are answered"
        if [ -z "${V90_SETUP_CMD:-}" ]; then item 3 "Update" "to the newest version"; fi
        if can_autoupdate; then item 4 "Automatic updates" "$(onoff "${AUTO_UPDATE:-n}")"; fi
        item 5 "Rebuild" "build it again and start it"
        item 6 "All the questions" "go through the whole setup again"
        item 7 "Uninstall" "the settings stay"
        item B "Back"
        menu_key k
        case $k in
            1)  run_part menu_restart; pause ;;
            2)  run_part menu_stop; pause ;;
            3)  if [ -n "${V90_SETUP_CMD:-}" ]; then no_such "$k"; continue; fi
                if changed; then NOTE="Apply or undo your changes first."; continue; fi
                run_part cmd_update; pause
                # The new version has a menu of its own.
                exec bash "$ROOT/setup.sh" ;;
            4)  if ! can_autoupdate; then no_such "$k"; continue; fi
                run_part cmd_autoupdate "$([ "${AUTO_UPDATE:-n}" = y ] && echo off || echo on)"; pause
                AUTO_UPDATE=$(load_settings; echo "$AUTO_UPDATE") ;;
            5)  if changed; then NOTE="Apply or undo your changes first."; continue; fi
                run_part menu_build; pause ;;
            6)  screen "All the questions"
                info "Enter keeps each answer. Nothing changes until you apply it."
                k=${AUTO_UPDATE:-n}
                questions
                if [ "${AUTO_UPDATE:-n}" != "$k" ]; then
                    run_part cmd_autoupdate "$([ "$AUTO_UPDATE" = y ] && echo on || echo off)"; pause; fi
                NOTE="Done. A in the main menu applies what you changed."
                return 0 ;;
            7)  run_part cmd_uninstall
                if ! "${DOCKER[@]}" container inspect v90modem-asterisk >/dev/null 2>&1; then exit 0; fi
                pause ;;
            b|q) return 0 ;;
            *) no_such "$k" ;;
        esac
    done
}
menu_restart() { may_end_calls || { info "Nothing changed."; return 0; }; cmd_restart; }
menu_stop() { may_end_calls || { info "Nothing changed."; return 0; }; cmd_stop; }

usage() {
    bold "V.90 modem server: setup and control"
    echo
    local f='  %-36s %s\n'
    printf "$f" "$CMD" "set up; after that, a menu to change things" \
        "$CMD status" "is it running? recent calls, how to connect" \
        "$CMD status --show-password" "the same, also showing the passwords" \
        "$CMD logs" "watch the server work (Ctrl-C stops watching)" \
        "$CMD user add NAME" "another PPP user, with a password of their own" \
        "$CMD user list" "the PPP users ($CMD user shows the rest)" \
        "$CMD plugin" "the plugins ($CMD plugin help shows the rest)" \
        "$CMD ppp lan|slirp" "callers on your local network, or hidden" \
        "$CMD apply" "use what you changed in settings.env" \
        "$CMD rebuild" "build it again and start it" \
        "$CMD update" "update to the newest version now" \
        "$CMD autoupdate on|off" "update by itself every night, or not" \
        "$CMD restart" "restart it (also after editing its config files)" \
        "$CMD stop" "stop answering calls (restart starts it again)" \
        "$CMD uninstall" "remove its containers and images (settings stay)" \
        "$CMD help" "this list"
    echo
    info "Your answers are saved in deploy/generated/ (readable only by you)."
}

cmd_autoupdate() {
    need_setup; load_settings
    can_autoupdate || die "This copy cannot update by itself: it needs git, and systemd or cron."
    case ${1-} in on) AUTO_UPDATE=y ;; off) AUTO_UPDATE=n ;; *) die "Type: $CMD autoupdate on, or: $CMD autoupdate off" ;; esac
    sed -i '/^AUTO_UPDATE=/d' "$SETTINGS"; printf 'AUTO_UPDATE=%s\n' "$AUTO_UPDATE" >> "$SETTINGS"
    apply_autoupdate
    [ "$AUTO_UPDATE" = y ] || good "Automatic updates are off."
}

cmd_logs() {
    find_docker; need_setup
    info "Showing the server's messages as they happen. Ctrl-C stops watching"
    info "(the server keeps running)."
    echo
    trap - INT
    compose logs -f --tail 50 || true
}

cmd_restart() {
    find_docker; need_setup
    load_settings
    ! was_fax_only || die "This server was set up for faxes only, and this version is for modems only.
       The fax server is now: $FAX_URL"
    ! was_bbs || die "$BBS_GONE Run $CMD."
    (umask 077; start_users; start_plugins)     # or Docker makes the folders, as root
    compose up -d --force-recreate
    echo; good "Restarted. $CMD status shows how it is doing."
}

cmd_stop() {
    find_docker; need_setup
    compose stop
    echo; good "Stopped. No calls are answered until you run $CMD restart."
}

cmd_uninstall() {
    find_docker; need_setup
    info "This removes the server's containers and images (the built program)."
    info "Your settings stay in $DEPLOY, so setting it up again"
    info "later only needs $CMD."
    local yn; ask_yes yn "Remove the modem server's containers and images?" n
    if [ "$yn" = y ]; then
        compose down --rmi local
        rm -f "$GEN/built"
        AUTO_UPDATE=n; apply_autoupdate
        echo; good "Removed. To delete the saved settings too: rm -rf $GEN"
    else
        info "Nothing removed."
    fi
}

main() {
    case ${1-setup} in
        setup|"") cmd_setup ;;
        status) shift; cmd_status "$@" ;;
        update) shift; cmd_update "$@" ;;
        user) shift; cmd_user "$@" ;;
        plugin|plugins) shift; cmd_plugin "$@" ;;
        ppp) shift; cmd_ppp "$@" ;;
        apply) shift; cmd_apply "$@" ;;
        rebuild) shift; cmd_rebuild "$@" ;;
        finish-update) shift; finish_update "$@" ;;
        back-to-previous)
            find_docker; load_settings; derive_ports; write_configs
            [ "${2-y}" != y ] || compose up -d --force-recreate --no-build ;;
        autoupdate) shift; cmd_autoupdate "$@" ;;
        logs) shift; cmd_logs "$@" ;;
        restart) shift; cmd_restart "$@" ;;
        stop) shift; cmd_stop "$@" ;;
        uninstall) shift; cmd_uninstall "$@" ;;
        -h|--help|help) usage ;;
        *) die "Unknown command '$1'. These are the commands:
$(usage)" ;;
    esac
}

# On one line, as an update may replace this file while it runs.
main "$@"; exit
