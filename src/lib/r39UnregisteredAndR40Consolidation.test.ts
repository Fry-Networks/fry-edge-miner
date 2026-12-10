import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import * as types from './types'

const here = dirname(fileURLToPath(import.meta.url))
const appTsx = readFileSync(resolve(here, '../App.tsx'), 'utf-8')
const topBarTsx = readFileSync(resolve(here, '../components/TopBar.tsx'), 'utf-8')
const dashboardTsx = readFileSync(resolve(here, '../pages/Dashboard.tsx'), 'utf-8')
const integrationsTsx = readFileSync(resolve(here, '../pages/Integrations.tsx'), 'utf-8')
const mainRs = readFileSync(resolve(here, '../../src-tauri/src/main.rs'), 'utf-8')

const SYNTH_FEM_KEY = 'FEM-TESTFIXTUREFEM000000000000000000'
const SYNTH_RDN_KEY = 'RDN-TESTFIXTURERDN000000000000000001'
const SYNTH_RDN_TWIN = 'FEM-TESTFIXTURERDN000000000000000001'
const SYNTH_AEM_KEY = 'AEM-TESTFIXTUREAEM000000000000000002'
const SYNTH_AEM_TWIN = 'FEM-TESTFIXTUREAEM000000000000000002'

describe('R39: Unregistered FEM key warning & zero false-positive PoC 1..144', () => {
  it('derives unmistakable UNREGISTERED KEY error banner with dashboard remediation even if consecutive_poc_failures is 0', () => {
    const banner = types.derivePocConnectivityBanner({
      registered: true,
      last_tick_at: '2026-12-10T05:00:00Z',
      last_poc_ok_at: null,
      last_poc_error: null,
      consecutive_poc_failures: 0,
      lease_active: false,
      lease_error: null,
      unregistered_key: true,
      unregistered_key_reason: 'HTTP 404 Not Found: UNREGISTERED_KEY',
    })
    expect(banner).not.toBeNull()
    expect(banner!.severity).toBe('error')
    expect(banner!.headline).toContain('UNREGISTERED KEY')
    expect(banner!.headline).toMatch(/NOT EARNING|NOT LINKED TO DASHBOARD/i)
    expect(banner!.detail).toContain('UNREGISTERED_KEY')
    expect(banner!.remediation).toMatch(/dashboard\.frynetworks\.com/i)
    expect(banner!.remediation).toMatch(/Settings.*Device Identity/i)
  })

  it('flags auto-generated unregistered migration keys immediately before any backend tick', () => {
    const banner = types.derivePocConnectivityBanner({
      registered: true,
      consecutive_poc_failures: 0,
      lease_active: false,
      key_auto_generated_unregistered: true,
    })
    expect(banner).not.toBeNull()
    expect(banner!.severity).toBe('error')
    expect(banner!.headline).toContain('UNREGISTERED KEY')
    expect(banner!.remediation).toMatch(/dashboard\.frynetworks\.com/i)
  })

  it('replaces green TopBar Connected badge with unregistered state when key is unregistered', () => {
    const conn = types.effectiveTopBarConnectivity('connected', {
      registered: true,
      consecutive_poc_failures: 0,
      lease_active: true,
      unregistered_key: true,
    })
    expect(conn).toBe('unregistered')
    expect(topBarTsx).toContain('unregistered')
    expect(topBarTsx).toContain('Unregistered Key')
  })

  it('gates poc_cache_loop.append on accepted backend PoC verdict in main.rs (zero false-positive 1..144)', () => {
    expect(mainRs).toContain('classify_poc_response')
    expect(mainRs).toContain('record_poc_slot_if_accepted')
    expect(mainRs).not.toContain('poc_cache_loop.append(slot)')
  })

  it('surfaces remediation, unregistered state, and 0/144 cleared PoC grid in App.tsx and Dashboard.tsx', () => {
    expect(appTsx).toContain('banner.remediation')
    expect(dashboardTsx).toContain('unregistered_key')
    expect(dashboardTsx).toContain("isUnregisteredKey ? '0/144'")
    expect(dashboardTsx).toContain('done: false, pass: null')
  })
})

describe('R40: Same-PC multi-legacy-key consolidation UX', () => {
  it('summarizes detected same-PC legacy keys (RDN + AEM/Olostep + AI) under 1 active FEM- key', async () => {
    const mod = await import('./legacyConsolidation')
    expect(typeof mod.summarizeLegacyConsolidation).toBe('function')

    const summary = mod.summarizeLegacyConsolidation(
      SYNTH_FEM_KEY,
      [SYNTH_RDN_KEY, SYNTH_AEM_KEY],
    )
    expect(summary).not.toBeNull()
    expect(summary!.headline).toMatch(/1 active FEM/i)
    expect(summary!.mappings.length).toBe(2)
    expect(summary!.mappings[0].femTwin).toBe(SYNTH_RDN_TWIN)
    expect(summary!.mappings[1].femTwin).toBe(SYNTH_AEM_TWIN)
    expect(summary!.guidance).toMatch(/Olostep|RDN|workloads/i)
  })

  it('wires consolidation guidance into Dashboard.tsx and Integrations.tsx', () => {
    expect(dashboardTsx).toContain('summarizeLegacyConsolidation')
    expect(integrationsTsx).toContain('CONSOLIDATION_BANNER_COPY')
  })
})
