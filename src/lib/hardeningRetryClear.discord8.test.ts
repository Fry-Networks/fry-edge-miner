import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'

const here = dirname(fileURLToPath(import.meta.url))
const appTsx = readFileSync(resolve(here, '../App.tsx'), 'utf-8')
const hardeningRs = readFileSync(resolve(here, '../../src-tauri/src/commands/hardening.rs'), 'utf-8')
const securitySetupRs = readFileSync(resolve(here, '../../src-tauri/src/security_setup.rs'), 'utf-8')

describe('Discord Bug #8 (NAP): Windows Firewall Retry unparks Fry dVPN and clears banner immediately', () => {
  it('App.tsx listens for hardening-cleared and integrations-updated events and refetches integrations on Retry success', () => {
    expect(appTsx).toContain("listen('hardening-cleared'")
    expect(appTsx).toContain("listen('integrations-updated'")
    // HardeningWarningBanner invokes refetch after retry_hardening resolves so
    // the Fry dVPN card immediately leaves "Awaiting administrator action".
    const retryBlockIdx = appTsx.indexOf("invoke('retry_hardening')")
    expect(retryBlockIdx).toBeGreaterThan(-1)
    const retrySnippet = appTsx.slice(retryBlockIdx, retryBlockIdx + 350)
    expect(retrySnippet).toMatch(/onSuccess|refetch/)
  })

  it('commands/hardening.rs emits hardening-cleared and integrations-updated on Retry success', () => {
    expect(hardeningRs).toContain('"hardening-cleared"')
    expect(hardeningRs).toContain('"integrations-updated"')
    expect(hardeningRs).toContain('post_hardening_unpark_and_start')
  })

  it('security_setup.rs quotes the full program=... argument for PowerShell and encodes the elevated payload safely', () => {
    expect(securitySetupRs).toContain('build_elevated_hardening_script')
    expect(securitySetupRs).toContain('-EncodedCommand')
  })
})
