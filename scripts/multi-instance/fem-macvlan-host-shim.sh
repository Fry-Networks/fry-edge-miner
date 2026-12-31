#!/usr/bin/env bash
set -euo pipefail

# Optional Linux host-shim helper for Docker `macvlan` multi-instance setups.
#
# By Linux kernel design, a host cannot communicate directly with macvlan
# sub-interfaces attached to its own parent NIC. Creating a companion macvlan
# shim interface on the host with a reserved IP and narrow route to the container
# IP pool enables direct host <-> container HTTP/UI access without affecting any
# existing LAN routes.
#
# Usage:
#   sudo fem-macvlan-host-shim.sh up   --parent eth0 --shim-ip 192.168.1.199/32 --pool 192.168.1.200/29
#   sudo fem-macvlan-host-shim.sh down [--name fem-mv-shim]
#   fem-macvlan-host-shim.sh status    [--name fem-mv-shim]

SHIM_NAME="fem-mv-shim"

usage() {
  cat <<'EOF'
Usage:
  fem-macvlan-host-shim.sh up --parent <iface> --shim-ip <ip/32> --pool <container-cidr> [--name fem-mv-shim]
  fem-macvlan-host-shim.sh down [--name fem-mv-shim]
  fem-macvlan-host-shim.sh status [--name fem-mv-shim]
EOF
}

cmd="${1:-}"; shift || true
parent=""
shim_ip=""
pool=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --parent) parent="$2"; shift 2 ;;
    --shim-ip) shim_ip="$2"; shift 2 ;;
    --pool) pool="$2"; shift 2 ;;
    --name) SHIM_NAME="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "ERROR: unknown option '$1'" >&2; usage; exit 2 ;;
  esac
done

case "$cmd" in
  up)
    if [[ -z "$parent" || -z "$shim_ip" || -z "$pool" ]]; then
      echo "ERROR: --parent, --shim-ip, and --pool are required" >&2
      usage
      exit 2
    fi
    if ! ip link show "$SHIM_NAME" >/dev/null 2>&1; then
      ip link add "$SHIM_NAME" link "$parent" type macvlan mode bridge
    fi
    ip addr replace "$shim_ip" dev "$SHIM_NAME"
    ip link set "$SHIM_NAME" up
    ip route replace "$pool" dev "$SHIM_NAME"
    echo "Host macvlan shim '$SHIM_NAME' UP (parent=$parent ip=$shim_ip route=$pool)"
    ;;
  down)
    if ip link show "$SHIM_NAME" >/dev/null 2>&1; then
      ip link set "$SHIM_NAME" down || true
      ip link delete "$SHIM_NAME"
      echo "Host macvlan shim '$SHIM_NAME' removed"
    else
      echo "Host macvlan shim '$SHIM_NAME' not present"
    fi
    ;;
  status)
    if ip link show "$SHIM_NAME" >/dev/null 2>&1; then
      ip addr show dev "$SHIM_NAME"
      ip route show dev "$SHIM_NAME"
    else
      echo "Host macvlan shim '$SHIM_NAME' not present"
    fi
    ;;
  *)
    usage
    exit 2
    ;;
esac
