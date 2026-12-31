#!/usr/bin/env bash
set -euo pipefail

# Build native Linux Fry Edge Miner tarball (`fem-daemon` + `frynode` + Vite UI + systemd unit).
# Usage: packaging/linux/build-linux.sh [x86_64|aarch64|armv7] [path-to-fem-daemon-binary]

ARCH="${1:-$(uname -m)}"
PREBUILT_BIN="${2:-}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT_DIR="${ROOT_DIR}/dist/native"
STAGE_DIR="${OUT_DIR}/stage-${ARCH}"

case "${ARCH}" in
  x86_64|amd64)
    ARCH_NORM="x86_64"
    FRYNODE_SRC="${ROOT_DIR}/dist/frynode/frynode-linux-amd64"
    ;;
  aarch64|arm64)
    ARCH_NORM="aarch64"
    FRYNODE_SRC="${ROOT_DIR}/dist/frynode/frynode-linux-arm64"
    ;;
  armv7|armv7l|arm)
    ARCH_NORM="armv7"
    FRYNODE_SRC="${ROOT_DIR}/dist/frynode/frynode-linux-armv7"
    ;;
  *)
    echo "Unsupported architecture: ${ARCH}" >&2
    exit 1
    ;;
esac

if [[ ! -f "${FRYNODE_SRC}" ]]; then
  echo "Missing cross-compiled frynode binary: ${FRYNODE_SRC}" >&2
  exit 1
fi

if [[ ! -f "${ROOT_DIR}/dist/index.html" ]]; then
  (cd "${ROOT_DIR}" && npm ci && npm run build)
fi

if [[ -z "${PREBUILT_BIN}" ]]; then
  (cd "${ROOT_DIR}/src-tauri" && cargo build --release --no-default-features --features daemon --bin fem-daemon)
  TARGET_DIR="${CARGO_TARGET_DIR:-${ROOT_DIR}/src-tauri/target}"
  PREBUILT_BIN="${TARGET_DIR}/release/fem-daemon"
fi

if [[ ! -f "${PREBUILT_BIN}" ]]; then
  echo "Missing fem-daemon binary: ${PREBUILT_BIN}" >&2
  exit 1
fi

rm -rf "${STAGE_DIR}"
mkdir -p "${STAGE_DIR}/bin" "${STAGE_DIR}/ui" "${STAGE_DIR}/systemd"
cp -a "${PREBUILT_BIN}" "${STAGE_DIR}/bin/fem-daemon"
cp -a "${FRYNODE_SRC}" "${STAGE_DIR}/bin/frynode"
chmod 0755 "${STAGE_DIR}/bin/fem-daemon" "${STAGE_DIR}/bin/frynode"

# L3: Copy full Vite UI dist/ output (including public/ favicons/icons),
# excluding packaging artifact directories staged under dist/.
for item in "${ROOT_DIR}/dist"/*; do
  base="$(basename "${item}")"
  case "${base}" in
    frynode|native|docker) continue ;;
    *) cp -a "${item}" "${STAGE_DIR}/ui/" ;;
  esac
done

cp -a "${ROOT_DIR}/packaging/systemd/fry-edge-miner.service" "${STAGE_DIR}/systemd/"
cp -a "${ROOT_DIR}/packaging/systemd/fem-instance@.service" "${STAGE_DIR}/systemd/"
mkdir -p "${STAGE_DIR}/libexec"
cp -a "${ROOT_DIR}/scripts/multi-instance/fem-multi-linux.sh" "${STAGE_DIR}/libexec/"
cp -a "${ROOT_DIR}/scripts/multi-instance/fem-macvlan-host-shim.sh" "${STAGE_DIR}/libexec/"
chmod 0755 "${STAGE_DIR}/libexec/fem-multi-linux.sh" "${STAGE_DIR}/libexec/fem-macvlan-host-shim.sh"

TARBALL="${OUT_DIR}/fry-edge-miner-linux-${ARCH_NORM}.tar.gz"
tar -C "${STAGE_DIR}" -czf "${TARBALL}" .
rm -rf "${STAGE_DIR}"
sha256sum "${TARBALL}"
ls -lh "${TARBALL}"
