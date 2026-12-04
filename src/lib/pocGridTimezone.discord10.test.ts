import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import * as pocGridMod from '../components/PoCGrid'

const here = dirname(fileURLToPath(import.meta.url))
const dashboardTsx = readFileSync(resolve(here, '../pages/Dashboard.tsx'), 'utf-8')
const rewardsTsx = readFileSync(resolve(here, '../pages/Rewards.tsx'), 'utf-8')
const pocGridTsx = readFileSync(resolve(here, '../components/PoCGrid.tsx'), 'utf-8')

describe('Discord Bug #10 (minerman): 24-column PoC grid & heatmap UTC alignment and explicit UTC axis labeling', () => {
  it('PoCGrid formats UTC slot tooltips across all 144 slots (00:00–23:59 UTC)', () => {
    const fmt = (pocGridMod as Record<string, unknown>).formatPocSlotTooltip as
      | ((slotIndex: number, done: boolean, pass: boolean | null) => string)
      | undefined
    expect(typeof fmt).toBe('function')

    // First 4 hours (slots 0..23) map cleanly to 00:00..03:59 UTC.
    expect(fmt!(0, true, true)).toContain('00:00')
    expect(fmt!(0, true, true)).toContain('UTC')
    expect(fmt!(0, true, true)).toMatch(/pass/i)

    expect(fmt!(23, true, true)).toContain('03:50')
    expect(fmt!(23, true, true)).toContain('UTC')

    expect(fmt!(143, false, null)).toContain('23:50')
    expect(fmt!(143, false, null)).toContain('UTC')
    expect(fmt!(143, false, null)).toMatch(/pending/i)

    expect(pocGridTsx).toContain('formatPocSlotTooltip')
    expect(pocGridTsx).toContain('UTC')
  })

  it('Dashboard.tsx and Rewards.tsx explicitly label the 24-hour axis in UTC while keeping exact E2E locators intact', () => {
    // Explicit UTC labels added for users
    expect(dashboardTsx).toContain('00h–23h UTC')
    expect(rewardsTsx).toContain('00h–23h UTC')

    // Exact E2E text pins in tests/e2e/dashboard.spec.ts & rewards.spec.ts preserved
    expect(dashboardTsx).toContain('>PoC Slots<')
    expect(dashboardTsx).toContain('>Today · 144 slots<')
    for (const t of ['00:00', '06:00', '12:00', '18:00', '23:50']) {
      expect(dashboardTsx).toContain(`'${t}'`)
    }
    expect(rewardsTsx).toContain('>PoC Heatmap — 6 gates × 24 hours<')
  })
})
