#!/bin/bash
# Host pekos for several people on one Linux server (Ubuntu or Debian).
#
#   sudo ./peko-host.sh setup         prepare a new server
#   sudo peko-host invite <name>      a beta code that gives them a peko here
#   sudo peko-host add <name>         the same by hand, with them at hand
#   sudo peko-host code <name>        a one-time code that adds their phone
#   sudo peko-host list               who is here, and what they use
#   sudo peko-host stop <name>        stop a person's peko and keep their data
#   sudo peko-host start <name>       start it again
#   sudo peko-host update             move everyone to the newest Peko
#   sudo peko-host backup             back everyone up now
#   sudo peko-host remove <name>      delete a person and all their data, or
#                                     switch off a code nobody used
#
# Everyone gets an engine, a container and a disk of their own. A peko
# runs shell commands, so the container is what keeps people apart: it
# runs under gVisor, with limits, and reaches the internet but neither
# the server nor the other containers.
set -euo pipefail

# Settings for this server, such as PEKO_MEMORY_MB=768 on a small one.
# shellcheck disable=SC1091
if [ -f /etc/peko-host.env ]; then . /etc/peko-host.env; fi

ROOT="${PEKO_HOST_ROOT:-/srv/peko-host}"
IMAGE="${PEKO_IMAGE:-ghcr.io/peko-labs/peko:latest}"
DISK_MB="${PEKO_DISK_MB:-3072}"
MEMORY_MB="${PEKO_MEMORY_MB:-1536}"
CPUS="${PEKO_CPUS:-1}"
SWAP_MB="${PEKO_SWAP_MB:-4096}"

# The model a new peko starts with. Without PEKO_MODEL the key decides: see
# choose_model. The price is in US$ per million tokens, and the engine needs
# it to count a peko's spend.
MODEL="${PEKO_MODEL:-}"
PRICE="${PEKO_MODEL_PRICE:-}"
# The peko stops itself here and says so. The key's own limit, a little
# higher, is the one a shell command cannot get around.
BUDGET_USD="${PEKO_BUDGET_USD:-4.50}"
HELLO="${PEKO_HELLO:-Hello!}"
MAX_KEY_USD="${PEKO_MAX_KEY_USD:-20}"

# Who runs this server and the day the pekos on it stop: a person reads both
# in the app before they join. They have KEEP_DAYS after that to ask for a
# copy of their data. A code nobody used stops working after CODE_DAYS.
HOSTED_BY="${PEKO_HOSTED_BY:-}"
ENDS_ON="${PEKO_ENDS_ON:-}"
KEEP_DAYS="${PEKO_KEEP_DAYS:-30}"
CODE_DAYS="${PEKO_CODE_DAYS:-14}"
HUB="${PEKO_HUB_URL:-https://api.pekohub.ai}"

OPENROUTER="${PEKO_OPENROUTER_URL:-https://openrouter.ai/api/v1}"
ANTHROPIC="${PEKO_ANTHROPIC_URL:-https://api.anthropic.com}"
NETWORK=peko-host
BRIDGE=br-peko
PEKO_UID=10001

die() { echo "peko-host: $*" >&2; exit 1; }
say() { echo "==> $*"; }

need_root() { [ "$(id -u)" -eq 0 ] || die "run this as root (sudo)"; }
need_setup() { [ -f "$ROOT/resolv.conf" ] || die "run 'peko-host setup' first"; }

# A name becomes a container, a file and a folder: keep it plain.
check_name() {
    [[ "${1:-}" =~ ^[a-z][a-z0-9-]{0,30}$ ]] \
        || die "give a name of small letters, digits and dashes, starting with a letter"
}
exists() { [ -f "$ROOT/secrets/$1" ]; }
need_person() { check_name "${1:-}"; exists "$1" || die "nobody called '$1' here (see 'peko-host list')"; }
people() {
    local file
    for file in "$ROOT"/secrets/*; do
        if [ -f "$file" ]; then basename "$file"; fi
    done
}

# ── The server ──────────────────────────────────────────────────────

install_packages() {
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -q
    apt-get install -y -q ca-certificates curl gnupg jq iptables restic e2fsprogs unattended-upgrades
    command -v docker >/dev/null 2>&1 || curl -fsSL https://get.docker.com | sh

    if ! command -v runsc >/dev/null 2>&1; then
        curl -fsSL https://gvisor.dev/archive.key \
            | gpg --dearmor --yes -o /usr/share/keyrings/gvisor-archive-keyring.gpg
        echo "deb [arch=$(dpkg --print-architecture) signed-by=/usr/share/keyrings/gvisor-archive-keyring.gpg] https://storage.googleapis.com/gvisor/releases release main" \
            > /etc/apt/sources.list.d/gvisor.list
        apt-get update -q
        apt-get install -y -q runsc
    fi
    if ! docker info --format '{{json .Runtimes}}' | grep -q '"runsc"'; then
        runsc install
        systemctl restart docker
    fi
}

make_swap() {
    [ "$SWAP_MB" -gt 0 ] || return 0
    if swapon --show=NAME --noheadings | grep -q .; then return 0; fi
    fallocate -l "${SWAP_MB}M" /swapfile
    chmod 600 /swapfile
    mkswap /swapfile >/dev/null
    swapon /swapfile
    grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
}

make_network() {
    docker network inspect "$NETWORK" >/dev/null 2>&1 || docker network create \
        --opt com.docker.network.bridge.name="$BRIDGE" \
        --opt com.docker.network.bridge.enable_icc=false \
        "$NETWORK" >/dev/null

    # Docker's own resolver does not work under gVisor on such a network
    # (gvisor.dev/docs/user_guide/faq), so containers ask public ones.
    printf 'nameserver 1.1.1.1\nnameserver 8.8.8.8\n' > "$ROOT/resolv.conf"
    chmod 644 "$ROOT/resolv.conf"
}

# Run at each start of Docker, which rebuilds its rules.
firewall() {
    iptables -N PEKO-HOST 2>/dev/null || iptables -F PEKO-HOST
    # Private and special addresses: other containers, the server's own
    # network, and the address clouds answer with a server's secrets.
    local net
    for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 169.254.0.0/16 100.64.0.0/10 127.0.0.0/8; do
        iptables -A PEKO-HOST -d "$net" -j DROP
    done
    # No mail straight from a peko: one spammer would block the server.
    iptables -A PEKO-HOST -p tcp --dport 25 -j DROP
    iptables -A PEKO-HOST -j RETURN

    iptables -C DOCKER-USER -i "$BRIDGE" -j PEKO-HOST 2>/dev/null \
        || iptables -I DOCKER-USER -i "$BRIDGE" -j PEKO-HOST
    # Nothing in a container may open a connection to the server itself,
    # by any of its addresses.
    local tool
    for tool in iptables ip6tables; do
        "$tool" -C INPUT -i "$BRIDGE" -j DROP 2>/dev/null \
            || "$tool" -I INPUT -i "$BRIDGE" -j DROP
    done
}

install_units() {
    [ "$0" -ef /usr/local/sbin/peko-host ] || install -m 755 "$0" /usr/local/sbin/peko-host
    cat > /etc/systemd/system/peko-host-firewall.service <<'UNIT'
[Unit]
Description=Keep hosted pekos away from the server and each other
After=docker.service
Requires=docker.service
PartOf=docker.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/local/sbin/peko-host firewall

[Install]
WantedBy=docker.service
UNIT
    cat > /etc/systemd/system/peko-host-backup.service <<'UNIT'
[Unit]
Description=Back up hosted pekos
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/peko-host backup
UNIT
    cat > /etc/systemd/system/peko-host-backup.timer <<'UNIT'
[Unit]
Description=Back up hosted pekos every night

[Timer]
OnCalendar=*-*-* 18:00:00 UTC
RandomizedDelaySec=20m
Persistent=true

[Install]
WantedBy=timers.target
UNIT
    # Runs while there are codes to wait for, and at each start to see.
    cat > /etc/systemd/system/peko-host-codes.service <<'UNIT'
[Unit]
Description=Give a peko to whoever uses a beta code
After=docker.service network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/sbin/peko-host serve
Restart=on-failure
RestartSec=30

[Install]
WantedBy=multi-user.target
UNIT
    systemctl daemon-reload
    systemctl enable --now peko-host-firewall.service peko-host-backup.timer
    systemctl enable peko-host-codes.service
    systemctl restart peko-host-firewall.service
}

setup() {
    need_root
    command -v apt-get >/dev/null 2>&1 || die "this needs Ubuntu or Debian"
    mkdir -p "$ROOT"/{people,disks,secrets,invites,codes}
    chmod 711 "$ROOT" "$ROOT/people"
    chmod 700 "$ROOT/disks" "$ROOT/secrets" "$ROOT/invites" "$ROOT/codes"
    say "Installing Docker, gVisor and the backup tool"
    install_packages
    make_swap
    make_network
    install_units
    if [ ! -f "$ROOT/backup.env" ]; then
        cat > "$ROOT/backup.env" <<'ENV'
# Where backups go. Fill in all four and run: peko-host backup
# RESTIC_REPOSITORY for Cloudflare R2:
#   s3:https://<account id>.r2.cloudflarestorage.com/<bucket>
# RESTIC_PASSWORD encrypts the backups. Keep a copy somewhere else:
# without it nobody can read them.
RESTIC_REPOSITORY=
RESTIC_PASSWORD=
AWS_ACCESS_KEY_ID=
AWS_SECRET_ACCESS_KEY=
ENV
        chmod 600 "$ROOT/backup.env"
    fi
    say "Fetching Peko ($IMAGE)"
    docker pull -q "$IMAGE" >/dev/null
    say "Checking that gVisor runs, and that a container cannot reach the server"
    docker run --rm --runtime runsc --entrypoint true "$IMAGE" || die "gVisor does not run here"
    check_walls
    cat <<DONE

Ready. Next:
  1. Fill in $ROOT/backup.env, then run: peko-host backup
  2. Invite someone: peko-host invite <name>
     (first put PEKO_HOSTED_BY and PEKO_ENDS_ON in /etc/peko-host.env, and
     the token PekoHub's operator gave you in $ROOT/hub-token)
DONE
}

# From inside a container: the internet answers, the server does not.
check_walls() {
    local gateway
    gateway="$(docker network inspect "$NETWORK" --format '{{(index .IPAM.Config 0).Gateway}}')"
    in_net() {
        docker run --rm --runtime runsc --network "$NETWORK" \
            -v "$ROOT/resolv.conf:/etc/resolv.conf:ro" --entrypoint curl "$IMAGE" "$@"
    }
    in_net -sS -o /dev/null -m 15 https://api.pekohub.ai/v1/meta \
        || die "a container cannot reach PekoHub; check the server's network"
    # Exit 28 is a timeout: the packets were dropped. Anything else means
    # the server answered, if only to refuse.
    local code=0
    in_net -s -o /dev/null -m 5 "http://$gateway:22" || code=$?
    [ "$code" -eq 28 ] || die "a container can reach the server ($gateway); not safe to add anyone"
}

# ── One person ──────────────────────────────────────────────────────

# A disk of their own, so nobody can fill the server's. Its space is
# taken now: 'add' fails when the server has no room, not someone's peko.
make_disk() {
    local name="$1" disk="$ROOT/disks/$1.img" dir="$ROOT/people/$1"
    fallocate -l "${DISK_MB}M" "$disk"
    chmod 600 "$disk"
    mkfs.ext4 -q -m 0 "$disk"
    mkdir -p "$dir"
    # Unmounted, the folder is root's and empty: an engine started
    # without its disk stops instead of starting over as a new one.
    chmod 700 "$dir"
    echo "$disk $dir ext4 loop,nosuid,nodev,nofail,x-systemd.before=docker.service 0 2" >> /etc/fstab
    systemctl daemon-reload
    mount "$dir"
    mkdir -p "$dir/data" "$dir/home"
    chown "$PEKO_UID:$PEKO_UID" "$dir" "$dir/data" "$dir/home"
}

start_container() {
    local name="$1" dir="$ROOT/people/$1"
    mountpoint -q "$dir" || die "the disk of '$name' is not mounted (mount $dir)"
    # The image's health check starts a process in every container twice a
    # minute; Docker's restart policy already covers an engine that stops.
    docker run -d --name "peko-$name" --hostname "$name" \
        --runtime runsc --network "$NETWORK" \
        --restart unless-stopped --no-healthcheck \
        --memory "${MEMORY_MB}m" --memory-swap "$((MEMORY_MB * 2))m" \
        --cpus "$CPUS" --pids-limit 512 \
        --cap-drop ALL --security-opt no-new-privileges \
        --read-only --tmpfs /tmp:size=256m,mode=1777 \
        --log-opt max-size=5m --log-opt max-file=2 \
        -v "$dir/data:/data" -v "$dir/home:/home/peko" \
        -v "$ROOT/secrets/$name:/run/secrets/peko:ro" \
        -v "$ROOT/resolv.conf:/etc/resolv.conf:ro" \
        -e PEKO_MASTER_PASSPHRASE_FILE=/run/secrets/peko \
        "$IMAGE" >/dev/null
}

wait_for_engine() {
    local i
    for ((i = 0; i < 20; i++)); do
        # It succeeds without an engine too, so read what it says. Peko 0.20.0
        # and older never answer under gVisor: do not wait for them.
        if timeout 5 docker exec "peko-$1" peko engine status 2>/dev/null | grep -q '✅ Running'; then
            return 0
        fi
        sleep 1
    done
    docker logs --tail 20 "peko-$1" >&2 || true
    die "the engine of '$1' did not start"
}

# Whose key it is, and the model and price that go with it. Sets PROVIDER,
# MODEL, PRICE, WINDOW and IMAGES.
choose_model() {
    local small='{"input_per_million":0.10,"output_per_million":0.50,"cache_read_per_million":0.01,"cache_write_per_million":0.125}'
    PROVIDER=openrouter
    WINDOW=
    IMAGES=true
    if [[ "$1" == sk-ant-* ]]; then PROVIDER=anthropic; fi
    if [ -z "$MODEL" ]; then
        PRICE="${PRICE:-$small}"
        if [ "$PROVIDER" = anthropic ]; then
            MODEL=claude-haiku-5-5
            # It costs five times as much in a prompt of over 100,000 tokens.
            # The engine summarizes a conversation before it fills this.
            WINDOW=100000
        else
            MODEL=openai/gpt-6-luna
        fi
    elif is_free; then
        PRICE='{"input_per_million":0,"output_per_million":0}'
        IMAGES=false # most of them read only text
    fi
    [ -n "$PRICE" ] || die "say what $MODEL costs: PEKO_MODEL_PRICE in /etc/peko-host.env"
}
# OpenRouter's free models, for trying things out.
is_free() { [ "$PROVIDER" = openrouter ] && [[ "$MODEL" == *:free ]]; }

# A peko's shell can read its own key, so the limit its provider keeps is
# the real cap, and a key without one is refused.
check_key() {
    if [ "$PROVIDER" = anthropic ]; then
        # Anthropic keeps the limit on the key's workspace and does not tell
        # a key about it, so ask whoever is here.
        local typed
        echo "Anthropic limits spending per workspace, and this script cannot see the limit."
        echo "The key should be alone in a workspace with a monthly limit of \$$MAX_KEY_USD or less"
        echo "(platform.claude.com/spending/spend-limits)."
        read -rp "Is it? Type yes to go on: " typed
        [ "$typed" = yes ] || die "set the limit first, then try again"
        return 0
    fi
    # A key for a free model may have a limit that never starts over.
    local answer reset=monthly
    if is_free; then reset=; fi
    answer="$(printf 'header = "Authorization: Bearer %s"\n' "$1" \
        | curl -fsS -m 20 --config - "$OPENROUTER/key")" || die "OpenRouter does not accept that key"
    jq -e --argjson max "$MAX_KEY_USD" --arg reset "$reset" \
        '.data | .limit != null and .limit > 0 and .limit <= $max and ($reset == "" or .limit_reset == $reset)' \
        >/dev/null <<<"$answer" \
        || die "give the key a monthly limit of \$$MAX_KEY_USD or less on openrouter.ai, then try again"
}

# One short answer, so that a person does not find out that the key has no
# credit or may not use the model.
check_model() {
    local ask
    ask="$(jq -nc --arg model "$MODEL" '{model:$model,max_tokens:16,messages:[{role:"user",content:"Say hi"}]}')"
    if [ "$PROVIDER" = anthropic ]; then
        printf 'header = "x-api-key: %s"\n' "$1" \
            | curl -fsS -m 60 --config - -H 'Content-Type: application/json' \
                -H 'anthropic-version: 2023-06-01' --data "$ask" "$ANTHROPIC/v1/messages" \
            | jq -e '.type == "message"' >/dev/null \
            || die "$MODEL does not answer with that key; check its credit and its workspace on platform.claude.com"
        return 0
    fi
    printf 'header = "Authorization: Bearer %s"\n' "$1" \
        | curl -fsS -m 60 --config - -H 'Content-Type: application/json' \
            --data "$ask" "$OPENROUTER/chat/completions" | jq -e '.choices | length > 0' >/dev/null \
        || die "$MODEL does not answer with that key; check its credit and privacy settings on openrouter.ai"
}

# A container with an engine and a model in it, that belongs to nobody yet.
prepare() {
    local name="${1:-}" key="${MODEL_KEY:-}"
    if [ -z "$key" ]; then
        read -rsp "Anthropic or OpenRouter key for $name (it is not shown): " key
        echo
    fi
    [[ "$key" =~ ^[A-Za-z0-9_-]+$ ]] || die "that does not look like a key"
    choose_model "$key"
    check_key "$key"
    check_model "$key"

    say "Making a ${DISK_MB} MB disk and a container for $name"
    [ ! -e "$ROOT/disks/$name.img" ] || die "$ROOT/disks/$name.img is left from before; look at it first"
    # First, so that 'remove' can clean up whatever fails after it.
    (umask 077; head -c 32 /dev/urandom | base64 > "$ROOT/secrets/$name")
    chown "$PEKO_UID:$PEKO_UID" "$ROOT/secrets/$name"
    make_disk "$name"
    start_container "$name"
    wait_for_engine "$name"
    # Through the environment, so the key is in no process list here.
    # shellcheck disable=SC2016 # expanded in the container
    PEKO_KEY="$key" docker exec -e PEKO_KEY "peko-$name" sh -c \
        'provider="$1" model="$2" spec="$3"; shift 3
         exec peko model add --id main --provider "$provider" --model "$model" --spec "$spec" --key "$PEKO_KEY" "$@"' \
        sh "$PROVIDER" "$MODEL" "$(jq -nc --argjson p "$PRICE" --argjson images "$IMAGES" \
            '{image_input:$images,tool_support:"function_calling",streaming:true,thinking:"optional",json_mode:true,pricing:$p}')" \
        ${WINDOW:+--context-window "$WINDOW"} \
        || die "the model was not added. Clean up with: peko-host remove $name"
}

add() {
    need_root; need_setup
    local name="${1:-}"
    check_name "$name"
    if exists "$name"; then
        die "'$name' is already here. For a new phone code: peko-host code $name"
    fi
    prepare "$name"
    finish "$name"
}

# 'peko device list' succeeds signed out too; on_list says if it is.
signed_in() { [ "$(docker exec "peko-$1" peko --json device list | jq -r .on_list)" = true ]; }

# The person's peko, once: $2 is its handle and $3 the name people see.
create_peko() {
    [ "$(docker exec "peko-$1" peko list --json | jq length)" -eq 0 ] || return 0
    say "Creating the peko"
    docker exec "peko-$1" peko create "$2" --model main --yes --detach ${3:+--display-name "$3"}
}
peko_of() { docker exec "peko-$1" peko list --json | jq -r '.[0].name'; }
set_budget() {
    docker exec "peko-$1" peko quota set "$2" --cycle monthly --budget "$BUDGET_USD" >/dev/null
}

# The steps that need the person. Each is skipped once done, so this can
# run again after someone was too slow.
finish() {
    local name="$1"
    if ! signed_in "$name"; then
        say "Send $name the link below. They open it on their phone, signed in to PekoHub, and approve."
        docker exec "peko-$name" peko signin \
            || die "not signed in. Try again with: peko-host code $name"
    fi
    create_peko "$name" "$name"
    local peko
    peko="$(peko_of "$name")"
    set_budget "$name" "$peko"
    # The app lists conversations and cannot start the first one with a peko,
    # so start it here, as its owner. This also shows that the key works.
    if [ ! -f "$ROOT/people/$name/greeted" ]; then
        say "Saying hello, so the peko shows in $name's app"
        docker exec "peko-$name" peko send "$peko" "$HELLO" --wait \
            || die "the peko did not answer. Check the key and its credit, then: peko-host code $name"
        touch "$ROOT/people/$name/greeted"
    fi
    local shown
    shown="$(docker exec "peko-$name" peko --json device add)" || die "could not make a phone code"
    cat <<DONE

Phone code for $name:   $(jq -r .code <<<"$shown")
It works once, until $(jq -r .expires_at <<<"$shown").
In the Peko app they sign in, tap "Use a code instead" and type it.
Too late? Get another: peko-host code $name
DONE
}

code() { need_root; need_setup; need_person "${1:-}"; finish "$1"; }

# ── Beta codes ──────────────────────────────────────────────────────
#
# A code has 16 characters. PekoHub is told the first six, which stand for
# the container waiting here. The last ten never leave this server and the
# person's app: with them the two prove themselves to each other, so
# PekoHub alone cannot add a device to anyone's account.
#
# $ROOT/invites/<name> holds the code until the person's phone has joined;
# $ROOT/codes/<name> keeps the first six, to give the place up on PekoHub.

hub_ready() {
    [ -s "$ROOT/hub-token" ] || die "put the token PekoHub's operator gave you in $ROOT/hub-token first (chmod 600)"
}
# hub <method> <path> [json]: the answer, or a failure for any error.
hub() {
    local method="$1" path="$2" body=()
    if [ -n "${3:-}" ]; then body=(-H 'Content-Type: application/json' --data "$3"); fi
    printf 'header = "Authorization: Bearer %s"\n' "$(cat "$ROOT/hub-token")" \
        | curl -fsS -m 40 --config - -X "$method" ${body[@]+"${body[@]}"} "$HUB/v1/hosting$path"
}
# The website's page for invited people. The link never holds the code.
invite_page() { echo "${HUB/:\/\/api./://}/beta"; }
shown_code() { sed 's/..../&-/g; s/-$//' <<<"$1"; }
code_of() { cat "$ROOT/invites/$1"; }
# What the two sides prove themselves with (`peko device add --code`): the
# secret half, under a two-character label that PekoHub routes by.
join_code() { local code; code="$(code_of "$1")"; echo "${code:0:2}${code:6}"; }
invited() {
    local file
    for file in "$ROOT"/invites/*; do
        if [ -f "$file" ]; then basename "$file"; fi
    done
}

invite() {
    need_root; need_setup; hub_ready
    local name="${1:-}" code
    check_name "$name"
    [ -n "$HOSTED_BY" ] || die "say who runs this server: PEKO_HOSTED_BY in /etc/peko-host.env"
    [[ "$ENDS_ON" =~ ^20[0-9]{2}-[0-9]{2}-[0-9]{2}$ ]] \
        || die "say when the pilot ends: PEKO_ENDS_ON=YYYY-MM-DD in /etc/peko-host.env"
    [[ "$ENDS_ON" > "$(date -u +%F)" ]] || die "PEKO_ENDS_ON ($ENDS_ON) has passed"
    if [ ! -f "$ROOT/invites/$name" ]; then
        if exists "$name"; then
            die "'$name' is already here. For a new phone code: peko-host code $name"
        fi
        prepare "$name"
        code="$(head -c 4096 /dev/urandom | LC_ALL=C tr -dc '0-9A-HJKMNP-TV-Z' | cut -c1-16)"
        (umask 077; echo "$code" > "$ROOT/invites/$name"; echo "${code:0:6}" > "$ROOT/codes/$name")
    fi
    # Again for someone whose code ran out: the same code, for longer.
    code="$(code_of "$name")"
    hub PUT "/codes/${code:0:6}" "$(jq -nc --arg host "$HOSTED_BY" --arg ends "$ENDS_ON" \
        --argjson keep "$KEEP_DAYS" --arg until "$(date -u -d "+$CODE_DAYS days" +%FT%TZ)" \
        '{host:$host,endsOn:$ends,keepDays:$keep,expiresAt:$until}')" >/dev/null \
        || die "PekoHub did not take the code, or it has been used (see 'peko-host list')"
    systemctl start peko-host-codes.service
    cat <<DONE

Beta code for $name:   $(shown_code "$code")
Invite link:           $(invite_page)
The code works once, until $(date -u -d "+$CODE_DAYS days" +%F). Send both to $name only: whoever
types the code gets this peko. The link opens the place to type it in Peko
Chat; on a phone they sign in and tap "I have a beta code".
To switch it off: peko-host remove $name
DONE
}

# The rest of someone's setup, once they typed their code. Safe to run again.
welcome() {
    local name="$1" peko_name="$2" role="$3" token="$4" handle=peko
    # Signed in with what PekoHub gave for this person; it is not kept.
    if ! signed_in "$name"; then
        local with=()
        # Their own device is holding the code, and lets this one in.
        if [ "$role" = offer ]; then with=(--code "$(join_code "$name")"); fi
        PEKOHUB_API_KEY="$token" timeout 180 docker exec -e PEKOHUB_API_KEY "peko-$name" \
            peko --json signin --hub "$HUB" ${with[@]+"${with[@]}"} >/dev/null || return 1
        signed_in "$name" || return 1
    fi
    # A plain name is the handle too; any other is only shown.
    if [[ "$peko_name" =~ ^[A-Za-z][A-Za-z0-9_-]{0,29}[A-Za-z0-9]$ ]]; then
        handle="$(tr '[:upper:]' '[:lower:]' <<<"$peko_name")"
    fi
    create_peko "$name" "$handle" "$peko_name" >/dev/null || return 1
    handle="$(peko_of "$name")"
    set_budget "$name" "$handle" || return 1
    if [ "$role" = join ]; then offer "$name" || return 1; fi
    # The app lists conversations and cannot start the first one with a
    # peko, so start it here, as its owner. The answer comes while they join.
    if [ ! -f "$ROOT/people/$name/greeted" ]; then
        docker exec -d "peko-$name" peko send "$handle" "$HELLO" || return 1
        touch "$ROOT/people/$name/greeted"
    fi
}

# Hold the code so the person's phone can join: ten minutes, or longer
# each time this runs again.
offer() { docker exec "peko-$1" peko --json device add --code "$(join_code "$1")" >/dev/null; }
joined() { [ "$(docker exec "peko-$1" peko --json device list | jq '.devices | length')" -gt 1 ]; }

# What peko-host-codes.service runs: wait for codes to be used, until every
# invited person has joined.
serve() {
    need_root; need_setup; hub_ready
    local answer row code name role state
    while [ -n "$(invited)" ]; do
        if ! answer="$(hub GET /next)"; then sleep 15; continue; fi
        while read -r row; do
            [ -n "$row" ] || continue
            code="$(jq -r .code <<<"$row")"
            name="$(cd "$ROOT/invites" && grep -l "^$code" -- * | head -1)" || true
            state=failed
            if [ -n "$name" ]; then
                say "$name used their code"
                role="$(jq -r .role <<<"$row")"
                if welcome "$name" "$(jq -r .name <<<"$row")" "$role" "$(jq -r .token <<<"$row")"; then
                    state=ready
                fi
            fi
            say "${name:-$code}: $state"
            hub POST "/codes/$code/state" "{\"state\":\"$state\"}" >/dev/null || true
        done < <(jq -c '.next[]' <<<"$answer")
        for name in $(invited); do
            # Signed in means the code was used; then wait for the phone.
            signed_in "$name" 2>/dev/null || continue
            if joined "$name"; then
                say "$name has joined"
                rm -f "$ROOT/invites/$name"
            else
                offer "$name" || true
            fi
        done
    done
}

list() {
    need_root; need_setup
    printf '%-20s %-12s %-12s %-14s %s\n' NAME STATE MEMORY DISK 'BETA CODE'
    local name state memory codes='{"codes":[]}' code beta
    if [ -n "$(invited)" ]; then codes="$(hub GET /codes)" || codes='{"codes":[]}'; fi
    for name in $(people); do
        state="$(docker inspect -f '{{.State.Status}}' "peko-$name" 2>/dev/null || echo missing)"
        memory="$(docker stats --no-stream --format '{{.MemUsage}}' "peko-$name" 2>/dev/null | cut -d/ -f1 || true)"
        beta=-
        if [ -f "$ROOT/invites/$name" ]; then
            code="$(code_of "$name")"
            beta="$(jq -r --arg code "${code:0:6}" --arg now "$(date -u +%FT%TZ)" '
                (.codes[] | select(.code == $code)) // {status:"?"}
                | if .status == "waiting" then
                    (if .expiresAt < $now then "ran out " else "not used, until " end) + .expiresAt[:10]
                  elif .status == "used" then "being set up"
                  elif .status == "ready" then "used, no phone yet"
                  elif .status == "failed" then "setup failed"
                  else "not on PekoHub" end' <<<"$codes")"
        fi
        printf '%-20s %-12s %-12s %-14s %s\n' "$name" "$state" "${memory:--}" \
            "$(df -h --output=used,size "$ROOT/people/$name" | tail -1 | xargs)" "$beta"
    done
}

# Stopped, a peko keeps its data and does nothing, also after a restart of
# the server or an update.
stop() {
    need_root; need_setup; need_person "${1:-}"
    docker stop -t 60 "peko-$1" >/dev/null
    say "$1 is stopped. Their data stays until: peko-host remove $1"
}
start() {
    need_root; need_setup; need_person "${1:-}"
    docker rm -f "peko-$1" >/dev/null 2>&1 || true
    start_container "$1"
    wait_for_engine "$1"
    say "$1 runs again"
}

update() {
    need_root; need_setup
    docker pull -q "$IMAGE" >/dev/null
    local name
    for name in $(people); do
        if [ "$(docker inspect -f '{{.State.Status}}' "peko-$name" 2>/dev/null)" = exited ]; then
            say "$name is stopped; leaving it"
            continue
        fi
        say "Restarting $name on the new version"
        docker stop -t 60 "peko-$name" >/dev/null 2>&1 || true
        docker rm "peko-$name" >/dev/null 2>&1 || true
        start_container "$name"
        wait_for_engine "$name"
    done
}

backup() {
    need_root; need_setup
    set -a
    # shellcheck disable=SC1091
    . "$ROOT/backup.env"
    set +a
    [ -n "${RESTIC_REPOSITORY:-}" ] && [ -n "${RESTIC_PASSWORD:-}" ] \
        || die "fill in $ROOT/backup.env first; nobody is backed up yet"
    restic cat config >/dev/null 2>&1 || restic init
    # The engine writes each file whole or appends to it, so a copy taken
    # while it runs is as good as one after a power cut.
    restic backup --quiet "$ROOT/people" "$ROOT/secrets"
    restic forget --quiet --keep-daily 7 --keep-weekly 4 --prune
    say "Backed up"
}

remove() {
    need_root; need_setup; need_person "${1:-}"
    local name="$1" dir="$ROOT/people/$1" typed
    echo "This deletes $name's pekos, conversations and files from this server. It cannot be undone here."
    read -rp "Type $name to go on: " typed
    [ "$typed" = "$name" ] || die "nothing was deleted"
    # First, so that nobody uses the code of a container that is going away,
    # and whoever used it may use another.
    if [ -f "$ROOT/codes/$name" ]; then
        hub DELETE "/codes/$(cat "$ROOT/codes/$name")" >/dev/null \
            || say "PekoHub did not switch the code off, or it was off already"
        rm -f "$ROOT/codes/$name" "$ROOT/invites/$name"
    fi
    docker stop -t 60 "peko-$name" >/dev/null 2>&1 || true
    docker rm "peko-$name" >/dev/null 2>&1 || true
    if mountpoint -q "$dir"; then umount "$dir"; fi
    # Names have no characters that mean anything to sed.
    sed -i "\\#^$ROOT/disks/$name\\.img #d" /etc/fstab
    systemctl daemon-reload
    if [ -d "$dir" ]; then rmdir "$dir"; fi
    rm -f "$ROOT/disks/$name.img" "$ROOT/secrets/$name"
    cat <<DONE
$name is gone from this server. Still to do:
  - delete their key where you made it (openrouter.ai or platform.claude.com)
  - they remove this server from their devices in the Peko app
Backups keep their data for up to four weeks.
DONE
}

case "${1:-}" in
    setup|update|backup|list|firewall|serve) "$1" ;;
    add|invite|code|stop|start|remove) "$1" "${2:-}" ;;
    *) sed -n '2,15s/^# \{0,1\}//p' "$0"; exit 2 ;;
esac
