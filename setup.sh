#!/usr/bin/env bash
# All-in-one setup for the V.90 modem server: Asterisk (with the patched
# AudioSocket), the audio pacer, the modem answerer and (optionally) a fax
# answerer on the same number, in Docker.
#
#   ./setup.sh             ask everything (modems and faxes, faxes only, or modems
#                          only), write the configs, build and start; run again to
#                          change answers, or to rebuild and start with the same ones
#   ./setup.sh status      what is running, SIP registrations, recent calls and faxes
#                          (--show-password also shows the ATA and PPP passwords)
#   ./setup.sh logs        follow the logs (Ctrl-C to stop)
#   ./setup.sh restart     restart the stack (and apply edited config files)
#   ./setup.sh stop        stop the stack
#   ./setup.sh uninstall   stop and remove the containers and images
#
# Answers are saved in deploy/generated/settings.env (readable only by you),
# so running it again offers them as defaults.

set -euo pipefail
cd "$(dirname "$0")"
ROOT=$PWD
DEPLOY=$ROOT/deploy
GEN=$DEPLOY/generated
SETTINGS=$GEN/settings.env
UUID=00000000-0000-0000-0000-000000000090

bold() { printf '\033[1m%s\033[0m\n' "$*"; }
info() { printf '  %s\n' "$*"; }
warn() { printf '\033[33m! %s\033[0m\n' "$*"; }
die()  { printf '\033[31mError: %s\033[0m\n' "$*" >&2; exit 1; }

# ask VAR "Question" default
ask() {
    local var=$1 q=$2 def=${3-} ans
    if [ -n "$def" ]; then read -r -p "  $q [$def]: " ans || true; else read -r -p "  $q: " ans || true; fi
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
        read -r -p "  $q [$( [ "$def" = y ] && echo Y/n || echo y/N )]: " ans || true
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
section() { SECTION=$((SECTION + 1)); bold "$SECTION. $1"; }

# ask_password VAR "Question": one that must be given (blank keeps the saved one)
ask_password() {
    local var=$1 q=$2 cur=${!1-} ans
    while true; do
        if [ -n "$cur" ]; then read -r -s -p "  $q [Enter keeps the saved one]: " ans || true
        else read -r -s -p "  $q: " ans || true; fi
        echo
        if [ -n "$ans" ]; then printf -v "$var" '%s' "$ans"; return; fi
        [ -n "$cur" ] && return
        warn "The password is needed."
    done
}

# ask_secret VAR "Question" (blank keeps the saved one, or makes one up)
ask_secret() {
    local var=$1 q=$2 cur=${!1-} ans
    if [ -n "$cur" ]; then read -r -s -p "  $q [Enter keeps the saved one]: " ans || true
    else read -r -s -p "  $q [Enter makes one up]: " ans || true; fi
    echo
    if [ -n "$ans" ]; then printf -v "$var" '%s' "$ans"
    elif [ -z "$cur" ]; then printf -v "$var" '%s' "$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | cut -c1-16)"
    fi
}

valid_port() { [[ $1 =~ ^[0-9]+$ ]] && [ "$1" -ge 1024 ] && [ "$1" -le 65535 ]; }

port_busy() { # proto port
    # Ports our own running stack holds are not in anyone's way.
    [ -n "${OURS:-}" ] && return 1
    local flag; [ "$1" = udp ] && flag=-lun || flag=-ltn
    ss $flag 2>/dev/null | awk '{print $4}' | grep -qE "[:.]$2\$"
}

# The ports that follow from the three that are asked.
derive_ports() {
    RTP_END=$((RTP_START + 99)); ANSWERER_PORT=$((PACER_PORT + 1)); FAX_PORT=$((PACER_PORT + 2))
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
    if [ "$MODEM" = y ]; then
        port_busy tcp "$PACER_PORT" && { echo "TCP port $PACER_PORT is already in use."; return; }
        port_busy tcp "$ANSWERER_PORT" && { echo "TCP port $ANSWERER_PORT is already in use."; return; }
    fi
    if [ "$FAX" = y ]; then port_busy tcp "$FAX_PORT" && { echo "TCP port $FAX_PORT is already in use."; return; }; fi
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
    elif sudo docker info >/dev/null 2>&1; then DOCKER=(sudo docker)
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
    else die "Docker Compose is missing (install docker-compose-v2 or the compose plugin)."; fi
}

compose() {
    # A stack.env from before the line modes has no profiles: it was a modem stack.
    if [ -z "${COMPOSE_PROFILES+x}" ] && ! grep -q '^COMPOSE_PROFILES=' "$GEN/stack.env" 2>/dev/null; then
        COMPOSE_PROFILES=modem "${COMPOSE[@]}" -f "$DEPLOY/compose.yaml" --env-file "$GEN/stack.env" "$@"
    else
        "${COMPOSE[@]}" -f "$DEPLOY/compose.yaml" --env-file "$GEN/stack.env" "$@"
    fi
}

# LINE_MODE (both, fax or modem) -> MODEM and FAX, y or n.
line_flags() {
    case ${LINE_MODE:-both} in
        both) MODEM=y; FAX=y ;;
        fax) MODEM=n; FAX=y ;;
        *) MODEM=y; FAX=n ;;
    esac
}

need_setup() { [ -f "$GEN/stack.env" ] || die "Not set up yet. Run ./setup.sh first."; }

# --- the questions ----------------------------------------------------------

questions() {
    local lan_ip lan_net
    SECTION=0
    # setup.exe on Windows runs this in a container inside Docker Desktop's
    # VM, where the routes are the VM's: it passes the PC's own LAN address
    # and network in V90_LAN_IP and V90_LAN_NET instead.
    if [ -n "${V90_LAN_IP:-}" ]; then
        lan_ip=$V90_LAN_IP
        lan_net=${V90_LAN_NET:-}
    else
        lan_ip=$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<NF;i++) if($i=="src") print $(i+1)}' | head -1)
        lan_net=$(ip -4 -o addr show 2>/dev/null | awk -v ip="${lan_ip:-x}" '$4 ~ "^"ip"/" {print $4}' | head -1)
    fi
    if [ -n "$lan_net" ] && command -v python3 >/dev/null; then
        lan_net=$(python3 -c "import ipaddress,sys; print(ipaddress.ip_interface(sys.argv[1]).network)" "$lan_net")
    fi

    section "A local ATA line"
    info "An ATA on your network (such as a Linksys PAP2) with a modem or fax machine"
    info "plugged into its phone port, dialling this server directly."
    ask_yes USE_ATA "Do you want a local ATA line?" "${USE_ATA:-y}"
    if [ "$USE_ATA" = y ]; then
        info "The ATA's SIP account: you will type these into the ATA."
        ask_check ATA_USER "SIP username for the ATA" "${ATA_USER:-modem1}" '^[A-Za-z0-9_.-]{1,32}$' \
            "Use letters, digits, '.', '_' or '-' in the username."
        ATA_PASS_MADE=n
        [ -z "${ATA_PASS:-}" ] && ATA_PASS_MADE=y
        ask_secret ATA_PASS "SIP password for the ATA"
        ask_check MODEM_NUMBER "Number the modem or fax machine dials" "${MODEM_NUMBER:-5551000}" '^[0-9]{1,20}$' \
            "The number must be digits only."
    fi

    echo; section "This server"
    info "Found: ${lan_ip:-no address} on ${lan_net:-an unknown network}. Press Enter if that is right."
    ask_check LAN_IP "This server's address on your network" "${LAN_IP:-$lan_ip}" "$IPV4" \
        "Type an IPv4 address, such as 192.168.1.50."
    local net_q="Your local network"
    [ "$USE_ATA" = y ] && net_q="Your local network (devices allowed to register as an ATA)"
    ask_check LAN_NET "$net_q" "${LAN_NET:-${lan_net:-192.168.1.0/24}}" "$CIDR" \
        "Type a network with its size, such as 192.168.1.0/24."

    echo; section "What answers the calls"
    info "a) modems and faxes on one number (recommended): every call is answered as a"
    info "   modem call, and a fax (its calling tone or V.8 call menu) is switched to the"
    info "   fax answerer"
    info "b) faxes only: every call is a fax"
    info "c) modems only"
    local mode_def=a m
    case ${LINE_MODE:-} in
        fax) mode_def=b ;;
        modem) mode_def=c ;;
        both) mode_def=a ;;
        *) [ "${FAX:-y}" = n ] && mode_def=c ;;   # settings from before the line modes
    esac
    ask_choice m "Answer with a, b or c" "$mode_def" a b c
    case $m in a) LINE_MODE=both ;; b) LINE_MODE=fax ;; c) LINE_MODE=modem ;; esac
    line_flags

    echo; section "A SIP provider"
    info "A phone number people dial from anywhere, from a SIP provider."
    local trunk_def=${USE_TRUNK:-n}
    [ "$USE_ATA" = n ] && [ -z "${USE_TRUNK:-}" ] && trunk_def=y
    while true; do
        ask_yes USE_TRUNK "Use a SIP provider?" "$trunk_def"
        [ "$USE_ATA" = y ] || [ "$USE_TRUNK" = y ] && break
        warn "Calls need a way in: with no local ATA line, a SIP provider is needed."
        trunk_def=y
    done
    if [ "$USE_TRUNK" = y ]; then
        info "a) SignalWire   b) Callcentric   c) another provider"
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
                info "Some providers encrypt the call's audio (SRTP). If calls ring but never"
                info "answer, run setup again and change this."
                ask_yes TRUNK_SRTP "Does the provider encrypt the audio (SRTP)?" "${TRUNK_SRTP:-n}"
                ;;
        esac
        if private_ip "$LAN_IP"; then
            local pub_def=${PUBLIC_IP-}
            if [ -z "$pub_def" ]; then
                info "Looking up this network's public address..."
                pub_def=$(detect_public_ip || true)
            fi
            info "This server is behind a router, so the provider needs your public address."
            info "Type none if the router does not change addresses (rare)."
            ask_check PUBLIC_IP "Public internet address" "$pub_def" "$IPV4|$HOST|^none$" \
                "Type an IPv4 address such as 203.0.113.7, a host name, or none."
        else
            ask_check PUBLIC_IP "Public internet address (none if this server has its own)" "${PUBLIC_IP:-none}" "$IPV4|$HOST|^none$" \
                "Type an IPv4 address, a host name, or none."
        fi
        [ "$PUBLIC_IP" = none ] && PUBLIC_IP=""
        info "Every call the provider sends is answered here."
    else
        PUBLIC_IP=""
    fi

    echo; section "Ports"
    SIP_PORT=${SIP_PORT:-5060}; RTP_START=${RTP_START:-10000}; PACER_PORT=${PACER_PORT:-9310}
    derive_ports
    info "SIP $SIP_PORT (UDP), call audio $RTP_START-$RTP_END (UDP), internal $PACER_PORT-$FAX_PORT (TCP)."
    local problem keep
    problem=$(ports_problem || true)
    if [ -z "$problem" ]; then
        ask_yes keep "Use these ports?" y
    else
        warn "$problem"
        keep=n
    fi
    while [ "$keep" = n ]; do
        ask_check SIP_PORT "SIP port (UDP)" "$SIP_PORT" '^[0-9]+$' "Type a port number."
        ask_check RTP_START "First call audio port (UDP; 100 are used)" "$RTP_START" '^[0-9]+$' "Type a port number."
        ask_check PACER_PORT "First internal port (TCP; 3 are used)" "$PACER_PORT" '^[0-9]+$' "Type a port number."
        problem=$(ports_problem || true)
        if [ -z "$problem" ]; then keep=y; else warn "$problem"; fi
    done
    derive_ports

    if [ "$MODEM" = y ]; then
        echo; section "Modem modes"
        info "V.90, V.34, V.32bis, V.22bis, V.23, Bell 103, V.21 and HST are always on."
        X2=${X2:-y}; K56=${K56:-n}; PCM_UP=${PCM_UP:-y}; QC=${QC:-y}; V8BIS=${V8BIS:-n}
        onoff() { [ "$1" = y ] && echo on || echo off; }
        info "Now: x2 $(onoff "$X2"), K56flex $(onoff "$K56"), V.92 PCM upstream $(onoff "$PCM_UP"), Quick Connect $(onoff "$QC"), V.8bis $(onoff "$V8BIS")."
        local same=n
        [ "$X2$K56$PCM_UP$QC$V8BIS" = ynyyn ] && same=y
        [ "$same" = y ] && info "(These are the recommended settings.)"
        ask_yes keep "Keep these?" y
        if [ "$keep" = n ]; then
            ask_yes X2 "U.S. Robotics x2 (56k; needs a u-law line)" "$X2"
            info "K56flex is the other 56k: Rockwell and Lucent modems and their"
            info "compatibles. It is chosen by V.8bis, and is answered before x2."
            ask_yes K56 "K56flex (56k; experimental)" "$K56"
            pick_one_56k
            ask_yes PCM_UP "V.92 PCM upstream (faster uploads; experimental)" "$PCM_UP"
            ask_yes QC "V.92 Quick Connect (faster reconnects)" "$QC"
            info "V.8bis is another way for modems to start a call. Callers connect without it;"
            info "turning it on is experimental and has not been tested on live calls."
            ask_yes V8BIS "V.8bis answering (experimental)" "$V8BIS"
        else
            pick_one_56k
        fi
    else
        X2=${X2:-y}; K56=${K56:-n}; PCM_UP=${PCM_UP:-y}; QC=${QC:-y}; V8BIS=${V8BIS:-n}
    fi

    if [ "$MODEM" = y ]; then
        echo; section "Dial-up login"
        info "Without a login, any caller's PPP connects straight away (blank username and"
        info "password in the dialer). With one, PPP asks for it and refuses any other."
        ask_yes PPP_LOGIN "Require a username and password for PPP?" "${PPP_LOGIN:-n}"
        if [ "$PPP_LOGIN" = y ]; then
            ask_check PPP_USER "PPP username" "${PPP_USER:-dialup}" '^[A-Za-z0-9_.@-]{1,64}$' \
                "Use letters, digits, '.', '_', '@' or '-' in the PPP username."
            while true; do
                ask_password PPP_PASSWORD "PPP password"
                [[ $PPP_PASSWORD =~ ^[^\'[:cntrl:]]{1,64}$ ]] && break
                warn "Use up to 64 characters, without ' or control characters."
                PPP_PASSWORD=
            done
        else
            PPP_USER=; PPP_PASSWORD=
        fi
    else
        PPP_LOGIN=${PPP_LOGIN:-n}
    fi

    if [ "$FAX" = y ]; then
        echo; section "Fax"
        info "The fax answerer takes V.34 (Super G3, up to 33600), V.17, V.29 and V.27 ter,"
        info "and saves each fax as a PDF."
        ask_check FAX_ID "Station name the fax sends to callers (up to 20 characters)" "${FAX_ID:-SoftFax}" '^[A-Za-z0-9 +._-]{1,20}$' \
            "Use up to 20 letters, digits, spaces or + . _ - in the station name."
    fi
}

summary() {
    echo; bold "Summary"
    info "Server address      $LAN_IP (local network $LAN_NET)"
    [ -n "$PUBLIC_IP" ] && info "Public address      $PUBLIC_IP"
    [ "$USE_ATA" = y ] && info "ATA account         $ATA_USER, modem dials $MODEM_NUMBER"
    [ "$USE_TRUNK" = y ] && info "SIP provider        $TRUNK_USER @ $TRUNK_HOST (register: $TRUNK_REGISTER, encrypted audio: $TRUNK_SRTP)"
    info "Ports               SIP $SIP_PORT/udp, RTP $RTP_START-$RTP_END/udp"
    if [ "$MODEM" = y ]; then info "Modes               x2 $X2, K56flex $K56, V.92 PCM upstream $PCM_UP, Quick Connect $QC, V.8bis $V8BIS"; fi
    if [ "$MODEM" = y ]; then
        if [ "$PPP_LOGIN" = y ]; then info "Dial-up login       username $PPP_USER (password set)"
        else info "Dial-up login       none (any caller connects)"; fi
    fi
    case $LINE_MODE in
        both) info "Answers             modems and faxes (a fax is switched to the fax answerer)" ;;
        fax) info "Answers             faxes only" ;;
        *) info "Answers             modems only" ;;
    esac
    if [ "$FAX" = y ]; then info "Fax station name    \"$FAX_ID\""; fi
}

# --- writing the configs ----------------------------------------------------

write_configs() {
    umask 077
    mkdir -p "$GEN" "$DEPLOY/logs"
    chmod 700 "$GEN"

    # Saved answers, for the next run.
    {
        for v in LAN_IP LAN_NET PUBLIC_IP USE_ATA ATA_USER ATA_PASS MODEM_NUMBER USE_TRUNK TRUNK_HOST \
                 TRUNK_USER TRUNK_AUTH_USER TRUNK_PASS TRUNK_REGISTER TRUNK_SRTP TRUNK_PROVIDER SIP_PORT RTP_START PACER_PORT X2 K56 PCM_UP QC V8BIS LINE_MODE FAX FAX_ID \
                 PPP_LOGIN PPP_USER PPP_PASSWORD; do
            printf '%s=%q\n' "$v" "${!v-}"
        done
    } > "$SETTINGS"

    {
        printf 'PACER_PORT=%s\nANSWERER_PORT=%s\nFAX_PORT=%s\n' "$PACER_PORT" "$ANSWERER_PORT" "$FAX_PORT"
        # Profiles: "modem" runs the pacer and the modem answerer, "fax" the
        # fax answerer. FAX_TARGET points the pacer at faxd for the switch.
        case $LINE_MODE in
            both) printf 'COMPOSE_PROFILES=modem,fax\nFAX_TARGET=127.0.0.1:%s\nFAX_ID=%s\n' "$FAX_PORT" "$FAX_ID" ;;
            fax) printf 'COMPOSE_PROFILES=fax\nFAX_TARGET=\nFAX_ID=%s\n' "$FAX_ID" ;;
            *) printf 'COMPOSE_PROFILES=modem\nFAX_TARGET=\n' ;;
        esac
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
# A fax's V.8 call menu is left unanswered and handed to the fax answerer.
V90_FAX_HANDOFF=$( [ "$LINE_MODE" = both ] && echo 1 || echo 0 )
EOF
    # The dial-up login, single-quoted so Compose takes it as it is.
    if [ "$MODEM" = y ] && [ "$PPP_LOGIN" = y ]; then
        printf "# PPP asks callers for this login (PAP).\nPPP_USER='%s'\nPPP_PASSWORD='%s'\n" "$PPP_USER" "$PPP_PASSWORD" >> "$GEN/answerer.env"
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
            cat <<EOF

; The ATA: u-law only, from your local network only.
[$ATA_USER-auth]
type=auth
auth_type=userpass
username=$ATA_USER
password=$ATA_PASS

[$ATA_USER]
type=aor
max_contacts=1
remove_existing=yes
qualify_frequency=30

[$ATA_USER]
type=endpoint
transport=transport-udp
context=from-ata
disallow=all
allow=ulaw
auth=$ATA_USER-auth
aors=$ATA_USER
direct_media=no
rtp_symmetric=yes
force_rport=yes
rewrite_contact=yes
ice_support=no
timers=no
deny=0.0.0.0/0.0.0.0
permit=$LAN_NET
EOF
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
        if [ "$LINE_MODE" = fax ]; then
            cat <<EOF

; Every call ends up here: a fax, answered by the fax answerer. Its
; AudioSocket UUID carries the call's id (UNIQUEID), which names its files.
[modem]
exten => s,1,Answer()
 same => n,Set(FAXSEQ=000000000000\${CUT(UNIQUEID,.,2)})
 same => n,AudioSocket(\${UNIQUEID:0:8}-\${UNIQUEID:8:2}00-0000-0000-\${FAXSEQ:-12},127.0.0.1:$FAX_PORT)
 same => n,Hangup()
EOF
        else
            cat <<EOF

; Every call ends up here: answered by the modem through the pacer, which
; switches a fax to the fax answerer when that is on.
[modem]
exten => s,1,Answer()
 same => n,AudioSocket($UUID,127.0.0.1:$PACER_PORT)
 same => n,Hangup()
EOF
        fi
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
    echo; bold "Checks"
    if "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "module show like app_audiosocket" 2>/dev/null | grep -q Running; then
        info "Asterisk is running with the patched AudioSocket."
    else warn "Asterisk or its AudioSocket module is not running (./setup.sh logs)."; ok=0; fi
    if [ "${MODEM:-y}" = y ]; then
        if "${DOCKER[@]}" exec v90modem-answerer sh -c "cat /proc/net/tcp" 2>/dev/null | awk '{print $2, $4}' \
            | grep -qi ":$(printf '%04X' "$ANSWERER_PORT") 0A"; then
            info "The modem answerer is listening."
        else warn "The modem answerer is not listening yet (./setup.sh logs)."; ok=0; fi
    fi
    if [ "${FAX:-n}" = y ]; then
        if "${DOCKER[@]}" exec v90modem-faxd sh -c "cat /proc/net/tcp" 2>/dev/null | awk '{print $2, $4}' \
            | grep -qi ":$(printf '%04X' "$FAX_PORT") 0A"; then
            info "The fax answerer is listening."
        else warn "The fax answerer is not listening yet (./setup.sh logs)."; ok=0; fi
    fi
    if [ "${USE_TRUNK:-n}" = y ] && [ "${TRUNK_REGISTER:-n}" = y ]; then
        local reg=""
        for _ in $(seq 1 10); do
            reg=$("${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "pjsip show registrations" 2>/dev/null | grep -E 'trunk-registration' || true)
            echo "$reg" | grep -q Registered && break
            sleep 2
        done
        if echo "$reg" | grep -q Registered; then info "Registered with the SIP provider."
        else warn "Not registered with the SIP provider yet: check its server, username and password."; ok=0; fi
    fi
    [ $ok = 1 ]
}

instructions() {
    echo; bold "Next steps"
    if [ "${USE_ATA:-n}" = y ]; then
        info "On the ATA's line settings:"
        info "  Proxy / SIP server:   $LAN_IP:$SIP_PORT"
        info "  User ID / username:   $ATA_USER"
        if [ "${ATA_PASS_MADE:-n}" = y ]; then
            info "  Password:             $ATA_PASS   (made up for you; write it down)"
        else
            info "  Password:             (the one you chose; ./setup.sh status --show-password shows it)"
        fi
        info "  Codec:                G.711 u-law only"
        info "  Silence suppression, echo cancellation, echo suppression: off"
        info "  Jitter buffer:        small and fixed"
        info "Then the modem or fax machine dials $MODEM_NUMBER (on a PAP2: *99$MODEM_NUMBER)."
    fi
    if [ "${USE_TRUNK:-n}" = y ]; then
        info "Callers dial your provider's number. Behind a router, forward UDP $SIP_PORT and"
        info "$RTP_START-$RTP_END to $LAN_IP, and turn off the router's SIP ALG."
    fi
    info "Open the same UDP ports in this machine's firewall if it has one."
    if [ "${MODEM:-y}" = y ]; then
        if [ "${PPP_LOGIN:-n}" = y ]; then info "Dial-up clients: username $PPP_USER and the PPP password you chose; set DNS to 10.0.2.3."
        else info "Dial-up clients: no username or password; set DNS to 10.0.2.3."; fi
    fi
    if [ "${FAX:-n}" = y ]; then
        info "Faxes are saved in $DEPLOY/fax/ as PDFs"
        info "(<call id>.pdf, with <call id>.txt saying how the call went)."
    fi
    info "./setup.sh status shows what is running; ./setup.sh logs follows the calls."
}

# --- commands ---------------------------------------------------------------

load_settings() {
    if [ -f "$SETTINGS" ]; then set -a; . "$SETTINGS"; set +a; fi
    # Answers that older versions of this script did not save.
    if [ -z "${TRUNK_SRTP:-}" ]; then   # SignalWire encrypts the audio
        case ${TRUNK_HOST:-} in *signalwire*) TRUNK_SRTP=y ;; *) TRUNK_SRTP=n ;; esac
    fi
    : "${PUBLIC_IP:=}" "${TRUNK_PROVIDER:=}" "${TRUNK_REGISTER:=y}"
    : "${X2:=y}" "${K56:=n}" "${PCM_UP:=y}" "${QC:=y}" "${V8BIS:=n}" "${FAX_ID:=SoftFax}"
    : "${PPP_LOGIN:=n}" "${PPP_USER:=}" "${PPP_PASSWORD:=}"
    if [ -z "${LINE_MODE:-}" ]; then   # settings from before the line modes
        if [ -f "$SETTINGS" ] && [ "${FAX:-n}" != y ]; then LINE_MODE=modem; else LINE_MODE=both; fi
    fi
    line_flags
}

cmd_setup() {
    bold "V.90 modem server setup"
    info "This builds and runs Asterisk, the audio pacer, the modem answerer and"
    info "(if you want faxes) the fax answerer in Docker."
    echo
    find_docker
    load_settings
    OURS=$("${DOCKER[@]}" ps -q --filter name=^v90modem-asterisk$ 2>/dev/null || true)

    local again=n
    if [ -f "$SETTINGS" ] && [ -n "${LAN_IP:-}" ] && [ -n "${LAN_NET:-}" ] && [ -n "${SIP_PORT:-}" ] \
        && [ -n "${RTP_START:-}" ] && [ -n "${PACER_PORT:-}" ] && [ -n "${USE_ATA:-}" ] && [ -n "${USE_TRUNK:-}" ]; then
        derive_ports
        bold "You have set this up before"
        summary
        echo
        info "a) keep these settings and rebuild and start (nothing is asked)"
        info "b) go through the questions (your answers are the defaults: Enter keeps each)"
        local k; ask_choice k "Answer with a or b" a a b
        [ "$k" = a ] && again=y
        echo
    fi
    if [ "$again" = n ]; then
        info "Press Enter to take the answer shown in [brackets]. Ctrl-C quits without"
        info "changing anything."
        echo
        questions
        summary
        echo
        local go; ask_yes go "Write the configuration and start?" y
        [ "$go" = y ] || { info "Nothing changed."; exit 0; }
    else
        local problem; problem=$(ports_problem || true)
        [ -z "$problem" ] || die "$problem Run ./setup.sh again and choose b to pick other ports."
    fi

    write_configs
    # Containers of a part now turned off (a profile no longer chosen) are
    # not removed by "up": take them away first.
    local off=()
    [ "$MODEM" = y ] || off+=(pacer answerer)
    [ "$FAX" = y ] || off+=(faxd)
    if [ ${#off[@]} -gt 0 ]; then COMPOSE_PROFILES=modem,fax compose rm -sf "${off[@]}" >/dev/null 2>&1 || true; fi
    echo; bold "Building (the first build takes several minutes)"
    compose build || die "The build failed: the messages above say why (often no internet, or a full disk).
       Your answers are saved: fix that and run ./setup.sh again, then choose a."
    echo; bold "Starting"
    compose up -d --force-recreate || die "The containers would not start (see above, or ./setup.sh logs)."
    wait_ready || warn "Asterisk is slow to start."
    sleep 3
    if check; then
        echo; bold "All set: the server is running."
    else
        echo; warn "Running, but something above needs a look. ./setup.sh logs shows the details."
    fi
    instructions
}

cmd_status() {
    find_docker; need_setup; load_settings
    bold "Containers"; compose ps
    echo; bold "SIP"
    "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "pjsip show contacts" 2>/dev/null | grep -E 'Contact:' || info "(no devices registered)"
    "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "pjsip show registrations" 2>/dev/null | grep -E 'Registered|Rejected|Unregistered|Failed' || true
    "${DOCKER[@]}" exec v90modem-asterisk asterisk -rx "core show channels count" 2>/dev/null | grep -i 'active call' || true
    echo; bold "Recent calls"
    if [ "${MODEM:-y}" = y ]; then "${DOCKER[@]}" logs --since 24h v90modem-answerer 2>&1 | grep -E 'DATA MODE|call summary' | tail -10 || true; fi
    if [ "${FAX:-n}" = y ]; then
        echo; bold "Recent faxes ($DEPLOY/fax)"
        "${DOCKER[@]}" logs --since 24h v90modem-faxd 2>&1 | grep -E 'ended after|closed after' | tail -10 || true
    fi
    if [ "${1-}" = --show-password ]; then
        echo
        if [ "${USE_ATA:-n}" = y ]; then info "ATA password: $ATA_PASS"; fi
        if [ "${MODEM:-y}" = y ] && [ "${PPP_LOGIN:-n}" = y ]; then info "PPP login:    $PPP_USER / $PPP_PASSWORD"; fi
        if [ "${USE_ATA:-n}" != y ] && [ "${PPP_LOGIN:-n}" != y ]; then info "(no passwords to show)"; fi
    fi
}

main() {
    case ${1-setup} in
        setup|"") cmd_setup ;;
        status) shift; cmd_status "$@" ;;
        logs) find_docker; need_setup; compose logs -f --tail 50 ;;
        restart) find_docker; need_setup; compose up -d --force-recreate ;;
        stop) find_docker; need_setup; compose stop ;;
        uninstall)
            find_docker; need_setup
            local yn; ask_yes yn "Stop and remove the modem server's containers and images (configs stay)?" n
            [ "$yn" = y ] && compose down --rmi local ;;
        -h|--help|help) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//' ;;
        *) die "Unknown command '$1' (try ./setup.sh help)." ;;
    esac
}

main "$@"
