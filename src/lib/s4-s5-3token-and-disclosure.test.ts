import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { describe, it, expect } from 'vitest'
import { formatReward, formatRewardTokens, type FormattableRewardToken } from './formatReward'
import { deriveRewardDisplay, resolveRewardTokens, sanitizeNonNegative, FRY2_SIMULTANEOUS_TOKENS } from './rewardReadiness'
import {
  CORE_INTEGRATION_NAMES,
  INTEGRATIONS_DISCLOSURE,
  INTEGRATIONS_DISCLOSURE_BODY,
  INTEGRATIONS_DISCLOSURE_SHORT,
  INTEGRATIONS_DISCLOSURE_TITLE,
} from './integrationsDisclosure'
import type { RewardSummary } from './types'

function readRepoFile(relFromLib: string): string {
  return readFileSync(fileURLToPath(new URL(relFromLib, import.meta.url)), 'utf-8')
}

function baseSummary(overrides: Partial<RewardSummary> = {}): RewardSummary {
  return {
    active_count: 2,
    total_count: 10,
    proportion: 1,
    estimated_daily: 14.88 * 1.25 * 3.0,
    base_reward: 14.88,
    reward_amount: 14.88,
    reward_token_asa_id: '2485202024',
    reward_token_name: 'fNODE',
    stake_token_asa_id: '',
    stake_token_name: '',
    stake_multiplier: 3.0,
    stake_label: 'Gold',
    integration_multiplier: 1.25,
    config_ready: true,
    stake_data_ready: true,
    ...overrides,
  }
}

describe('S4 — Simultaneous 3-Token FRY 2.0 Mining (fNODE, fVPN, tFRY)', () => {
  it('defines canonical FRY 2.0 ASA metadata for fNODE, fVPN, and tFRY', () => {
    expect(FRY2_SIMULTANEOUS_TOKENS).toEqual([
      { name: 'fNODE', asa_id: '2485202024' },
      { name: 'fVPN', asa_id: '2485198745' },
      { name: 'tFRY', asa_id: '2681521901' },
    ])
  })

  it('formatRewardTokens formats 3 simultaneous tokens and strips IEEE-754 float tails', () => {
    const formatted = formatRewardTokens([
      { name: 'fNODE', asa_id: '2485202024', amount: 13.392000000000001 },
      { name: 'fVPN', asa_id: '2485198745', amount: 10.0 },
      { name: 'tFRY', asa_id: '2681521901', amount: 25.5 },
    ])
    expect(formatted).toBe('13.392 fNODE + 10 fVPN + 25.5 tFRY')

    const withAsa = formatRewardTokens(
      [
        { name: 'fNODE', asa_id: '2485202024', amount: 14.88 },
        { name: 'fVPN', asa_id: '2485198745', amount: 10 },
        { name: 'tFRY', asa_id: '2681521901', amount: 25 },
      ],
      { includeAsa: true },
    )
    expect(withAsa).toBe(
      '14.88 fNODE (ASA 2485202024) + 10 fVPN (ASA 2485198745) + 25 tFRY (ASA 2681521901)',
    )
  })

  it('formatRewardTokens returns em-dash placeholder for empty or null input and skips null/negative entries', () => {
    expect(formatRewardTokens([])).toBe('—')
    expect(formatRewardTokens(null)).toBe('—')
    expect(formatRewardTokens(undefined)).toBe('—')
    expect(formatRewardTokens([null as unknown as FormattableRewardToken])).toBe('—')
    expect(
      formatRewardTokens([
        null as unknown as FormattableRewardToken,
        { name: 'fNODE', asa_id: '2485202024', amount: -5 },
        { name: 'fVPN', asa_id: '2485198745', amount: 10 },
      ]),
    ).toBe('0 fNODE + 10 fVPN')
    // Scientific notation guard (values >= 1e21 must not strip exponent trailing zeros)
    expect(formatReward(1e21)).toBe('1e+21')
  })

  it('deriveRewardDisplay keeps backward-compatible single-token behavior when reward_tokens is absent', () => {
    const out = deriveRewardDisplay(baseSummary())
    expect(out.isMultiToken).toBe(false)
    expect(out.tokens).toHaveLength(1)
    expect(out.tokens[0]).toMatchObject({
      name: 'fNODE',
      asaId: '2485202024',
      baseAmount: '14.88',
      estimatedDaily: '55.80',
    })
    expect(out.rewardToken).toBe('fNODE')
    expect(out.rewardAsa).toBe('2485202024')
    expect(out.estimatedSummary).toBe('55.80 fNODE')
    expect(out.tokenNamesSummary).toBe('fNODE')
  })

  it('deriveRewardDisplay computes simultaneous 3-token breakdown for fNODE, fVPN, and tFRY', () => {
    const multi = baseSummary({
      reward_tokens: [
        { name: 'fNODE', asa_id: '2485202024', amount: 14.88 },
        { name: 'fVPN', asa_id: '2485198745', amount: 10.0 },
        { name: 'tFRY', asa_id: '2681521901', amount: 25.0 },
      ],
    })
    const out = deriveRewardDisplay(multi)
    expect(out.isMultiToken).toBe(true)
    expect(out.tokens).toHaveLength(3)
    expect(out.tokens.map((t) => ({ name: t.name, asaId: t.asaId, base: t.baseAmount, est: t.estimatedDaily }))).toEqual([
      { name: 'fNODE', asaId: '2485202024', base: '14.88', est: '55.80' },
      { name: 'fVPN', asaId: '2485198745', base: '10.00', est: '37.50' },
      { name: 'tFRY', asaId: '2681521901', base: '25.00', est: '93.75' },
    ])
    expect(out.tokenNamesSummary).toBe('fNODE · fVPN · tFRY')
    expect(out.estimatedSummary).toBe('55.80 fNODE + 37.50 fVPN + 93.75 tFRY')
    expect(out.baseSummary).toBe('14.88 fNODE + 10.00 fVPN + 25.00 tFRY')
    expect(out.tokenAsaSummary).toContain('fNODE (ASA 2485202024)')
    expect(out.tokenAsaSummary).toContain('fVPN (ASA 2485198745)')
    expect(out.tokenAsaSummary).toContain('tFRY (ASA 2681521901)')
  })

  it('deriveRewardDisplay handles reward_tokens-only payloads without scalar hardcoding', () => {
    const tokensOnly = baseSummary({
      base_reward: 0,
      reward_amount: 0,
      estimated_daily: 0,
      reward_token_name: '—',
      reward_token_asa_id: '',
      integration_multiplier: 1.0,
      stake_multiplier: 2.0,
      reward_tokens: [
        { name: 'fNODE', asa_id: '2485202024', amount: 12 },
        { name: 'fVPN', asa_id: '2485198745', amount: 8 },
        { name: 'tFRY', asa_id: '2681521901', amount: 20 },
      ],
    })
    const out = deriveRewardDisplay(tokensOnly)
    expect(out.isMultiToken).toBe(true)
    expect(out.rewardToken).toBe('fNODE')
    expect(out.rewardAsa).toBe('2485202024')
    expect(out.baseReward).toBe('12.00')
    expect(out.estimated).toBe('24.00')
    expect(out.estimatedSummary).toBe('24.00 fNODE + 16.00 fVPN + 40.00 tFRY')
  })

  it('resolveRewardTokens returns empty array when summary is cold or null', () => {
    expect(resolveRewardTokens(null)).toEqual([])
    expect(resolveRewardTokens(baseSummary({ config_ready: false }))).toEqual([])
  })

  it('sanitizeNonNegative and deriveRewardDisplay clamp NaN, Infinity, negatives, and product overflow to 0', () => {
    expect(sanitizeNonNegative(Number.NaN)).toBe(0)
    expect(sanitizeNonNegative(Number.POSITIVE_INFINITY)).toBe(0)
    expect(sanitizeNonNegative(Number.NEGATIVE_INFINITY)).toBe(0)
    expect(sanitizeNonNegative(-12.5)).toBe(0)
    expect(Object.is(sanitizeNonNegative(-0), 0)).toBe(true)
    expect(sanitizeNonNegative(undefined)).toBe(0)
    expect(sanitizeNonNegative(3.25)).toBe(3.25)

    const poisoned = baseSummary({
      base_reward: Number.NaN,
      estimated_daily: Number.POSITIVE_INFINITY,
      stake_multiplier: Number.NaN,
      integration_multiplier: Number.POSITIVE_INFINITY,
      reward_tokens: [
        { name: 'fNODE', asa_id: '2485202024', amount: Number.NaN },
        { name: 'fVPN', asa_id: '2485198745', amount: -5 },
        { name: 'tFRY', asa_id: '2681521901', amount: Number.MAX_VALUE, estimated_daily: Number.POSITIVE_INFINITY },
      ],
    })
    const out = deriveRewardDisplay(poisoned)
    expect(out.baseReward).toBe('0.00')
    expect(out.estimated).toBe('0.00')
    expect(out.stakeMultiplierLabel).toBe('0.0×')
    expect(out.tokens.every((t) => t.baseAmount === '0.00' || t.baseAmountNum >= 0)).toBe(true)
    expect(out.tokens.every((t) => t.estimatedDaily === '0.00')).toBe(true)

    // Overflow product (MAX_VALUE * 2 = Infinity) must also clamp cleanly to 0.00
    const overflow = baseSummary({
      integration_multiplier: 2.0,
      stake_multiplier: 2.0,
      reward_tokens: [{ name: 'fNODE', asa_id: '2485202024', amount: Number.MAX_VALUE }],
    })
    const overflowOut = deriveRewardDisplay(overflow)
    expect(overflowOut.tokens[0].estimatedDaily).toBe('0.00')
  })

  it('wires multi-token display, onboarding base*stake math, unregistered guard, and Rust serde hardening', () => {
    const rewardsSrc = readRepoFile('../pages/Rewards.tsx')
    const dashboardSrc = readRepoFile('../pages/Dashboard.tsx')
    const wizardSrc = readRepoFile('../wizard/Step2Review.tsx')
    const rustTypes = readRepoFile('../../src-tauri/src/api/types.rs')
    const rustRewards = readRepoFile('../../src-tauri/src/commands/rewards.rs')

    // Rewards.tsx: multi-token panel, baseSummary, multi-token history even when scalar r.reward === 0, scoped Total Earned
    expect(rewardsSrc).toContain('rewards-multi-token-panel')
    expect(rewardsSrc).toContain('formatRewardTokens')
    expect(rewardsSrc).toContain('baseSummary')
    expect(rewardsSrc).toContain('hasPositiveMultiTokens')
    expect(rewardsSrc).toContain('primary (${tokens.length} tokens)')

    // Dashboard.tsx: multi-token breakdown, empty ASA guard, unregistered key zeroes per-token estimate
    expect(dashboardSrc).toContain('dashboard-multi-token-breakdown')
    expect(dashboardSrc).toContain('isMultiToken')
    expect(dashboardSrc).toContain("rewardAsa && rewardAsa !== '—'")
    expect(dashboardSrc).toContain("{isUnregisteredKey ? '0.00' : t.estimatedDaily}")

    // Step2Review.tsx: cold-cache gated via isSummaryReady + 10/10 onboarding estimate uses baseAmountNum * stakeMult
    expect(wizardSrc).toContain('isSummaryReady(summary)')
    expect(wizardSrc).toContain('t.baseAmountNum * stakeMult')
    expect(wizardSrc).not.toContain('display.estimatedSummary')

    // Rust serde null/integer hardening & non-negative sanitization
    expect(rustTypes).toContain('pub reward_tokens:')
    expect(rustTypes).toContain('deserialize_opt_asa_id')
    expect(rustTypes).toContain('deserialize_null_default')
    expect(rustRewards).toContain('pub reward_tokens:')
    expect(rustRewards).toContain('sanitize_non_negative')
  })
})

describe('S5 — Optional 3rd-Party Integrations Disclosure', () => {
  it('canonical copy clearly states all 4 required transparency points', () => {
    expect(CORE_INTEGRATION_NAMES).toEqual(['Olostep', 'Fry dVPN'])
    expect(INTEGRATIONS_DISCLOSURE_TITLE.length).toBeGreaterThan(0)
    expect(INTEGRATIONS_DISCLOSURE.body).toBe(INTEGRATIONS_DISCLOSURE_BODY)
    expect(INTEGRATIONS_DISCLOSURE.shortNote).toBe(INTEGRATIONS_DISCLOSURE_SHORT)

    const bodyLower = INTEGRATIONS_DISCLOSURE_BODY.toLowerCase()
    // 1. Third-party integrations outside of Olostep and Fry dVPN are optional
    expect(INTEGRATIONS_DISCLOSURE_BODY).toContain('Olostep')
    expect(INTEGRATIONS_DISCLOSURE_BODY).toContain('Fry dVPN')
    expect(bodyLower).toContain('optional')
    // 2. Included as a convenience so users can earn additional tokens from one place
    expect(bodyLower).toContain('convenience')
    expect(bodyLower).toContain('additional tokens')
    expect(bodyLower).toContain('one place')
    expect(bodyLower).toContain('download')
    // 3. In some cases, users can earn more by directly running native software
    expect(bodyLower).toContain('earn more')
    expect(bodyLower).toContain('native software')
    // 4. Olostep and Fry dVPN are core integrations and optional ones can be left off anytime
    expect(bodyLower).toContain('core integrations')
    expect(bodyLower).toContain('left off at any time')

    // Short note preserves all 4 core transparency facts concisely
    const shortLower = INTEGRATIONS_DISCLOSURE_SHORT.toLowerCase()
    expect(INTEGRATIONS_DISCLOSURE_SHORT).toContain('Olostep')
    expect(INTEGRATIONS_DISCLOSURE_SHORT).toContain('Fry dVPN')
    expect(shortLower).toContain('optional')
    expect(shortLower).toContain('to earn from one place')
    expect(shortLower).toContain('earn more')
    expect(shortLower).toContain('native software')
    expect(shortLower).toContain('left off at any time')
  })

  it('Integrations.tsx, SettingsPage.tsx, Dashboard.tsx, and Step2Review.tsx import and render the canonical disclosure', () => {
    const integrationsSrc = readRepoFile('../pages/Integrations.tsx')
    const settingsSrc = readRepoFile('../pages/SettingsPage.tsx')
    const dashboardSrc = readRepoFile('../pages/Dashboard.tsx')
    const wizardSrc = readRepoFile('../wizard/Step2Review.tsx')
    const appSrc = readRepoFile('../App.tsx')

    for (const [name, src, testId] of [
      ['Integrations.tsx', integrationsSrc, 'integrations-optional-disclosure'],
      ['SettingsPage.tsx', settingsSrc, 'settings-optional-disclosure'],
      ['Dashboard.tsx', dashboardSrc, 'dashboard-optional-disclosure'],
      ['Step2Review.tsx', wizardSrc, 'wizard-optional-disclosure'],
    ] as const) {
      expect(src, `${name} should import integrationsDisclosure`).toMatch(/from '\.\.\/lib\/integrationsDisclosure'/)
      expect(src, `${name} should render ${testId}`).toContain(testId)
    }

    // Dashboard links directly to Integrations
    expect(dashboardSrc).toContain('onNavigateIntegrations')
    expect(appSrc).toContain('onNavigateIntegrations')
  })
})
