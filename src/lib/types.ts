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

export interface RewardToken {
  name: string
  asa_id: string
  amount: number
  /** Optional per-token daily estimate scaled by integration × stake multipliers. */
  estimated_daily?: number
}

export interface RewardSummary {
  active_count: number
  total_count: number
  proportion: number
  estimated_daily: number
  base_reward: number
  reward_amount: number
  reward_token_asa_id: string
  reward_token_name: string
  /** Optional multi-token breakdown for FRY 2.0 simultaneous mining (fNODE, fVPN, tFRY). */
  reward_tokens?: RewardToken[]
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

export interface InstanceInfo {
  multi_instance: boolean
  instance_id: string | null
  machine_id: string | null
  hardware_uuid: string | null
  hostname: string | null
  serial_number: string | null
  telemetry_id: string | null
  mac_address: string | null
  bind_ip: string | null
  bind_interface: string | null
  external_ip: string | null
  docker_network: string | null
  keychain_service: string
  config_dir: string
  data_dir: string
}

export interface DeviceInfo {
  miner_key: string | null
  wallet_address: string | null
  device_name: string | null
  registered: boolean
  /** BUG 10/RC4: optional so an older backend cannot break the UI. */
  registration_complete?: boolean
  /** R39: true when migration auto-generated a temporary unregistered FEM key. */
  key_auto_generated_unregistered?: boolean
  /** R40: sibling legacy keys detected on this PC during migration. */
  linked_legacy_keys?: string[]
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
  key_auto_generated_unregistered?: boolean
  linked_legacy_keys?: string[]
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
  rewardTokens?: RewardToken[]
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

/**
 * Strip surrounding whitespace and trailing sentence punctuation (`.`, `,`, `;`, `:`, `)`)
 * from an Algorand address so copying/scanning never passes a trailing period that
 * causes wallets/exchanges to reject the transfer with "not available address".
 */
export function sanitizeAlgorandAddress(raw: string | null | undefined): string | null {
  if (!raw) return null
  const cleaned = raw.trim().replace(/[.,;:)]+$/, '')
  return /^[A-Z2-7]{58}$/.test(cleaned) ? cleaned : null
}

export function fryvpnFundingAddress(health: HealthStatus, error?: string | null): string | null {
  const reason = fryvpnFundingText(health, error)
  if (!reason || (!reason.includes('Fry dVPN') && !reason.includes('fryDVPN'))) {
    return null
  }
  const matched = reason.match(/\bto ([A-Z2-7]{58})(?=[.,\s]|$)/)?.[1] ?? null
  return sanitizeAlgorandAddress(matched)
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

export interface FryvpnTopupPreset {
  readonly id: '0.5' | '1.0'
  readonly label: string
  readonly algo: string
  readonly microAlgos: number
  readonly runwayLabel: string
}

/**
 * Recommended multi-day ALGO top-up presets (Discord Bug #9) covering ~1.7–3.5
 * days of heartbeats (0.001 ALGO every ~5 min = ~0.288 ALGO/day) and staying
 * well above exchange/wallet dust transfer minimums.
 */
export const RECOMMENDED_TOPUP_PRESETS: readonly FryvpnTopupPreset[] = [
  { id: '0.5', label: '0.5 ALGO', algo: '0.5', microAlgos: 500_000, runwayLabel: '~1.7 days' },
  { id: '1.0', label: '1.0 ALGO', algo: '1.0', microAlgos: 1_000_000, runwayLabel: '~3.5 days' },
]

export function fryvpnRecommendedTopupUri(address: string, microAlgos: number): string | null {
  const clean = sanitizeAlgorandAddress(address)
  if (!clean) return null
  if (!Number.isFinite(microAlgos) || !Number.isInteger(microAlgos) || microAlgos <= 0) {
    return `algorand://${clean}`
  }
  return `algorand://${clean}?amount=${microAlgos}`
}

/** One Fry dVPN heartbeat costs the Algorand minimum fee (1000 µALGO). */
const FRYVPN_HEARTBEAT_FEE_MICRO_ALGOS = 1_000
/** frynode's default cadence is one heartbeat per 300 s = 288 a day (0.288 ALGO/day). */
const FRYVPN_HEARTBEATS_PER_DAY = 288
/** One day of heartbeats, in µALGO: the runway the registration top-up adds. */
const FRYVPN_ONE_DAY_RUNWAY_MICRO_ALGOS = FRYVPN_HEARTBEATS_PER_DAY * FRYVPN_HEARTBEAT_FEE_MICRO_ALGOS

type FryvpnNoticeKind = 'heartbeat' | 'registration'

function fryvpnNoticeKind(health: HealthStatus, error?: string | null): FryvpnNoticeKind | null {
  const reason = fryvpnFundingText(health, error)
  if (!reason || fryvpnFundingAddress(health, error) === null) return null
  if (reason.includes('next heartbeat')) return 'heartbeat'
  if (reason.includes('registration')) return 'registration'
  return null
}

function algosToMicro(amountStr: string): number {
  const [whole, frac = ''] = amountStr.split('.')
  return Number(whole) * 1_000_000 + Number((frac + '000000').slice(0, 6))
}

/**
 * Closeout T4-B4: the amount to prefill in the QR for a Fry dVPN funding notice.
 *
 * Both notices quote only the exact shortfall. After a heartbeat notice, sending
 * just that funds ONE heartbeat (one per ~5 min), so the notice returns within
 * minutes; and a sub-0.001 or 0.001 figure is below what many wallets and
 * exchanges will send. After a registration notice, sending exactly the card
 * amount leaves ~0.010 ALGO spendable once registered (REGISTRATION_MIN's own
 * margin and deregistration reserve) - about ten heartbeats, under an hour - which
 * is the "paid 0.312 ALGO, now they need ALGO again" report.
 *
 *  - heartbeat notice: the first recommended preset, never below the notice itself
 *    (an unfunded wallet is asked for more than the preset);
 *  - registration notice: the notice's own amount plus one day of heartbeats.
 *
 * The notice text and the pure `fryvpnAlgorandUri` default stay exactly as the
 * backend wrote them; this is only what the card pre-selects. null = no funding
 * notice, nothing to default.
 */
export function fryvpnDefaultTopupMicroAlgos(health: HealthStatus, error?: string | null): number | null {
  const kind = fryvpnNoticeKind(health, error)
  if (kind === null) return null
  const noticeStr = fryvpnFundingAmountAlgos(health, error)
  const parsed = noticeStr ? algosToMicro(noticeStr) : 0
  const noticeMicro = Number.isFinite(parsed) ? parsed : 0
  if (kind === 'heartbeat') return Math.max(RECOMMENDED_TOPUP_PRESETS[0].microAlgos, noticeMicro)
  return noticeMicro > 0 ? noticeMicro + FRYVPN_ONE_DAY_RUNWAY_MICRO_ALGOS : null
}

/**
 * Closeout T4-B4: tells the owner, next to a funding notice, what the quoted
 * minimum actually buys and what to send instead. Null when there is no notice.
 */
export function fryvpnTopupRecommendation(health: HealthStatus, error?: string | null): string | null {
  const kind = fryvpnNoticeKind(health, error)
  const micro = fryvpnDefaultTopupMicroAlgos(health, error)
  const noticeStr = fryvpnFundingAmountAlgos(health, error)
  if (kind === null || micro === null || !noticeStr) return null
  const send = (micro / 1_000_000).toFixed(3)
  if (kind === 'heartbeat') {
    const days = micro / FRYVPN_ONE_DAY_RUNWAY_MICRO_ALGOS
    return (
      `The ${noticeStr} ALGO above only funds one heartbeat (one every ~5 min), so this notice comes back ` +
      `within minutes. Recommended: send ${send} ALGO (~${days.toFixed(1)} days).`
    )
  }
  return (
    `The ${noticeStr} ALGO above covers registration plus only about an hour of heartbeats ` +
    `(one every ~5 min), so a new notice follows. Recommended: send ${send} ALGO (adds ~1 day).`
  )
}

export function fryvpnDustAndAddressHint(health: HealthStatus, error?: string | null): string | null {
  if (!fryvpnFundingAddress(health, error)) return null
  return (
    'Use the Copy button above for the bare 58-character address (no trailing period) so wallets do not say ' +
    '"not available address". Exchanges and wallets often reject 0.001 ALGO dust sends — pick 0.5 or 1.0 ALGO ' +
    '(~1.7–3.5 days of heartbeats) for a smooth top-up.'
  )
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

export interface ReportingStatusLike {
  registered: boolean
  last_tick_at?: string | null
  last_poc_ok_at?: string | null
  last_poc_error?: string | null
  consecutive_poc_failures: number
  lease_active: boolean
  lease_error?: string | null
  unregistered_key?: boolean
  unregistered_key_reason?: string | null
  key_auto_generated_unregistered?: boolean
}

export interface PocConnectivityBanner {
  severity: 'error' | 'warn'
  headline: string
  detail: string
  lastPocSuccessAt: string | null
  consecutivePocFailures: number
  lastPocError: string | null
  algodIssue: string | null
  unregisteredKey?: boolean
  remediation?: string | null
}

const ALGOD_CONNECTIVITY_RE =
  /algod unreachable|could not read this device's wallet balance|mainnet-api\.algonode\.cloud|mainnet-api\.4160\.nodely\.dev|lookup [^\s]+algonode[^\s]*: no such host|failed to lookup address information/i

/**
 * Discord Bug #7: inspect enabled integrations for Algorand RPC DNS or
 * connectivity failures (such as `lookup mainnet-api.algonode.cloud: no such host`).
 */
export function extractAlgodConnectivityIssue(
  integrations: ReadonlyArray<{ id: string; enabled: boolean; health: HealthStatus; error?: string | null }>,
): string | null {
  for (const intg of integrations) {
    if (!intg.enabled) continue
    const texts = [unhealthyReason(intg.health), intg.error ?? null].filter(
      (s): s is string => Boolean(s && s.trim().length > 0),
    )
    for (const txt of texts) {
      if (ALGOD_CONNECTIVITY_RE.test(txt)) {
        const hostMatch = txt.match(/mainnet-api\.[a-z0-9.-]+/i)?.[0]
        const hostNote = hostMatch ? ` (${hostMatch})` : ''
        return `Algorand RPC DNS/connectivity error${hostNote} — check DNS, firewall, or internet access while automatic fallback retries.`
      }
    }
  }
  return null
}

/**
 * Discord Bug #7: derive an actionable PoC / Algod connectivity banner so FEM
 * never looks 100% green/silent while PoC heartbeats are failing after retry.
 */
export function derivePocConnectivityBanner(
  reporting: ReportingStatusLike | null | undefined,
  algodIssue: string | null = null,
): PocConnectivityBanner | null {
  const registered = Boolean(reporting?.registered)
  const failures = reporting?.consecutive_poc_failures ?? 0
  const lastPocError = reporting?.last_poc_error ?? null
  const leaseFailed = registered && !reporting?.lease_active && Boolean(reporting?.lease_error)
  const lastPocSuccessAt = reporting?.last_poc_ok_at ?? null
  const isUnregisteredKey = Boolean(
    reporting?.unregistered_key || reporting?.key_auto_generated_unregistered,
  )

  if (isUnregisteredKey) {
    return {
      severity: 'error',
      headline: 'UNREGISTERED KEY — NOT EARNING / NOT LINKED TO DASHBOARD',
      detail:
        reporting?.unregistered_key_reason ||
        lastPocError ||
        'This FEM miner key is not registered on the Fry Networks backend (or was auto-generated during migration). Local PoC slots are not being accepted.',
      remediation:
        'Copy your migrated FEM- key from dashboard.frynetworks.com and enter it in Settings → Device Identity (Switch Miner Key) so this PC links and earns rewards.',
      unregisteredKey: true,
      lastPocSuccessAt,
      consecutivePocFailures: failures,
      lastPocError,
      algodIssue,
    }
  }

  if (registered && (failures >= 2 || leaseFailed)) {
    return {
      severity: 'error',
      headline: 'Cannot reach Fry server — dashboard will show Inactive until connectivity is restored',
      detail: lastPocError || reporting?.lease_error || 'PoC submission failed after retry.',
      lastPocSuccessAt,
      consecutivePocFailures: failures,
      lastPocError,
      algodIssue,
    }
  }

  if (registered && failures >= 1) {
    return {
      severity: 'warn',
      headline:
        'PoC submission failed after retry — retrying automatically; dashboard will show Inactive if connectivity is not restored',
      detail: lastPocError || 'PoC heartbeat request failed.',
      lastPocSuccessAt,
      consecutivePocFailures: failures,
      lastPocError,
      algodIssue,
    }
  }

  if (algodIssue) {
    return {
      severity: 'warn',
      headline: 'Algorand RPC connectivity degraded',
      detail: algodIssue,
      lastPocSuccessAt,
      consecutivePocFailures: failures,
      lastPocError,
      algodIssue,
    }
  }

  return null
}

/**
 * Combine base TopBar connectivity with live PoC heartbeat health so the header
 * badge never claims green "Connected" while heartbeats are failing.
 */
export function effectiveTopBarConnectivity(
  base: 'connected' | 'degraded' | 'disconnected',
  reporting: ReportingStatusLike | null | undefined,
): 'connected' | 'degraded' | 'disconnected' | 'unregistered' {
  if (reporting?.unregistered_key || reporting?.key_auto_generated_unregistered) {
    return 'unregistered'
  }
  if (base === 'disconnected') return 'disconnected'
  if (!reporting?.registered) return base
  const leaseFailed = !reporting.lease_active && Boolean(reporting.lease_error)
  if (reporting.consecutive_poc_failures >= 2 || leaseFailed) return 'disconnected'
  if (reporting.consecutive_poc_failures >= 1) return 'degraded'
  return base
}

/** Where the scrubbed debug logs go, and whether anything is going there. */
export interface DebugLogInfo {
  path: string
  enabled: boolean
}
