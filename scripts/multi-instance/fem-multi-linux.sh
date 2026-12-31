#!/usr/bin/env bash
set -euo pipefail

# Native Linux multi-instance orchestrator for Fry Edge Miner (`fem-daemon`).
# Zero VMs required: isolates each instance in its own Linux network namespace
# (`ip netns`) with a dedicated `macvlan` (LAN bridge) or `veth-bridge` (lab/CI)
# interface carrying a unique locally-administered unicast MAC (`02:xx:...`) and
# distinct IP address, plus isolated state/config/data/log/keychain namespaces.
#
# Subcommands:
#   create <id> [options]     Create netns + macvlan/veth + persisted instance env
#   start  <id>               Start fem-daemon inside the instance's netns
#   stop   <id>               Stop fem-daemon for <id>
#   destroy <id>              Stop daemon, tear down netns/interfaces (keeps data unless --purge)
#   netns-up <id>             Idempotently ensure netns + NIC exist (used by systemd template)
#   netns-down <id>           Tear down netns + NIC (used by systemd template)
#   status [id]               Inspect netns IP/MAC, process PID, and /api/instance health
#   list                      List configured instances under STATE_ROOT
#   exec <id> -- <cmd...>     Execute a command inside instance <id>'s netns
#   verify <id1> <id2>        Verify two live instances have distinct MACs, IPs, and synthetic IDs

STATE_ROOT="${FEM_STATE_ROOT:-/var/lib/fry-edge-miner}"
FEM_DAEMON_BIN="${FEM_DAEMON_BIN:-$(command -v fem-daemon || echo /usr/local/bin/fem-daemon)}"
FEM_UI_DIR="${FEM_UI_DIR:-/usr/share/fry-edge-miner/ui}"
BRIDGE_NAME="${FEM_LAB_BRIDGE:-fem-br0}"
BRIDGE_CIDR="${FEM_LAB_BRIDGE_CIDR:-10.203.0.1/24}"

usage() {
  cat <<'EOF'
Usage:
  fem-multi-linux.sh create <id> [--mode macvlan|veth-bridge] [--parent <eth0>]
                                 [--ip <ip/cidr>|dhcp] [--gateway <gw>]
                                 [--mac <02:xx:...>] [--port <9191>]
                                 [--dns <1.1.1.1>] [--dry-run-poc]
                                 [--no-autostart-partners]
  fem-multi-linux.sh start <id>
  fem-multi-linux.sh stop <id>
  fem-multi-linux.sh destroy <id> [--purge]
  fem-multi-linux.sh netns-up <id>
  fem-multi-linux.sh netns-down <id>
  fem-multi-linux.sh status [id]
  fem-multi-linux.sh list
  fem-multi-linux.sh exec <id> -- <command...>
  fem-multi-linux.sh verify <id1> <id2>
EOF
}

validate_id() {
  local id="$1"
  if [[ ! "$id" =~ ^[a-z0-9][a-z0-9_-]{0,31}$ ]]; then
    echo "ERROR: invalid instance ID '$id' (must match ^[a-z0-9][a-z0-9_-]{0,31}$)" >&2
    exit 2
  fi
  case "$id" in
    default|shared|global|system)
      echo "ERROR: instance ID '$id' is reserved" >&2
      exit 2
      ;;
  esac
}

generate_laa_mac() {
  local id="$1"
  local digest
  digest="$(printf 'fry-edge-miner:v1:mac:%s' "$id" | sha256sum | awk '{print $1}')"
  printf '02:%s:%s:%s:%s:%s\n' \
    "${digest:0:2}" "${digest:2:2}" "${digest:4:2}" "${digest:6:2}" "${digest:8:2}"
}

validate_unicast_mac() {
  local mac="${1,,}"
  mac="${mac//-/:}"
  if [[ ! "$mac" =~ ^([0-9a-f]{2}:){5}[0-9a-f]{2}$ ]]; then
    echo "ERROR: invalid MAC address '$1'" >&2
    exit 2
  fi
  if [[ "$mac" == "00:00:00:00:00:00" || "$mac" == "ff:ff:ff:ff:ff:ff" ]]; then
    echo "ERROR: zero or broadcast MAC '$1' is invalid" >&2
    exit 2
  fi
  local first_octet="0x${mac:0:2}"
  if (( (first_octet & 1) != 0 )); then
    echo "ERROR: multicast MAC '$1' is invalid (first octet must be even)" >&2
    exit 2
  fi
  printf '%s\n' "$mac"
}

detect_default_iface() {
  ip route show default 2>/dev/null | awk '/default/ {print $5; exit}'
}

instance_dir() {
  printf '%s/instances/%s\n' "$STATE_ROOT" "$1"
}

env_file_for() {
  printf '%s/instance.env\n' "$(instance_dir "$1")"
}

netns_name_for() {
  printf 'fem-%s\n' "$1"
}

short_hash() {
  printf '%s' "$1" | sha256sum | awk '{print substr($1,1,6)}'
}

load_env() {
  local id="$1"
  local ef
  ef="$(env_file_for "$id")"
  if [[ -f "$ef" ]]; then
    # shellcheck disable=SC1090
    source "$ef"
  elif [[ -f "/etc/fry-edge-miner/instances/${id}.env" ]]; then
    # shellcheck disable=SC1090
    source "/etc/fry-edge-miner/instances/${id}.env"
  else
    echo "ERROR: instance '$id' not initialized (missing $ef)" >&2
    exit 1
  fi
}

ensure_netns_up() {
  local id="$1"
  load_env "$id"
  local ns
  ns="$(netns_name_for "$id")"
  local mode="${FEM_NET_MODE:-macvlan}"
  local mac="${FEM_MAC_ADDRESS:-$(generate_laa_mac "$id")}"
  local ip_cidr="${FEM_IP_CIDR:-dhcp}"
  local gw="${FEM_GATEWAY:-}"
  local dns="${FEM_DNS:-1.1.1.1}"
  local h
  h="$(short_hash "$id")"

  if ! ip netns list | awk '{print $1}' | grep -qx "$ns"; then
    ip netns add "$ns"
  fi
  ip -n "$ns" link set lo up

  if [[ "$mode" == "macvlan" ]]; then
    local parent="${FEM_PARENT_IFACE:-$(detect_default_iface)}"
    if [[ -z "$parent" ]]; then
      echo "ERROR: could not detect parent interface; pass --parent <iface>" >&2
      exit 1
    fi
    local mv="mv-${h}"
    if ! ip -n "$ns" link show eth0 >/dev/null 2>&1; then
      ip link del "$mv" 2>/dev/null || true
      ip link add "$mv" link "$parent" address "$mac" type macvlan mode bridge
      ip link set "$mv" netns "$ns"
      ip -n "$ns" link set "$mv" name eth0
    fi
    ip -n "$ns" link set eth0 address "$mac"
    ip -n "$ns" link set eth0 up
  elif [[ "$mode" == "veth-bridge" ]]; then
    if ! ip link show "$BRIDGE_NAME" >/dev/null 2>&1; then
      ip link add name "$BRIDGE_NAME" type bridge
      ip addr add "$BRIDGE_CIDR" dev "$BRIDGE_NAME" || true
      ip link set "$BRIDGE_NAME" up
    fi
    local vhost="vh-${h}"
    local vpeer="vp-${h}"
    if ! ip -n "$ns" link show eth0 >/dev/null 2>&1; then
      ip link del "$vhost" 2>/dev/null || true
      ip link add "$vhost" type veth peer name "$vpeer"
      ip link set "$vhost" master "$BRIDGE_NAME"
      ip link set "$vhost" up
      ip link set "$vpeer" netns "$ns"
      ip -n "$ns" link set "$vpeer" name eth0
    fi
    ip -n "$ns" link set eth0 address "$mac"
    ip -n "$ns" link set eth0 up
  else
    echo "ERROR: unknown FEM_NET_MODE '$mode' (expected macvlan or veth-bridge)" >&2
    exit 2
  fi

  if [[ "$ip_cidr" == "dhcp" ]]; then
    if command -v dhclient >/dev/null 2>&1; then
      ip netns exec "$ns" dhclient -1 eth0
    elif command -v udhcpc >/dev/null 2>&1; then
      ip netns exec "$ns" udhcpc -n -q -i eth0
    else
      echo "ERROR: DHCP requested but neither dhclient nor udhcpc is installed" >&2
      exit 1
    fi
  else
    ip -n "$ns" addr flush dev eth0 scope global || true
    ip -n "$ns" addr add "$ip_cidr" dev eth0
    if [[ -n "$gw" ]]; then
      ip -n "$ns" route replace default via "$gw" dev eth0
    fi
  fi

  mkdir -p "/etc/netns/${ns}"
  printf 'nameserver %s\n' "$dns" > "/etc/netns/${ns}/resolv.conf"
  echo "netns '$ns' ready: mode=$mode mac=$mac ip=$(ip -n "$ns" -4 -o addr show dev eth0 | awk '{print $4}' | head -n1)"
}

ensure_netns_down() {
  local id="$1"
  local ns
  ns="$(netns_name_for "$id")"
  local h
  h="$(short_hash "$id")"
  if ip netns list | awk '{print $1}' | grep -qx "$ns"; then
    ip netns delete "$ns" || true
  fi
  ip link del "mv-${h}" 2>/dev/null || true
  ip link del "vh-${h}" 2>/dev/null || true
  rm -rf "/etc/netns/${ns}" 2>/dev/null || true
}

cmd_create() {
  local id="${1:?missing instance id}"; shift
  validate_id "$id"

  local mode="macvlan"
  local parent=""
  local ip_cidr="dhcp"
  local gateway=""
  local mac=""
  local port="9191"
  local dns="1.1.1.1"
  local dry_run="0"
  local no_autostart="0"

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --mode) mode="$2"; shift 2 ;;
      --parent) parent="$2"; shift 2 ;;
      --ip) ip_cidr="$2"; shift 2 ;;
      --gateway) gateway="$2"; shift 2 ;;
      --mac) mac="$2"; shift 2 ;;
      --port) port="$2"; shift 2 ;;
      --dns) dns="$2"; shift 2 ;;
      --dry-run-poc) dry_run="1"; shift ;;
      --no-autostart-partners) no_autostart="1"; shift ;;
      *) echo "ERROR: unknown option '$1'" >&2; usage; exit 2 ;;
    esac
  done

  if [[ -z "$mac" ]]; then
    mac="$(generate_laa_mac "$id")"
  else
    mac="$(validate_unicast_mac "$mac")"
  fi

  local dir
  dir="$(instance_dir "$id")"
  mkdir -p "$dir/config" "$dir/data" "$dir/logs" "$dir/run" "$dir/home"
  chmod 0700 "$dir" "$dir/config"

  local bind_ip="${ip_cidr%%/*}"
  if [[ "$ip_cidr" == "dhcp" ]]; then
    bind_ip="0.0.0.0"
  fi

  local ef
  ef="$(env_file_for "$id")"
  cat > "$ef" <<EOF
FEM_INSTANCE_ID="${id}"
FEM_NET_MODE="${mode}"
FEM_PARENT_IFACE="${parent}"
FEM_IP_CIDR="${ip_cidr}"
FEM_GATEWAY="${gateway}"
FEM_DNS="${dns}"
FEM_MAC_ADDRESS="${mac}"
FEM_BIND_IP="${bind_ip}"
FEM_BIND_INTERFACE="eth0"
FEM_BIND_PORT="${port}"
FEM_BIND_ADDR="${bind_ip}:${port}"
FEM_CONFIG_DIR="${dir}/config"
FEM_DATA_DIR="${dir}/data"
FEM_UI_DIR="${FEM_UI_DIR}"
FEM_DRY_RUN_POC="${dry_run}"
FEM_NO_AUTOSTART_PARTNERS="${no_autostart}"
EOF
  chmod 0600 "$ef"
  ensure_netns_up "$id"
}

cmd_start() {
  local id="${1:?missing instance id}"
  validate_id "$id"
  load_env "$id"
  ensure_netns_up "$id"

  local dir ns pidfile logfile
  dir="$(instance_dir "$id")"
  ns="$(netns_name_for "$id")"
  pidfile="$dir/run/fem-daemon.pid"
  logfile="$dir/logs/fem-daemon.log"

  if [[ -f "$pidfile" ]] && kill -0 "$(cat "$pidfile")" 2>/dev/null; then
    echo "Instance '$id' already running (pid $(cat "$pidfile"))"
    return 0
  fi

  local ip_only
  ip_only="$(ip -n "$ns" -4 -o addr show dev eth0 | awk '{print $4}' | head -n1 | cut -d/ -f1)"
  local bind_addr="${ip_only}:${FEM_BIND_PORT:-9191}"

  local extra_args=()
  [[ "${FEM_DRY_RUN_POC:-0}" == "1" ]] && extra_args+=("--dry-run-poc")
  [[ "${FEM_NO_AUTOSTART_PARTNERS:-0}" == "1" ]] && extra_args+=("--no-autostart-partners")

  ip netns exec "$ns" env \
    FEM_INSTANCE_ID="$id" \
    FEM_BIND_IP="$ip_only" \
    FEM_BIND_INTERFACE="eth0" \
    FEM_MAC_ADDRESS="$FEM_MAC_ADDRESS" \
    FEM_EXTERNAL_IP="$ip_only" \
    FEM_CONFIG_DIR="$FEM_CONFIG_DIR" \
    FEM_DATA_DIR="$FEM_DATA_DIR" \
    FEM_UI_DIR="${FEM_UI_DIR:-/usr/share/fry-edge-miner/ui}" \
    RUST_LOG="${RUST_LOG:-info}" \
    "$FEM_DAEMON_BIN" \
      --instance "$id" \
      --bind "$bind_addr" \
      --bind-ip "$ip_only" \
      --bind-interface "eth0" \
      --mac "$FEM_MAC_ADDRESS" \
      --external-ip "$ip_only" \
      --config-dir "$FEM_CONFIG_DIR" \
      --data-dir "$FEM_DATA_DIR" \
      --ui-dir "${FEM_UI_DIR:-/usr/share/fry-edge-miner/ui}" \
      "${extra_args[@]}" \
      >>"$logfile" 2>&1 &
  local pid=$!
  echo "$pid" > "$pidfile"
  echo "Started FEM instance '$id' (pid=$pid netns=$ns bind=$bind_addr mac=$FEM_MAC_ADDRESS)"
}

cmd_stop() {
  local id="${1:?missing instance id}"
  validate_id "$id"
  local dir pidfile
  dir="$(instance_dir "$id")"
  pidfile="$dir/run/fem-daemon.pid"
  if [[ -f "$pidfile" ]]; then
    local pid
    pid="$(cat "$pidfile")"
    if kill -0 "$pid" 2>/dev/null; then
      kill -TERM "$pid" 2>/dev/null || true
      for _ in $(seq 1 20); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.25
      done
      kill -KILL "$pid" 2>/dev/null || true
    fi
    rm -f "$pidfile"
    echo "Stopped FEM instance '$id' (pid=$pid)"
  else
    echo "FEM instance '$id' is not running"
  fi
}

cmd_destroy() {
  local id="${1:?missing instance id}"; shift || true
  validate_id "$id"
  local purge="0"
  [[ "${1:-}" == "--purge" ]] && purge="1"
  cmd_stop "$id" || true
  ensure_netns_down "$id"
  if [[ "$purge" == "1" ]]; then
    rm -rf "$(instance_dir "$id")"
    echo "Destroyed and purged FEM instance '$id'"
  else
    echo "Destroyed netns for FEM instance '$id' (state preserved at $(instance_dir "$id"))"
  fi
}

cmd_status() {
  local id="${1:-}"
  if [[ -z "$id" ]]; then
    cmd_list
    return 0
  fi
  validate_id "$id"
  load_env "$id"
  local dir ns pidfile pid state mac ip_addr
  dir="$(instance_dir "$id")"
  ns="$(netns_name_for "$id")"
  pidfile="$dir/run/fem-daemon.pid"
  pid="-"
  state="stopped"
  if [[ -f "$pidfile" ]] && kill -0 "$(cat "$pidfile")" 2>/dev/null; then
    pid="$(cat "$pidfile")"
    state="running"
  fi
  mac="$(ip -n "$ns" link show dev eth0 2>/dev/null | awk '/link\/ether/ {print $2}' || echo "-")"
  ip_addr="$(ip -n "$ns" -4 -o addr show dev eth0 2>/dev/null | awk '{print $4}' | head -n1 || echo "-")"
  printf 'instance=%s state=%s pid=%s netns=%s ip=%s mac=%s\n' "$id" "$state" "$pid" "$ns" "$ip_addr" "$mac"
}

cmd_list() {
  local base="$STATE_ROOT/instances"
  if [[ ! -d "$base" ]]; then
    echo "No instances found under $base"
    return 0
  fi
  for d in "$base"/*; do
    [[ -d "$d" ]] || continue
    cmd_status "$(basename "$d")"
  done
}

cmd_verify() {
  local id1="${1:?missing id1}"
  local id2="${2:?missing id2}"
  validate_id "$id1"
  validate_id "$id2"
  load_env "$id1"; local p1="${FEM_BIND_PORT:-9191}"
  load_env "$id2"; local p2="${FEM_BIND_PORT:-9191}"

  local ns1 ns2 mac1 mac2 ip1 ip2 j1 j2
  ns1="$(netns_name_for "$id1")"
  ns2="$(netns_name_for "$id2")"
  mac1="$(ip -n "$ns1" link show dev eth0 | awk '/link\/ether/ {print $2}')"
  mac2="$(ip -n "$ns2" link show dev eth0 | awk '/link\/ether/ {print $2}')"
  ip1="$(ip -n "$ns1" -4 -o addr show dev eth0 | awk '{print $4}' | head -n1 | cut -d/ -f1)"
  ip2="$(ip -n "$ns2" -4 -o addr show dev eth0 | awk '{print $4}' | head -n1 | cut -d/ -f1)"

  [[ "$mac1" != "$mac2" ]] || { echo "FAIL: duplicate MAC $mac1" >&2; exit 1; }
  [[ "$ip1" != "$ip2" ]] || { echo "FAIL: duplicate IP $ip1" >&2; exit 1; }

  j1="$(ip netns exec "$ns1" curl -fsS "http://${ip1}:${p1}/api/instance")"
  j2="$(ip netns exec "$ns2" curl -fsS "http://${ip2}:${p2}/api/instance")"

  python3 - "$j1" "$j2" "$mac1" "$mac2" "$ip1" "$ip2" <<'PY'
import json, sys
i1, i2 = json.loads(sys.argv[1]), json.loads(sys.argv[2])
mac1, mac2, ip1, ip2 = sys.argv[3:7]
assert i1["instance_id"] != i2["instance_id"], "instance_id collision"
assert i1["machine_id"] != i2["machine_id"], "machine_id collision"
assert i1["hardware_uuid"] != i2["hardware_uuid"], "hardware_uuid collision"
assert i1["hostname"] != i2["hostname"], "hostname collision"
assert i1["keychain_service"] != i2["keychain_service"], "keychain_service collision"
assert i1["mac_address"] == mac1 and i2["mac_address"] == mac2 and mac1 != mac2, "MAC mismatch"
assert i1["bind_ip"] == ip1 and i2["bind_ip"] == ip2 and ip1 != ip2, "IP mismatch"
print(f"PASS: {i1['instance_id']} ({ip1}, {mac1}, {i1['hardware_uuid']}) != {i2['instance_id']} ({ip2}, {mac2}, {i2['hardware_uuid']})")
PY
}

main() {
  local cmd="${1:-}"
  shift || true
  case "$cmd" in
    create) cmd_create "$@" ;;
    start) cmd_start "$@" ;;
    stop) cmd_stop "$@" ;;
    destroy) cmd_destroy "$@" ;;
    netns-up) validate_id "$1"; ensure_netns_up "$1" ;;
    netns-down) validate_id "$1"; ensure_netns_down "$1" ;;
    status) cmd_status "$@" ;;
    list) cmd_list ;;
    exec)
      local id="${1:?missing instance id}"; shift
      validate_id "$id"
      [[ "${1:-}" == "--" ]] && shift
      exec ip netns exec "$(netns_name_for "$id")" "$@"
      ;;
    verify) cmd_verify "$@" ;;
    -h|--help|"") usage ;;
    *) echo "ERROR: unknown subcommand '$cmd'" >&2; usage; exit 2 ;;
  esac
}

main "$@"
