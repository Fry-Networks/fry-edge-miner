# Fry Edge Miner Native Multi-Instance Architecture (Zero VMs)

Fry Edge Miner (FEM) supports running multiple independent instances on a single
physical Linux, Docker, or Windows host **without virtual machines**. Each
instance gets:

- Isolated config, partner storage, logs, run/lock directory, and sidecar `HOME`/`APPDATA`/`XDG_*` trees (`instances/<id>/`).
- Isolated OS keychain / credential store namespace (`com.frynetworks.fem.<id>` vs single-instance `com.frynetworks.fem`).
- Persisted deterministic synthetic hardware/device identity (`machine_id`, `hardware_uuid`, `hostname`, `serial_number`, `telemetry_id`, locally-administered unicast MAC `02:xx:xx:xx:xx:xx`) decoupled from shared host identifiers.
- Distinct network identity (distinct MAC + distinct IP + source-bound outbound sockets via `reqwest::ClientBuilder::local_address` and Linux `SO_BINDTODEVICE`).
- Non-overlapping deterministic local IPC/HTTP/partner port allocations.
- **100% single-instance backwards compatibility**: omitting `--instance` / `FEM_INSTANCE_ID` preserves byte-identical paths, ports, keychain service name, single-instance desktop guard, container names, and JSON payloads.

---

## 1. CLI & Environment Reference (`fem-daemon` and `fry-edge-miner`)

| Flag | Environment Variable | Single-Instance Default | Multi-Instance Behavior |
|---|---|---|---|
| `--instance <id>` | `FEM_INSTANCE_ID` | unset (`None`) | Validated `[a-z0-9][a-z0-9_-]{0,31}`; isolates all dirs, lock, keychain, ports, identity |
| `--bind <ip:port>` | `FEM_BIND_ADDR` | `127.0.0.1:9191` | `<bind_ip>:<9191 + slot>` unless overridden |
| `--bind-ip <ip>` | `FEM_BIND_IP` | unset | Source-binds outbound `ApiClient` & partner probes (`local_address`) |
| `--bind-interface <if>` | `FEM_BIND_INTERFACE` | unset | Linux `SO_BINDTODEVICE` egress pinning |
| `--mac <mac>` | `FEM_MAC_ADDRESS` | unset | Validated unicast MAC (or generated LAA `02:...`) |
| `--external-ip <ip>` | `FEM_EXTERNAL_IP` | unset | Reported in `LeaseAction.external_ip` & VPN sidecar `PUBLIC_IP` |
| `--hostname <name>` | `FEM_HOSTNAME` | host `COMPUTERNAME`/`HOSTNAME` | Overrides synthetic hostname `fem-<id>-<6hex>` |
| — | `FEM_DOCKER_NETWORK` | unset | Passed to Docker partners (`pawns`, etc.) for `macvlan` attachment |

Inspect live instance isolation via `GET /api/instance` (and optional fields in `GET /health`).

---

## 2. Platform Deployment Modes (Zero VMs)

### 2.1 Linux Native (`ip netns` + `macvlan` + `systemd`)
Each instance runs in an isolated Linux network namespace (`fem-<id>`) with a
`macvlan` bridge sub-interface attached to the host's LAN NIC, carrying its own
locally-administered unicast MAC (`02:xx:...`) and distinct LAN IP (DHCP or static):

```bash
# Create & start two independent instances on eth0 (LAN macvlan)
sudo scripts/multi-instance/fem-multi-linux.sh create inst-1 \
  --mode macvlan --parent eth0 --ip 192.168.1.201/24 --gateway 192.168.1.1
sudo scripts/multi-instance/fem-multi-linux.sh create inst-2 \
  --mode macvlan --parent eth0 --ip 192.168.1.202/24 --gateway 192.168.1.1

sudo scripts/multi-instance/fem-multi-linux.sh start inst-1
sudo scripts/multi-instance/fem-multi-linux.sh start inst-2
sudo scripts/multi-instance/fem-multi-linux.sh verify inst-1 inst-2
```

For systemd-managed services, copy `packaging/systemd/fem-instance@.service` to
`/etc/systemd/system/`, configure `/etc/fry-edge-miner/instances/<id>.env`, and run:

```bash
sudo systemctl enable --now fem-instance@inst-1.service fem-instance@inst-2.service
```

For isolated CI/lab verification without touching the host's physical NIC, pass
`--mode veth-bridge` to attach namespaces to a dedicated private bridge (`fem-br0`).

### 2.2 Docker (`driver: macvlan` + optional Host Shim)
Use `docker/docker-compose.multi.yml` or generate an N-instance Compose stack:

```bash
scripts/multi-instance/fem-multi-docker.sh generate \
  --count 3 --parent eth0 --subnet 192.168.1.0/24 --gateway 192.168.1.1 --start-ip 192.168.1.201 \
  --output docker-compose.fem-multi.yml
docker compose -f docker-compose.fem-multi.yml up -d

# Optional: enable direct host <-> macvlan container communication on Linux
sudo scripts/multi-instance/fem-macvlan-host-shim.sh up \
  --parent eth0 --shim-ip 192.168.1.199/32 --pool 192.168.1.200/29
```

### 2.3 Windows Native (Hyper-V ManagementOS vNIC / Secondary IP / Docker-WSL2)
Requires zero VMs:

```powershell
# Preferred: Hyper-V ManagementOS virtual NIC per instance (distinct LAA MAC + IP)
.\scripts\multi-instance\fem-multi-windows.ps1 create -InstanceId inst-1 `
  -NetworkMode HyperV-vNIC -SwitchName FEM-External -ParentAdapter Ethernet `
  -IpAddress 192.168.1.201 -PrefixLength 24 -Gateway 192.168.1.1

# Fallback without Hyper-V: Secondary IP with -SkipAsSource $true + FEM_BIND_IP
.\scripts\multi-instance\fem-multi-windows.ps1 create -InstanceId inst-2 `
  -NetworkMode SecondaryIP -ParentAdapter Ethernet -IpAddress 192.168.1.202 -PrefixLength 24

# Launch isolated desktop/daemon instances
.\scripts\multi-instance\fem-multi-windows.ps1 start -InstanceId inst-1
.\scripts\multi-instance\fem-multi-windows.ps1 start -InstanceId inst-2
```

---

## 3. Bundled Partner Sidecar & `ZEUS00` `hardware_exe_api` Parity

| Partner | Data/Config Isolation | Port / Network Isolation | Identity / Process Isolation |
|---|---|---|---|
| `fryvpn` (`frynode`) | `<instance>/data/.../fryvpn/node-identity*` | `-api-port` (`18088+slot`), `-wg-port` (`51820+slot`), `WG_INTERFACE=wgf-<short>-<h4>` (<=15 chars), `PUBLIC_IP` | Per-instance Algorand & WireGuard keypair |
| `mysterium` (`sdk_client`) | `<instance>/data/.../mysterium` + isolated `HOME`/`XDG_*`/`APPDATA` | Instance netns / `FEM_BIND_IP` | Independent `mystnodes_user_token` per `miner_key` |
| `storj` (`storagenode`) | `<instance>/data/.../storj` + isolated `HOME`/`APPDATA` | `STORJ_DASHBOARD_PORT` (`24002+slot`) + `local_http_host()` | Skips global `killall`/`taskkill /IM` in multi-instance |
| `titan` (`titan-edge`) | `<instance>/data/.../titan/storage` via `TITAN_EDGE_STORAGE_PATH` | Instance netns / `FEM_BIND_IP` | Isolated `HOME`/`USERPROFILE` prevents `~/.titanedge` collision |
| `iagon` (`iag-cli`) | `<instance>/data/.../iagon/config.json` + isolated `HOME`/`XDG_*` | Instance netns / `FEM_BIND_IP` | Independent `node_token` per instance |
| `space_acres` | `<instance>/data/.../space_acres` + isolated `APPDATA`/`LOCALAPPDATA` | Instance netns / `FEM_BIND_IP` | Tracked child PID only (no cross-instance image adoption/kill) |
| `aem` (OlostepBrowser) | `<instance>/home/aem/.../Olostep-Browser/config.json` | Instance netns / `FEM_BIND_IP` | Tracked child PID only (no global `taskkill /IM`) |
| `diiisco` | `<instance>/data/.../diiisco` + volumes `diiisco_*_<id>` | `DIIISCO_PORT` (`18181+slot`), `COMPOSE_PROJECT_NAME=fem-diiisco-<id>` | Container `diiisco-node-<id>` + per-instance wallet |
| `pawns` | `<instance>/data/.../pawns/consent-log.jsonl` | `--network`, `--ip`, `--mac-address`, `--hostname` | Container `fem-pawns-<id>`, synthetic `device_id`/`device_name` |
| `sentinel` | `<instance>/data/.../sentinel` + volume `sentinel_config_<id>` | `SENTINEL_API_PORT` (`38729+slot`), `SENTINEL_WG_PORT` (`52820+slot`), source-bound `public_addr()` | Container `sentinel_dvpnx_node_<id>`, `COMPOSE_PROJECT_NAME=fem-sentinel-<id>` |

### `ZEUS00` `hardware_exe_api` Parity
- Every instance registers its own `(miner_key, install_id)` via `POST /installations/{miner_key}/installations/{install_id}`, receiving an independent per-device bearer token (`device_token`).
- `MultiInstanceHeartbeat` attaches `instance_id`, `machine_id`, `hardware_uuid`, `mac_address`, `serial_number`, `telemetry_id`, `bind_ip`, and synthetic `hostname` (all omitted in single-instance mode).
- `LeaseAction` reports the instance's `external_ip` (and outbound connections bind via `local_address`/`SO_BINDTODEVICE`), so `GET /installations/ip/{external_ip}/status` observes each instance independently under its own IP with zero cross-instance IP conflict.
