import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import * as types from './types'

const here = dirname(fileURLToPath(import.meta.url))
const intCard = readFileSync(resolve(here, '../components/IntCard.tsx'), 'utf-8')

const ADDR = 'A2PJNPBJYJGL2HJE2W42C5PX5AZMCQPMQN2WB7ZQCLQO5NCF4BTC5UPSSU'
const FORBIDDEN = /activat|opt[ _-]?in\b|\bASA\b/i
const words = (t: string) => t.split(/\s+/).filter(Boolean).length

const HB_NOTICE =
  `Fry dVPN is running, but this device's own Fry dVPN node wallet cannot pay the 0.001 ALGO fee of its next heartbeat. ` +
  `To keep it running, send 0.001000 ALGO to ${ADDR}. ` +
  `Optional: not Fry's wallet, and not a payment to anyone. To skip, switch Fry dVPN off. Olostep alone earns the full base reward; running both adds 15%.`

const REG_NOTICE =
  `Awaiting fryDVPN funding — send 0.312 ALGO to ${ADDR}, this device's own Fry dVPN node wallet (holds 0.000 ALGO). ` +
  `It needs 0.312 ALGO total for registration fees and minimum balance. ` +
  `Optional: not Fry's wallet or your reward wallet, and not a payment to anyone. To skip, switch Fry dVPN off. Olostep alone earns the full base reward; both add 15%.`

describe('Discord Bug #9 (NAP): Recommended top-up presets, bare address sanitizer & dust guidance', () => {
  it('exports RECOMMENDED_TOPUP_PRESETS (0.5 and 1.0 ALGO), sanitizeAlgorandAddress, fryvpnRecommendedTopupUri, and fryvpnDustAndAddressHint', () => {
    const t = types as Record<string, unknown>
    expect(Array.isArray(t.RECOMMENDED_TOPUP_PRESETS)).toBe(true)
    const presets = t.RECOMMENDED_TOPUP_PRESETS as Array<{
      id: string
      label: string
      microAlgos: number
      runwayLabel: string
    }>
    expect(presets.map((p) => p.microAlgos)).toEqual([500_000, 1_000_000])
    expect(presets.map((p) => p.label)).toEqual(['0.5 ALGO', '1.0 ALGO'])

    const sanitize = t.sanitizeAlgorandAddress as (raw: string) => string | null
    expect(typeof sanitize).toBe('function')
    expect(sanitize(`  ${ADDR}.  `)).toBe(ADDR)
    expect(sanitize(`${ADDR},`)).toBe(ADDR)
    expect(sanitize('short-invalid')).toBeNull()

    const topupUri = t.fryvpnRecommendedTopupUri as (addr: string, microAlgos: number) => string | null
    expect(typeof topupUri).toBe('function')
    expect(topupUri(`${ADDR}.`, 500_000)).toBe(`algorand://${ADDR}?amount=500000`)
    expect(topupUri(ADDR, 1_000_000)).toBe(`algorand://${ADDR}?amount=1000000`)
    expect(topupUri('invalid', 500_000)).toBeNull()

    const dustHint = t.fryvpnDustAndAddressHint as (h: types.HealthStatus, err?: string | null) => string | null
    expect(typeof dustHint).toBe('function')
    const hint = dustHint('Healthy', HB_NOTICE) ?? ''
    expect(hint).toContain('not available address')
    expect(hint).toContain('0.5')
    expect(hint).toContain('1.0 ALGO')
    expect(hint).toContain('0.001 ALGO')
    expect(words(hint)).toBeLessThanOrEqual(60)
    expect(hint).not.toMatch(FORBIDDEN)
    expect(dustHint('Healthy', null)).toBeNull()
  })

  it('preserves locked fryvpnAlgorandUri defaults (?amount=1000 and ?amount=312000) while IntCard wires preset buttons', () => {
    expect(types.fryvpnAlgorandUri('Healthy', HB_NOTICE)).toBe(`algorand://${ADDR}?amount=1000`)
    expect(types.fryvpnAlgorandUri({ Unhealthy: REG_NOTICE })).toBe(`algorand://${ADDR}?amount=312000`)
    expect(types.fryvpnFundingAddress('Healthy', HB_NOTICE)).toBe(ADDR)

    expect(intCard).toContain('RECOMMENDED_TOPUP_PRESETS')
    expect(intCard).toContain('fryvpnRecommendedTopupUri')
    expect(intCard).toContain('fryvpnDustAndAddressHint')
    const fryvpnStart = intCard.indexOf('fryvpn-fund-')
    expect(fryvpnStart).toBeGreaterThan(-1)
    const fryvpnBlock = intCard.slice(fryvpnStart, fryvpnStart + 2400)
    expect(fryvpnBlock).not.toMatch(FORBIDDEN)
  })
})
