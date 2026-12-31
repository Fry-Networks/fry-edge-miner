/**
 * R23: Frontend multi-instance metadata, validation, and deterministic port
 * preview helpers mirroring `src-tauri/src/instance.rs`.
 */

export const DEFAULT_KEYCHAIN_SERVICE = 'com.frynetworks.fem'

const RESERVED_INSTANCE_IDS = new Set(['default', 'shared', 'global', 'system'])
const INSTANCE_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/
const PORT_SLOT_MODULUS = 500

export interface InstanceBadgeInfo {
  instance_id?: string | null
  bind_ip?: string | null
  mac_address?: string | null
  hostname?: string | null
}

export interface InstancePortsPreview {
  slot: number
  daemonHttpPort: number
  frynodeApiPort: number
  frynodeWgPort: number
  diiiscoPort: number
  storjDashboardPort: number
  sentinelApiPort: number
  sentinelWgPort: number
}

export function isValidInstanceId(raw: string): boolean {
  const trimmed = raw.trim()
  if (!trimmed || RESERVED_INSTANCE_IDS.has(trimmed)) {
    return false
  }
  return INSTANCE_ID_RE.test(trimmed)
}

export function isValidUnicastMac(raw: string): boolean {
  const trimmed = raw.trim()
  const sep = trimmed.includes(':') ? ':' : trimmed.includes('-') ? '-' : null
  if (!sep) return false
  const parts = trimmed.split(sep)
  if (parts.length !== 6) return false
  const bytes: number[] = []
  for (const part of parts) {
    if (!/^[0-9a-fA-F]{2}$/.test(part)) return false
    bytes.push(parseInt(part, 16))
  }
  if (bytes.every((b) => b === 0)) return false
  if (bytes.every((b) => b === 0xff)) return false
  // Unicast requires least-significant bit of first octet to be 0.
  return (bytes[0] & 0x01) === 0
}

export function keychainServiceForInstance(instanceId?: string | null): string {
  const trimmed = instanceId?.trim()
  return trimmed ? `${DEFAULT_KEYCHAIN_SERVICE}.${trimmed}` : DEFAULT_KEYCHAIN_SERVICE
}

export function formatInstanceBadge(info: InstanceBadgeInfo): string {
  const id = info.instance_id?.trim()
  if (!id) {
    return 'Single Instance'
  }
  const parts = [id]
  if (info.bind_ip?.trim()) parts.push(info.bind_ip.trim())
  if (info.mac_address?.trim()) parts.push(info.mac_address.trim())
  return parts.join(' · ')
}

function deterministicSlotFor(instanceId: string): number {
  const match = instanceId.match(/(\d+)$/)
  if (match) {
    const n = parseInt(match[1], 10)
    if (n >= 1 && n <= PORT_SLOT_MODULUS) {
      return n
    }
  }
  let hash = 2166136261
  for (let i = 0; i < instanceId.length; i++) {
    hash ^= instanceId.charCodeAt(i)
    hash = Math.imul(hash, 16777619)
  }
  return ((hash >>> 0) % PORT_SLOT_MODULUS) + 1
}

export function instancePortsPreview(instanceId?: string | null): InstancePortsPreview {
  const trimmed = instanceId?.trim()
  if (!trimmed) {
    return {
      slot: 0,
      daemonHttpPort: 9191,
      frynodeApiPort: 8088,
      frynodeWgPort: 51820,
      diiiscoPort: 8181,
      storjDashboardPort: 14002,
      sentinelApiPort: 37729,
      sentinelWgPort: 51820,
    }
  }
  const slot = deterministicSlotFor(trimmed)
  return {
    slot,
    daemonHttpPort: 9191 + slot,
    frynodeApiPort: 18088 + slot,
    frynodeWgPort: 51820 + slot,
    diiiscoPort: 18181 + slot,
    storjDashboardPort: 24002 + slot,
    sentinelApiPort: 38729 + slot,
    sentinelWgPort: 52820 + slot,
  }
}
