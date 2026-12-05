import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import * as types from './types'

const here = dirname(fileURLToPath(import.meta.url))
const intCard = readFileSync(resolve(here, '../components/IntCard.tsx'), 'utf-8')

// Synthetic checksum-valid address (same one the Discord 9 tests use).
const ADDR = 'A2PJNPBJYJGL2HJE2W42C5PX5AZMCQPMQN2WB7ZQCLQO5NCF4BTC5UPSSU'
const FORBIDDEN = /activat|opt[ _-]?in\b|\bASA\b/i
const words = (t: string) => t.split(/\s+/).filter(Boolean).length

const hb = (send: string) =>
  `Fry dVPN is running, but this device's own Fry dVPN node wallet cannot pay the 0.001 ALGO fee of its next heartbeat. ` +
  `To keep it running, send ${send} ALGO to ${ADDR}. ` +
  `Optional: not Fry's wallet, and not a payment to anyone. To skip, switch Fry dVPN off. Olostep alone earns the full base reward; running both adds 15%.`

const REG_NOTICE =
  `Awaiting fryDVPN funding — send 0.312 ALGO to ${ADDR}, this device's own Fry dVPN node wallet (holds 0.000 ALGO). ` +
  `It needs 0.312 ALGO total for registration fees and minimum balance. ` +
  `Optional: not Fry's wallet or your reward wallet, and not a payment to anyone. To skip, switch Fry dVPN off. Olostep alone earns the full base reward; both add 15%.`

type Fn<A extends unknown[], R> = (...a: A) => R
const t = types as Record<string, unknown>

describe('Closeout T4-B4: a heartbeat top-up of only the shortfall funds ONE heartbeat', () => {
  it('quotes the real cost: the minimum buys one heartbeat (~5 min), and says how long the recommended amount lasts', () => {
    const rec = t.fryvpnHeartbeatRecommendation as Fn<[types.HealthStatus, string | null], string | null>
    expect(typeof rec).toBe('function')
    const text = rec('Healthy', hb('0.001000')) ?? ''
    expect(text).toContain('0.500 ALGO')
    expect(text).toMatch(/one heartbeat/i)
    expect(text).toMatch(/5 min/)
    expect(text).toMatch(/1\.7 days/)
    expect(words(text)).toBeLessThanOrEqual(60)
    expect(text).not.toMatch(FORBIDDEN)
    // The dust-sized minimum is still shown as what it is, not hidden.
    expect(text).toContain('0.001000 ALGO')
  })

  it('is silent for registration notices, non-funding errors and a missing notice', () => {
    const rec = t.fryvpnHeartbeatRecommendation as Fn<[types.HealthStatus, string | null], string | null>
    expect(typeof rec).toBe('function')
    expect(rec({ Unhealthy: REG_NOTICE }, null)).toBeNull()
    expect(rec('Healthy', 'Failed to spawn frynode')).toBeNull()
    expect(rec('Healthy', null)).toBeNull()
  })

  it('defaults the QR amount of a heartbeat notice to a reasonable top-up, never below the notice itself', () => {
    const def = t.fryvpnDefaultTopupMicroAlgos as Fn<[types.HealthStatus, string | null], number | null>
    expect(typeof def).toBe('function')
    expect(def('Healthy', hb('0.001000'))).toBe(500_000)
    expect(def('Healthy', hb('0.000001'))).toBe(500_000)
    // An unfunded wallet's notice already asks for more than the preset: never ask for less.
    expect(def('Healthy', hb('0.601000'))).toBe(601_000)
  })

  it('leaves registration notices on their exact amount (locked default URI)', () => {
    const def = t.fryvpnDefaultTopupMicroAlgos as Fn<[types.HealthStatus, string | null], number | null>
    expect(typeof def).toBe('function')
    expect(def({ Unhealthy: REG_NOTICE }, null)).toBeNull()
    expect(types.fryvpnAlgorandUri({ Unhealthy: REG_NOTICE })).toBe(`algorand://${ADDR}?amount=312000`)
    // and the pure URI of a heartbeat notice stays the notice's own figure (locked contract)
    expect(types.fryvpnAlgorandUri('Healthy', hb('0.001000'))).toBe(`algorand://${ADDR}?amount=1000`)
  })

  it('is wired into IntCard: default amount drives the QR, and the recommendation line renders', () => {
    expect(intCard).toContain('fryvpnDefaultTopupMicroAlgos')
    expect(intCard).toContain('fryvpnHeartbeatRecommendation')
    expect(intCard).toContain('fryvpn-recommended-')
    // The explicit Minimum button must still be able to select the notice's own amount.
    expect(intCard).toContain('fryvpn-preset-min-')
  })
})
