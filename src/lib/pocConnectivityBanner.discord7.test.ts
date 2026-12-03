import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import * as types from './types'

const here = dirname(fileURLToPath(import.meta.url))
const appTsx = readFileSync(resolve(here, '../App.tsx'), 'utf-8')
const mainRs = readFileSync(resolve(here, '../../src-tauri/src/main.rs'), 'utf-8')

describe('Discord Bug #7 (Jesco39967): PoC heartbeat & Algod DNS failure diagnostics', () => {
  it('derives an actionable warning banner when PoC submissions fail persistently or on retry', () => {
    const derive = (types as Record<string, unknown>).derivePocConnectivityBanner as
      | ((reporting: Record<string, unknown> | null, algodIssue?: string | null) => {
          severity: 'error' | 'warn'
          headline: string
          detail: string
          lastPocSuccessAt: string | null
          consecutivePocFailures: number
          lastPocError: string | null
        } | null)
      | undefined
    expect(typeof derive).toBe('function')

    // Healthy reporting produces no banner.
    expect(
      derive!({
        registered: true,
        last_tick_at: '2026-11-19T12:00:00Z',
        last_poc_ok_at: '2026-11-19T12:00:00Z',
        last_poc_error: null,
        consecutive_poc_failures: 0,
        lease_active: true,
        lease_error: null,
      }),
    ).toBeNull()

    // Single failed tick (already retried once in backend) warns user instead of staying silent.
    const singleFail = derive!({
      registered: true,
      last_tick_at: '2026-11-19T12:01:00Z',
      last_poc_ok_at: '2026-11-19T11:55:00Z',
      last_poc_error: 'HTTP request failed: error sending request for url (https://hardwareapi.frynetworks.com/PoC/FEM-TEST/hardware)',
      consecutive_poc_failures: 1,
      lease_active: true,
      lease_error: null,
    })
    expect(singleFail).not.toBeNull()
    expect(singleFail!.severity).toBe('warn')
    expect(singleFail!.headline).toMatch(/Inactive/i)
    expect(singleFail!.consecutivePocFailures).toBe(1)
    expect(singleFail!.lastPocSuccessAt).toBe('2026-11-19T11:55:00Z')

    // Persistent failure (>= 2 consecutive failed ticks) escalates to error explaining dashboard Inactive.
    const persistent = derive!({
      registered: true,
      last_tick_at: '2026-11-19T12:03:00Z',
      last_poc_ok_at: null,
      last_poc_error: 'HTTP request failed: error sending request for url (https://hardwareapi.frynetworks.com/PoC/FEM-TEST/hardware)',
      consecutive_poc_failures: 2,
      lease_active: false,
      lease_error: 'Lease acquire failed',
    })
    expect(persistent).not.toBeNull()
    expect(persistent!.severity).toBe('error')
    expect(persistent!.headline).toContain('Cannot reach Fry server — dashboard will show Inactive until connectivity is restored')
    expect(persistent!.consecutivePocFailures).toBe(2)
    expect(persistent!.lastPocError).toContain('hardwareapi.frynetworks.com')
  })

  it('extracts Algod DNS / connectivity errors from enabled integrations', () => {
    const extractAlgod = (types as Record<string, unknown>).extractAlgodConnectivityIssue as
      | ((intgs: Array<{ id: string; enabled: boolean; health: types.HealthStatus; error?: string | null }>) => string | null)
      | undefined
    expect(typeof extractAlgod).toBe('function')

    expect(
      extractAlgod!([
        { id: 'fryvpn', enabled: true, health: 'Healthy', error: null },
      ]),
    ).toBeNull()

    const dnsErr = extractAlgod!([
      {
        id: 'fryvpn',
        enabled: true,
        health: {
          Unhealthy:
            'frynode process is not running: dial tcp: lookup mainnet-api.algonode.cloud: no such host',
        },
        error: null,
      },
    ])
    expect(dnsErr).not.toBeNull()
    expect(dnsErr).toMatch(/mainnet-api\.algonode\.cloud|Algorand RPC|DNS/i)

    const balanceErr = extractAlgod!([
      {
        id: 'fryvpn',
        enabled: true,
        health: {
          Unhealthy:
            "Awaiting fryDVPN funding — could not read this device's wallet balance (algod unreachable: dns error); retrying on the next check.",
        },
        error: null,
      },
    ])
    expect(balanceErr).not.toBeNull()
    expect(balanceErr).toMatch(/Algorand RPC|algod|DNS|connectivity/i)

    // Disabled integrations should not trigger a live connectivity warning.
    expect(
      extractAlgod!([
        {
          id: 'fryvpn',
          enabled: false,
          health: { Unhealthy: 'dial tcp: lookup mainnet-api.algonode.cloud: no such host' },
          error: null,
        },
      ]),
    ).toBeNull()
  })

  it('downgrades TopBar connectivity when PoC heartbeats are failing so FEM never looks green while failing heartbeats', () => {
    const eff = (types as Record<string, unknown>).effectiveTopBarConnectivity as
      | ((base: 'connected' | 'degraded' | 'disconnected', reporting: Record<string, unknown> | null) => string)
      | undefined
    expect(typeof eff).toBe('function')

    expect(eff!('connected', null)).toBe('connected')
    expect(
      eff!('connected', {
        registered: true,
        consecutive_poc_failures: 0,
        lease_active: true,
        lease_error: null,
      }),
    ).toBe('connected')
    expect(
      eff!('connected', {
        registered: true,
        consecutive_poc_failures: 1,
        lease_active: true,
        lease_error: null,
      }),
    ).toBe('degraded')
    expect(
      eff!('connected', {
        registered: true,
        consecutive_poc_failures: 2,
        lease_active: false,
        lease_error: 'Lease acquire failed',
      }),
    ).toBe('disconnected')
    // Never upgrades a harder base error.
    expect(
      eff!('disconnected', {
        registered: true,
        consecutive_poc_failures: 0,
        lease_active: true,
        lease_error: null,
      }),
    ).toBe('disconnected')
  })

  it('App.tsx surfaces PoC/Algod connectivity diagnostics globally and main.rs emits reporting-status even without install_id', () => {
    expect(appTsx).toContain('useReporting')
    expect(appTsx).toContain('derivePocConnectivityBanner')
    expect(appTsx).toContain('effectiveTopBarConnectivity')

    // In main.rs, `events::emit("reporting-status", snapshot)` must NOT be nested
    // solely inside `if let Some(ref install_id) = cfg.install_id { ... }`.
    const leaseStart = mainRs.indexOf('if let Some(ref install_id) = cfg.install_id')
    expect(leaseStart).toBeGreaterThan(-1)
    const emitIdx = mainRs.indexOf('crate::events::emit("reporting-status"', leaseStart)
    expect(emitIdx).toBeGreaterThan(leaseStart)
    // Verify the `if let Some(ref install_id)` block closes before the emit.
    const between = mainRs.slice(leaseStart, emitIdx)
    let depth = 0
    let opened = false
    let closedBeforeEmit = false
    for (const ch of between) {
      if (ch === '{') {
        depth += 1
        opened = true
      } else if (ch === '}') {
        depth -= 1
        if (opened && depth === 0) {
          closedBeforeEmit = true
          break
        }
      }
    }
    expect(closedBeforeEmit).toBe(true)
  })
})
