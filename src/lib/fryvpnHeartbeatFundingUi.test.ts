import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import {
  fryvpnFundingAddress,
  fryvpnAlgorandUri,
  fryvpnFundingGuidance,
} from './types'

const here = dirname(fileURLToPath(import.meta.url))
const intCard = readFileSync(resolve(here, '../components/IntCard.tsx'), 'utf-8')

// Checksum-valid 58-char Algorand address from the 2026-12-03 Discord report.
const ADDR = 'A2PJNPBJYJGL2HJE2W42C5PX5AZMCQPMQN2WB7ZQCLQO5NCF4BTC5UPSSU'
const FORBIDDEN = /activat|opt[ _-]?in\b|\bASA\b/i

const HB_NOTICE =
  `Fry dVPN is running, but this device's own Fry dVPN node wallet cannot pay the 0.001 ALGO fee of its next heartbeat. ` +
  `To keep it running, send 0.001000 ALGO to ${ADDR}. ` +
  `Optional: not Fry's wallet, and not a payment to anyone. To skip, switch Fry dVPN off. Olostep alone earns the full base reward; running both adds 15%.`

const ELEVATION_PLUS_HB =
  `Automatic firewall configuration was skipped. · ${HB_NOTICE}`

const REG_NOTICE =
  `Awaiting fryDVPN funding — send 0.312 ALGO to ${ADDR}, this device's own Fry dVPN node wallet (holds 0.000 ALGO). ` +
  `It needs 0.312 ALGO total for registration fees and minimum balance. ` +
  `Optional: not Fry's wallet or your reward wallet, and not a payment to anyone. To skip, switch Fry dVPN off. Olostep alone earns the full base reward; both add 15%.`

describe('Fry dVPN running-node heartbeat shortfall UI (D-C4-2 arrives in IntegrationStatus.error while health is Healthy)', () => {
  it('extracts clean 58-char address (no trailing period), Algorand URI, and heartbeat guidance from Healthy + lastError', () => {
    expect(fryvpnFundingAddress('Healthy', HB_NOTICE)).toBe(ADDR)
    expect(fryvpnAlgorandUri('Healthy', HB_NOTICE)).toBe(`algorand://${ADDR}?amount=1000`)

    const guide = fryvpnFundingGuidance('Healthy', HB_NOTICE) ?? ''
    expect(guide).toContain('0.001 ALGO')
    expect(guide).toContain('0.288 ALGO/day')
    expect(guide).toContain('0.100 ALGO')
    expect(guide).not.toMatch(FORBIDDEN)
  })

  it('also extracts address, URI, and guidance when heartbeat shortfall is appended to an elevation-block error line', () => {
    expect(fryvpnFundingAddress('Healthy', ELEVATION_PLUS_HB)).toBe(ADDR)
    expect(fryvpnAlgorandUri('Healthy', ELEVATION_PLUS_HB)).toBe(`algorand://${ADDR}?amount=1000`)
    expect(fryvpnFundingGuidance('Healthy', ELEVATION_PLUS_HB)).toContain('0.288 ALGO/day')
  })

  it('does not leak a stale funding lastError when health is already Unhealthy for a non-funding reason, and ignores unrelated errors', () => {
    expect(fryvpnFundingAddress('Healthy', 'Failed to spawn frynode')).toBeNull()
    expect(fryvpnFundingAddress('Healthy', null)).toBeNull()
    expect(fryvpnFundingAddress({ Unhealthy: 'frynode process is not running' }, HB_NOTICE)).toBeNull()
    expect(fryvpnAlgorandUri({ Unhealthy: 'frynode process is not running' }, HB_NOTICE)).toBeNull()
    expect(fryvpnFundingGuidance({ Unhealthy: 'frynode process is not running' }, HB_NOTICE)).toBeNull()
  })

  it('registration guidance also warns about ongoing post-registration heartbeat fees (~0.288 ALGO/day)', () => {
    const regGuide = fryvpnFundingGuidance({ Unhealthy: REG_NOTICE }) ?? ''
    expect(regGuide).toContain('0.100 ALGO')
    expect(regGuide).toContain('0.001 ALGO')
    expect(regGuide).toContain('0.288 ALGO/day')
    expect(regGuide).not.toMatch(FORBIDDEN)
  })

  it('IntCard passes lastError to Fry dVPN funding helpers and mounts fryvpn-fund-${id} for a live running-node startError', () => {
    expect(intCard).toContain('fryvpnFundingAddress(health, lastError)')
    expect(intCard).toContain('fryvpnAlgorandUri(health, lastError)')
    expect(intCard).toContain('fryvpnFundingGuidance(health, lastError)')

    const fryvpnGateIdx = intCard.indexOf('fryvpn-fund-')
    expect(fryvpnGateIdx).toBeGreaterThan(-1)
    const gateSnippet = intCard.slice(Math.max(0, fryvpnGateIdx - 320), fryvpnGateIdx)
    // Must not unconditionally require `!startError` / `reason` for fryvpn-fund-*,
    // because D-C4-2 heartbeat shortfall arrives in `lastError` (`startError`) while `health === 'Healthy'`.
    expect(gateSnippet).toMatch(/Boolean\(startError && enabled\)|\(startError && enabled\)/)
  })
})
