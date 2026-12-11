import { describe, it, expect, vi } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import {
  fryvpnFundingAddress,
  fryvpnAlgorandUri,
  fryvpnFundingGuidance,
  fryvpnTopupRecommendation,
  fryvpnDustAndAddressHint,
} from './types'
import {
  HARDENING_RETRY_TIMEOUT_MS,
  invokeHardeningRetryWithTimeout,
  resolveManualHardeningCommand,
} from './hardeningRetryTimeout'

const here = dirname(fileURLToPath(import.meta.url))
const appTsx = readFileSync(resolve(here, '../App.tsx'), 'utf-8')
const mainRs = readFileSync(resolve(here, '../../src-tauri/src/main.rs'), 'utf-8')

describe('R7: Production off-chain no-ALGO mode renders zero ALGO funding / QR / 0.288 ALGO/day prompts', () => {
  it('main.rs enables off-chain no-ALGO mode by default on production startup', () => {
    expect(mainRs).toContain('production_offchain_no_algo_default')
    expect(mainRs).toContain('set_offchain_no_algo_mode')
  })

  it('produces zero funding address, QR URI, or 0.288 ALGO/day text when backend runs in off-chain no-ALGO mode', () => {
    for (const [health, err] of [
      ['Healthy', null],
      ['Starting', null],
      ['Stopped', null],
      [{ Unhealthy: 'frynode process is not running' }, null],
    ] as const) {
      expect(fryvpnFundingAddress(health, err)).toBeNull()
      expect(fryvpnAlgorandUri(health, err)).toBeNull()
      expect(fryvpnFundingGuidance(health, err)).toBeNull()
      expect(fryvpnTopupRecommendation(health, err)).toBeNull()
      expect(fryvpnDustAndAddressHint(health, err)).toBeNull()
    }
  })
})

describe('R9: Hardening Retry button timeout and stuck-spinner recovery (Discord #3)', () => {
  it('uses a bounded timeout and rejects with actionable recovery guidance when retry_hardening hangs', async () => {
    expect(HARDENING_RETRY_TIMEOUT_MS).toBeGreaterThanOrEqual(30_000)
    expect(HARDENING_RETRY_TIMEOUT_MS).toBeLessThanOrEqual(90_000)

    vi.useFakeTimers()
    try {
      const neverSettling = new Promise<void>(() => {})
      const pending = invokeHardeningRetryWithTimeout(() => neverSettling, 5_000)
      const expectation = expect(pending).rejects.toThrow(/timed out|UAC|Administrator PowerShell/i)
      await vi.advanceTimersByTimeAsync(5_001)
      await expectation
    } finally {
      vi.useRealTimers()
    }
  })

  it('resolves cleanly when retry_hardening completes before timeout', async () => {
    await expect(
      invokeHardeningRetryWithTimeout(() => Promise.resolve(), 5_000),
    ).resolves.toBeUndefined()
  })

  it('App.tsx wires invokeHardeningRetryWithTimeout, preserves manualCommand across warning updates, and fetches get_manual_hardening_command when undefined', async () => {
    expect(appTsx).toContain('invokeHardeningRetryWithTimeout')
    expect(appTsx).toContain('warning.manualCommand')
    expect(appTsx).toContain("invoke<string>('get_manual_hardening_command')")
    expect(appTsx).toContain('showManualFallback')
    expect(appTsx).toContain('(retryError || showManualFallback) && manualCommand')

    // Boot-mounted warnings carry no manualCommand; timeout/error fallback must fetch it.
    const fetcher = vi.fn().mockResolvedValue('netsh advfirewall firewall add rule name=FEM-FryNode')
    await expect(resolveManualHardeningCommand(undefined, fetcher)).resolves.toContain('FEM-FryNode')
    expect(fetcher).toHaveBeenCalledTimes(1)

    // Existing manualCommand is reused without an extra IPC round-trip.
    const unusedFetcher = vi.fn()
    await expect(
      resolveManualHardeningCommand('netsh existing', unusedFetcher),
    ).resolves.toBe('netsh existing')
    expect(unusedFetcher).not.toHaveBeenCalled()
  })
})
