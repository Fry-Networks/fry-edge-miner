// These match the Rust types from src-tauri/src/integrations/mod.rs and commands/

import type { IntegrationTier } from './integrationMeta'
import { reasonAwaitsUserSetup } from './setupRequired'

export interface IntegrationStatus {
  id: string
  display_name: string
  enabled: boolean
  health: HealthStatus
  lifecycle: LifecycleState
  version: string | null
  poc_contribution: number
  requires_docker?: boolean
  /**
   * Official partner vs community SDK build. Optional on the wire so a status
   * payload from an older backend still deserializes; the frontend falls back
   * to INTEGRATION_META for the tier in that case.
   */
  tier?: IntegrationTier
  /** Present when this machine cannot meet the integration's minimum specs. */
  unavailable_reason?: string | null
  /**
   * Why the last enable attempt failed, straight from the backend
   * (`last_integration_error`). Without this the toggle silently springs back
   * to off and the user is told nothing.
   */
  error?: string | null
}

export type DockerStatusKind = 'ready' | 'daemon_stopped' | 'not_installed' | 'virtualization_disabled'

export interface SystemStatus {
  docker: DockerStatusKind
  docker_message: string
  virtualization_supported: boolean
}

export interface DockerProgress {
  stage: string
  detail: string
  attempt: number
  total: number
}

// Rust enums with PascalCase rename serialize like this:
export type HealthStatus =
  | 'Healthy'
  | { Unhealthy: string }
  | 'Stopped'
  | 'Installing'
  | 'Starting'
  | 'Unknown'

export type LifecycleState =
  | 'Disabled'
  | 'Installing'
  | 'Starting'
  | 'Running'
  | 'Unhealthy'
  | 'Restarting'
  | 'Failed'
  | 'Stopping'
  | 'Updating'

export interface RewardSummary {
  active_count: number
  total_count: number
  proportion: number
  estimated_daily: number
  base_reward: number
  reward_amount: number
  reward_token_asa_id: string
  reward_token_name: string
  stake_token_asa_id: string
  stake_token_name: string
  stake_multiplier: number
  stake_label: string
  stake_tiers?: Record<string, { multiplier: number; label: string }>
  // Reward-model breakdown (see lib/rewardModel.ts). `partner_active` excludes
  // the required integrations, which pay through required_component and the
  // second-required boost instead. Optional here because the UI recomputes the
  // same numbers from the live integration list and only uses these to
  // cross-check the backend; a summary from an older build simply omits them.
  required_active?: number
  partner_active?: number
  community_active?: number
  required_component?: number
  boost?: number
  integration_multiplier?: number
  config_ready: boolean
  stake_data_ready: boolean
}

export interface PocSlot {
  slot_index: number
  data: boolean
  online: boolean
  mac_match: boolean
  pol: boolean
  poi: boolean
  poa: boolean
  tools_active: string[]
  tools_count: number
  multiplier: number
}

export interface DeviceInfo {
  miner_key: string | null
  wallet_address: string | null
  device_name: string | null
  registered: boolean
  /** BUG 10/RC4: optional so an older backend cannot break the UI. */
  registration_complete?: boolean
}

export interface FemConfig {
  miner_key: string | null
  wallet_address: string | null
  config_path?: string | null
  /** BUG 1/4: configured storage override; null/absent = the default location. */
  storage_dir?: string | null
  /** BUG 1/4: the root actually in use this session (differs until restart). */
  storage_dir_active?: string
  /** Scrubbed debug-log sink; off by default. */
  debug_logging_enabled?: boolean
  config_warning?: string | null
  integrations_enabled: Record<string, boolean>
  api_base_url: string
  start_on_boot?: boolean
  minimize_to_tray?: boolean
  auto_update?: boolean
  notifications?: boolean
}

export interface UpdateInfo {
  id: string
  name: string
  current_version: string | null
  latest_version: string | null
  available: boolean
  error?: string
  kind: 'app' | 'integration'
  download_url: string | null
  body: string | null
}

export interface RewardRow {
  date: string
  reward: number
  slots: number
  factor: number
  status: 'paid' | 'none'
}

export interface PocSlotUi {
  done: boolean
  pass: boolean | null
}

// Helper to extract health status display string
export function getHealthLabel(health: HealthStatus): string {
  if (typeof health === 'string') return health
  if ('Unhealthy' in health) return `Unhealthy: ${health.Unhealthy}`
  return 'Unknown'
}

export function isHealthy(health: HealthStatus): boolean {
  return health === 'Healthy'
}

// The reason string carried by an Unhealthy status, if any.
export function unhealthyReason(health: HealthStatus): string | null {
  if (typeof health !== 'string' && 'Unhealthy' in health) return health.Unhealthy
  return null
}

// Some partners report Unhealthy for a state that is really "waiting on a
// setup step only you can do" — Storj cannot come online until the operator
// creates a node auth token and completes node identity, which can take
// hours; Iagon and Sentinel have their own such steps. Presenting that as a
// red failure reads as a crash the user should report; it is a to-do item.
// Delegates to setupRequired.ts (B17 D2), which also mirrors the Rust
// supervisor's marker list so the two predicates cannot drift apart again.
export function awaitsUserSetup(health: HealthStatus): boolean {
  return reasonAwaitsUserSetup(unhealthyReason(health))
}

// B16 D4: an upstream (Titan scheduler) network condition, not a device
// fault — FEM cannot fix it by restarting anything, and the process itself
// stays alive and correctly classified elsewhere (see
// src-tauri/src/integrations/mod.rs's upstream_unreachable, T3-owned).
// Mirrors awaitsUserSetup's own prefix-match pattern, keyed off the
// existing titan.rs:270 message.
export function upstreamUnreachable(health: HealthStatus): boolean {
  return !!unhealthyReason(health)?.startsWith('Titan Network: cannot reach the Titan scheduler')
}

// The Sentinel node's own `sent1...` funding address, extracted from the
// "account not funded" health reason. The backend surfaces it (sentinel.rs
// node_address() guarantees the sent1 prefix) but only inside the Unhealthy
// message; this lets the UI show it as a prominent, copyable funding target.
// Returns null when the health status carries no such address.
export function sentinelFundingAddress(health: HealthStatus): string | null {
  const reason = unhealthyReason(health)
  return reason?.match(/sent1[0-9a-z]+/)?.[0] ?? null
}

// The minimum DVPN the backend asks for ("at least N DVPN"), taken from the
// same health reason so the Rust constant stays the single source. Null when
// the reason carries no figure.
export function sentinelFundingMinDvpn(health: HealthStatus): string | null {
  const reason = unhealthyReason(health)
  return reason?.match(/at least (\d+) DVPN/)?.[1] ?? null
}

// Fry dVPN node wallet Algorand address (58-char base32) extracted from
// registration (`health: { Unhealthy: ... }`) or running-node heartbeat
// shortfall notices (D-C4-2, delivered in `IntegrationStatus.error` while
// `health` stays `'Healthy'` so PoC reward scalars remain untouched).
function fryvpnFundingText(health: HealthStatus, error?: string | null): string | null {
  const healthReason = unhealthyReason(health)
  if (healthReason !== null) return healthReason
  return error && error.trim().length > 0 ? error : null
}

export function fryvpnFundingAddress(health: HealthStatus, error?: string | null): string | null {
  const reason = fryvpnFundingText(health, error)
  if (!reason || (!reason.includes('Fry dVPN') && !reason.includes('fryDVPN'))) {
    return null
  }
  return reason.match(/\bto ([A-Z2-7]{58})(?=[.,\s]|$)/)?.[1] ?? null
}

export function fryvpnFundingAmountAlgos(health: HealthStatus, error?: string | null): string | null {
  const reason = fryvpnFundingText(health, error)
  if (!reason || !fryvpnFundingAddress(health, error)) return null
  return reason.match(/\bsend ([0-9]+(?:\.[0-9]+)?) ALGO to [A-Z2-7]{58}/i)?.[1] ?? null
}

export function fryvpnAlgorandUri(health: HealthStatus, error?: string | null): string | null {
  const addr = fryvpnFundingAddress(health, error)
  if (!addr) return null
  const amountStr = fryvpnFundingAmountAlgos(health, error)
  if (!amountStr) return `algorand://${addr}`
  const [whole, frac = ''] = amountStr.split('.')
  const padded = (frac + '000000').slice(0, 6)
  const micro = Number(whole) * 1_000_000 + Number(padded)
  return Number.isFinite(micro) && micro > 0
    ? `algorand://${addr}?amount=${micro}`
    : `algorand://${addr}`
}

export function fryvpnFundingGuidance(health: HealthStatus, error?: string | null): string | null {
  const reason = fryvpnFundingText(health, error)
  if (!reason || !fryvpnFundingAddress(health, error)) return null
  if (reason.includes('next heartbeat')) {
    return (
      'Unfunded Algorand node wallets start at 0 ALGO until your first deposit ' +
      '(>= 0.100 ALGO minimum balance). Fry dVPN heartbeats use 0.001 ALGO every ~5 min ' +
      '(~0.288 ALGO/day); consider sending >= 0.100 ALGO (or a multi-day buffer) so it ' +
      "won't prompt again right away. Optional: Olostep alone earns the full base reward."
    )
  }
  return (
    'Unfunded Algorand node wallets start at 0 ALGO (explorers report "account not found" ' +
    'until your first deposit >= 0.100 ALGO minimum balance). After registration, heartbeats ' +
    'use 0.001 ALGO every ~5 min (~0.288 ALGO/day), so adding an extra buffer avoids a ' +
    'follow-up prompt. Optional: switch Fry dVPN off to skip; Olostep alone earns the full base reward.'
  )
}

/** Where the scrubbed debug logs go, and whether anything is going there. */
export interface DebugLogInfo {
  path: string
  enabled: boolean
}
