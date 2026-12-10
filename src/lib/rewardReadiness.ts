import type { RewardSummary } from './types'

const DASH = '—'

/** Canonical FRY 2.0 simultaneous reward tokens and Algorand ASA IDs. */
export const FRY2_SIMULTANEOUS_TOKENS = [
  { name: 'fNODE', asa_id: '2485202024' },
  { name: 'fVPN', asa_id: '2485198745' },
  { name: 'tFRY', asa_id: '2681521901' },
] as const

/**
 * Clamp any non-finite (`NaN`, `±Infinity`), negative, `-0`, or missing number
 * to `+0` so invalid or overflowed reward/multiplier values never leak into the UI.
 */
export function sanitizeNonNegative(value: number | null | undefined): number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0
}

/**
 * 1.25 -> "1.25", 1.0 -> "1.0", 3.0 -> "3.0", 1.5 -> "1.5". `toFixed(1)`
 * rounded a real 1.25x staking tier down to a displayed "1.3x" — the label no
 * longer matched the multiplier every estimate on the page actually used.
 * Format to 2 decimals (the same precision `estimated`/`baseReward` already
 * use below) and drop a trailing zero in the hundredths place, but never
 * below one decimal, so a whole-number tier still reads "1.0x"/"3.0x" rather
 * than "1x"/"3x".
 */
function formatMultiplier(value: number): string {
  const twoDp = sanitizeNonNegative(value).toFixed(2)
  return twoDp.endsWith('0') ? twoDp.slice(0, -1) : twoDp
}

/**
 * A summary is only "ready" once both cold-cache signals have resolved.
 * Before the first PoC-loop tick (60s interval, network round-trips first),
 * `get_reward_summary` already returns a non-null summary, but base_reward,
 * stake_multiplier, and reward_token_asa_id are placeholder defaults — not
 * real data. Every page must gate on this before showing those fields.
 */
export function isSummaryReady(summary: RewardSummary | null | undefined): boolean {
  return !!summary && summary.config_ready && summary.stake_data_ready
}

export interface RewardTokenDisplay {
  name: string
  asaId: string
  baseAmount: string
  estimatedDaily: string
  baseAmountNum: number
  estimatedDailyNum: number
}

export interface RewardDisplay {
  estimated: string
  rewardToken: string
  rewardAsa: string
  baseReward: string
  stakeMultiplierLabel: string
  stakeLabel: string
  tokens: RewardTokenDisplay[]
  isMultiToken: boolean
  estimatedSummary: string
  baseSummary: string
  tokenNamesSummary: string
  tokenAsaSummary: string
}

function effectiveMultiplier(summary: RewardSummary): number {
  const cleanStake = sanitizeNonNegative(summary.stake_multiplier)
  if (summary.integration_multiplier !== undefined) {
    return sanitizeNonNegative(sanitizeNonNegative(summary.integration_multiplier) * cleanStake)
  }
  const cleanBase = sanitizeNonNegative(summary.base_reward)
  const cleanEst = sanitizeNonNegative(summary.estimated_daily)
  if (cleanBase > 0) {
    return sanitizeNonNegative(cleanEst / cleanBase)
  }
  const integ =
    summary.required_component !== undefined || summary.boost !== undefined
      ? sanitizeNonNegative(summary.required_component) + sanitizeNonNegative(summary.boost)
      : sanitizeNonNegative(summary.proportion)
  return sanitizeNonNegative(sanitizeNonNegative(integ) * cleanStake)
}

/**
 * Normalize either a multi-token `reward_tokens` array (FRY 2.0 simultaneous
 * fNODE / fVPN / tFRY mining) or backward-compatible scalar reward fields into
 * a per-token display list. Returns `[]` while the summary is cold/not ready.
 */
export function resolveRewardTokens(summary: RewardSummary | null | undefined): RewardTokenDisplay[] {
  if (!isSummaryReady(summary) || !summary) return []

  const rawTokens = Array.isArray(summary.reward_tokens)
    ? summary.reward_tokens.filter((t) => Boolean(t && t.name?.trim() && t.name.trim() !== DASH))
    : []

  if (rawTokens.length > 0) {
    const mult = effectiveMultiplier(summary)
    return rawTokens.map((t) => {
      const name = t.name.trim()
      const asaId = t.asa_id?.trim() ?? ''
      const baseAmountNum = sanitizeNonNegative(t.amount)
      const estimatedDailyNum =
        t.estimated_daily !== undefined
          ? sanitizeNonNegative(t.estimated_daily)
          : sanitizeNonNegative(baseAmountNum * mult)
      return {
        name,
        asaId,
        baseAmount: baseAmountNum.toFixed(2),
        estimatedDaily: estimatedDailyNum.toFixed(2),
        baseAmountNum,
        estimatedDailyNum,
      }
    })
  }

  const scalarName = summary.reward_token_name?.trim()
  if (!scalarName || scalarName === DASH) return []

  const baseAmountNum = sanitizeNonNegative(summary.base_reward)
  const estimatedDailyNum = sanitizeNonNegative(summary.estimated_daily)
  return [
    {
      name: scalarName,
      asaId: summary.reward_token_asa_id?.trim() ?? '',
      baseAmount: baseAmountNum.toFixed(2),
      estimatedDaily: estimatedDailyNum.toFixed(2),
      baseAmountNum,
      estimatedDailyNum,
    },
  ]
}

/**
 * Pure derivation of every reward-summary display string the Dashboard,
 * Rewards, and Settings pages render. Gated on `isSummaryReady` so a
 * cold-cache summary never displays as if it were confirmed data (a false
 * 1.0x multiplier, a 0.00 base reward, or "(ASA )" with an empty id).
 */
export function deriveRewardDisplay(summary: RewardSummary | null | undefined): RewardDisplay {
  if (!isSummaryReady(summary) || !summary) {
    return {
      estimated: DASH,
      rewardToken: DASH,
      rewardAsa: DASH,
      baseReward: DASH,
      stakeMultiplierLabel: DASH,
      stakeLabel: DASH,
      tokens: [],
      isMultiToken: false,
      estimatedSummary: DASH,
      baseSummary: DASH,
      tokenNamesSummary: DASH,
      tokenAsaSummary: DASH,
    }
  }

  const tokens = resolveRewardTokens(summary)
  const isMultiToken = tokens.length > 1
  const primary = tokens[0]

  const cleanBase = sanitizeNonNegative(summary.base_reward)
  const cleanEstimated = sanitizeNonNegative(summary.estimated_daily)
  const cleanStakeMult = sanitizeNonNegative(summary.stake_multiplier)

  const scalarNameValid = Boolean(summary.reward_token_name?.trim() && summary.reward_token_name.trim() !== DASH)
  const rewardToken = scalarNameValid ? summary.reward_token_name.trim() : (primary?.name ?? summary.reward_token_name)
  const rewardAsa = summary.reward_token_asa_id?.trim() ? summary.reward_token_asa_id.trim() : (primary?.asaId ?? '')
  const usePrimaryAmounts = Boolean(primary && cleanBase === 0 && primary.baseAmountNum > 0)
  const baseReward = usePrimaryAmounts && primary ? primary.baseAmount : cleanBase.toFixed(2)
  const estimated = usePrimaryAmounts && primary ? primary.estimatedDaily : cleanEstimated.toFixed(2)

  const estimatedSummary =
    tokens.length > 0
      ? tokens.map((t) => `${t.estimatedDaily} ${t.name}`).join(' + ')
      : `${estimated} ${rewardToken}`
  const baseSummary =
    tokens.length > 0
      ? tokens.map((t) => `${t.baseAmount} ${t.name}`).join(' + ')
      : `${baseReward} ${rewardToken}`
  const tokenNamesSummary = tokens.length > 0 ? tokens.map((t) => t.name).join(' · ') : rewardToken
  const tokenAsaSummary =
    tokens.length > 0
      ? tokens.map((t) => (t.asaId ? `${t.name} (ASA ${t.asaId})` : t.name)).join(' · ')
      : rewardAsa
        ? `${rewardToken} (ASA ${rewardAsa})`
        : rewardToken

  return {
    estimated,
    rewardToken,
    rewardAsa,
    baseReward,
    stakeMultiplierLabel: `${formatMultiplier(cleanStakeMult)}×`,
    stakeLabel: summary.stake_label,
    tokens,
    isMultiToken,
    estimatedSummary,
    baseSummary,
    tokenNamesSummary,
    tokenAsaSummary,
  }
}

/**
 * B22 D1: "No stake" + " stake active" reads "No stake stake active". Same
 * de-dup guard SettingsPage.tsx's stake line already applies, extracted here
 * so Rewards.tsx can use it too.
 */
export function stakeSubtitle(stakeLabel: string): string {
  if (stakeLabel === DASH) return DASH
  return `${stakeLabel}${stakeLabel.toLowerCase().includes('stake') ? '' : ' stake'} active`
}
