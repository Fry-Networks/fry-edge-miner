import { useState, useEffect, useRef } from 'react'
import { ChevronDown, ChevronUp } from 'lucide-react'
import Sidebar, { type NavPage } from './components/Sidebar'
import TopBar from './components/TopBar'
import Dashboard from './pages/Dashboard'
import Integrations from './pages/Integrations'
import Rewards from './pages/Rewards'
import SettingsPage from './pages/SettingsPage'
import Updates from './pages/Updates'
import Wizard from './wizard/Wizard'
import { useIntegrations } from './hooks/useIntegrations'
import { sdkActiveLine, sdkActiveCount } from './lib/tierSplit'
import { countActive } from './lib/rewardModel'
import { REQUIRED_INTEGRATIONS } from './lib/integrationMeta'
import { hasFailingIntegration } from './lib/setupRequired'
import { deriveConnectivity } from './lib/connectivity'
import { useDevice } from './hooks/useDevice'
import { useReporting } from './hooks/useReporting'
import { condenseError } from './lib/error'
import { makeName } from './lib/names'
import { isTauri } from './lib/tauri'
import {
  derivePocConnectivityBanner,
  effectiveTopBarConnectivity,
  extractAlgodConnectivityIssue,
  type PocConnectivityBanner as PocConnectivityBannerData,
} from './lib/types'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { type HardeningWarning } from './lib/hardeningWarning'
import { subscribeToHardeningStatus } from './lib/hardeningStatusEffect'
import {
  invokeHardeningRetryWithTimeout,
  resolveManualHardeningCommand,
} from './lib/hardeningRetryTimeout'

// Truncated error banner with expandable details — raw multi-line backend
// output (e.g. Docker logs) must never flood the layout.
function ErrorBanner({ error }: { error: string }) {
  const [expanded, setExpanded] = useState(false)
  const firstLine = error.split('\n')[0]
  const summary = firstLine.length > 200 ? `${firstLine.slice(0, 200)}…` : firstLine
  const hasMore = error.length > summary.length

  return (
    <div
      style={{
        padding: '8px 16px',
        background: 'var(--red)18',
        borderBottom: '1px solid var(--red)40',
        fontFamily: 'var(--fb)',
        fontSize: 12,
        color: 'var(--red)'
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <span style={{ fontWeight: 600, flexShrink: 0 }}>Error:</span>
        <span style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{summary}</span>
        {hasMore && (
          <button
            onClick={() => setExpanded((v) => !v)}
            style={{
              flexShrink: 0,
              marginLeft: 'auto',
              display: 'inline-flex',
              alignItems: 'center',
              gap: 3,
              background: 'none',
              border: 'none',
              color: 'var(--red)',
              fontFamily: 'var(--fb)',
              fontSize: 11,
              cursor: 'pointer',
              padding: 0
            }}
          >
            {expanded ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
            {expanded ? 'Hide details' : 'Details'}
          </button>
        )}
      </div>
      {expanded && (
        <pre
          style={{
            margin: '8px 0 0',
            padding: '8px 10px',
            maxHeight: 160,
            overflow: 'auto',
            background: 'var(--s0)',
            border: '1px solid var(--red)30',
            borderRadius: 'var(--radsm)',
            fontFamily: 'var(--fm)',
            fontSize: 11,
            whiteSpace: 'pre-wrap',
            wordBreak: 'break-word',
            color: 'var(--t1)'
          }}
        >
          {error}
        </pre>
      )}
    </div>
  )
}

// B4: shown when the integrations list is empty AND the loader errored —
// a visible dead-end with a retry, never a silent blank page.
function IntegrationsErrorCard({ error, onRetry }: { error: string; onRetry: () => void }) {
  return (
    <div
      style={{
        padding: '40px 24px',
        display: 'flex',
        flexDirection: 'column',
        alignItems: 'center',
        gap: 12,
        textAlign: 'center'
      }}
    >
      <div style={{ fontFamily: 'var(--fh)', fontWeight: 700, fontSize: 16, color: 'var(--red)' }}>
        Integrations failed to load
      </div>
      <div
        style={{
          fontFamily: 'var(--fb)',
          fontSize: 12,
          color: 'var(--t1)',
          maxWidth: 420,
          whiteSpace: 'pre-wrap',
          wordBreak: 'break-word'
        }}
      >
        {error}
      </div>
      <button
        onClick={onRetry}
        style={{
          fontFamily: 'var(--fb)',
          fontSize: 13,
          padding: '8px 20px',
          borderRadius: 'var(--radsm)',
          border: '1px solid var(--teal)',
          background: 'var(--tealg)',
          color: 'var(--teal)',
          cursor: 'pointer'
        }}
      >
        Retry
      </button>
    </div>
  )
}

function PocConnectivityNotice({ banner }: { banner: PocConnectivityBannerData }) {
  const isError = banner.severity === 'error'
  const accent = isError ? 'var(--red)' : 'var(--amb)'
  return (
    <div
      role="alert"
      data-testid="poc-connectivity-banner"
      style={{
        padding: '8px 16px',
        background: `${accent}18`,
        borderBottom: `1px solid ${accent}40`,
        fontFamily: 'var(--fb)',
        fontSize: 12,
        color: accent,
        display: 'flex',
        flexDirection: 'column',
        gap: 2
      }}
    >
      <div>
        <strong>{banner.headline}.</strong>{' '}
        {condenseError(banner.detail)}
      </div>
      {banner.remediation && (
        <div style={{ fontSize: 11, color: 'var(--txt)', fontWeight: 500 }}>
          {banner.remediation}
        </div>
      )}
      {(banner.consecutivePocFailures > 0 || banner.lastPocSuccessAt || banner.algodIssue) && (
        <div style={{ fontSize: 11, color: 'var(--t1)', display: 'flex', gap: 12, flexWrap: 'wrap' }}>
          {banner.consecutivePocFailures > 0 && (
            <span>Failed heartbeats: {banner.consecutivePocFailures}</span>
          )}
          {banner.lastPocSuccessAt && (
            <span>Last PoC OK: {banner.lastPocSuccessAt}</span>
          )}
          {banner.algodIssue && banner.algodIssue !== banner.detail && (
            <span>{banner.algodIssue}</span>
          )}
        </div>
      )}
    </div>
  )
}

// FAIL-11: the boot pass and the pre-update re-assert both run hardening
// `Automatic`, which the gate refuses before any UAC prompt — that's by
// design (B3), but until this banner existed the ONLY record of it was a log
// line. Retry invokes the `retry_hardening` command, the one call site that
// passes `ElevationTrigger::UserClick`, so a user who wants hardening
// applied (after a decline, or proactively) has a real gesture to ask for
// it. Dismissible so a user who has already read the manual-command fallback
// isn't stuck looking at it.
function HardeningWarningBanner({
  warning,
  onDismiss,
  onSuccess,
}: {
  warning: HardeningWarning
  onDismiss: () => void
  onSuccess: () => void
}) {
  const [busy, setBusy] = useState(false)
  const [retryError, setRetryError] = useState<string | null>(null)
  const [showManualFallback, setShowManualFallback] = useState(false)
  const [fetchedManualCommand, setFetchedManualCommand] = useState<string | null>(null)
  const mountedRef = useRef(true)

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  useEffect(() => {
    setRetryError(null)
    if (warning.manualCommand) {
      setFetchedManualCommand(null)
    }
  }, [warning])

  const manualCommand = warning.manualCommand ?? fetchedManualCommand ?? undefined

  const retry = () => {
    if (busy) return
    setBusy(true)
    setRetryError(null)
    invokeHardeningRetryWithTimeout(() => invoke('retry_hardening'))
      .then(() => {
        if (!mountedRef.current) return
        onSuccess()
        onDismiss()
      })
      // A failed retry re-emits `elevation-required`, which updates
      // `warning` above via the listener in AppShell — this local error also
      // surfaces timeout / IPC failures, clears the stuck spinner, and ensures
      // the manual PowerShell fallback command is fetched even for boot-mounted
      // banners where `warning.manualCommand` is initially undefined.
      .catch((e) => {
        if (!mountedRef.current) return
        setRetryError(e instanceof Error ? e.message : String(e))
        setShowManualFallback(true)
        if (!warning.manualCommand) {
          void resolveManualHardeningCommand(warning.manualCommand, () =>
            invoke<string>('get_manual_hardening_command'),
          ).then((cmd) => {
            if (mountedRef.current && cmd) {
              setFetchedManualCommand(cmd)
            }
          })
        }
      })
      .finally(() => {
        if (mountedRef.current) setBusy(false)
      })
  }

  return (
    <div
      style={{
        padding: '8px 16px',
        background: 'var(--amb)18',
        borderBottom: '1px solid var(--amb)40',
        fontFamily: 'var(--fb)',
        fontSize: 12,
        display: 'flex',
        flexDirection: 'column',
        gap: 6,
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
        <span style={{ fontWeight: 600, flexShrink: 0 }}>Security hardening:</span>
        <span
          style={{
            minWidth: 0,
            overflow: retryError ? 'visible' : 'hidden',
            textOverflow: retryError ? 'clip' : 'ellipsis',
            whiteSpace: retryError ? 'normal' : 'nowrap',
            flex: 1,
          }}
        >
          {retryError ?? warning.reason}
        </span>
        <button
          onClick={retry}
          disabled={busy}
          style={{
            flexShrink: 0,
            fontFamily: 'var(--fb)',
            fontSize: 11,
            padding: '4px 12px',
            borderRadius: 'var(--radsm)',
            border: '1px solid var(--teal)',
            background: 'var(--tealg)',
            color: 'var(--teal)',
            cursor: busy ? 'default' : 'pointer',
            opacity: busy ? 0.6 : 1
          }}
        >
          {busy ? 'Retrying…' : 'Retry'}
        </button>
        <button
          onClick={onDismiss}
          style={{ flexShrink: 0, background: 'none', border: 'none', color: 'var(--t1)', cursor: 'pointer', fontSize: 11 }}
        >
          Dismiss
        </button>
      </div>
      {(retryError || showManualFallback) && manualCommand && (
        <pre
          data-testid="hardening-manual-command"
          style={{
            margin: 0,
            padding: '6px 8px',
            background: 'var(--s0)',
            border: '1px solid var(--amb)30',
            borderRadius: 'var(--radsm)',
            fontFamily: 'var(--fm)',
            fontSize: 10,
            whiteSpace: 'pre-wrap',
            wordBreak: 'break-all',
            color: 'var(--t1)',
          }}
        >
          {manualCommand}
        </pre>
      )}
    </div>
  )
}

function AppShell({ deviceName, minerKey, linkedLegacyKeys, deregister, deviceError }: { deviceName: string; minerKey?: string; linkedLegacyKeys?: string[]; deregister: (force?: boolean) => Promise<void>; deviceError: string | null }) {
  const [page, setPage] = useState<NavPage>('dashboard')
  const {
    integrations,
    toggle,
    forceReinstall,
    error,
    system,
    dockerProgress,
    refetch,
    consentPrompt,
    consentBusy,
    consentActive,
    confirmConsent,
    cancelConsent
  } = useIntegrations()
  // Required integrations only, from the same helper the Dashboard headline
  // uses — deriving these two independently is how the badge came to read
  // N/10 while the Dashboard read N/5.
  const requiredActive = countActive(integrations).required
  // BUG 13: enabled+healthy ("active"), not merely enabled — see
  // `sdkActiveCount` for why this must not be `sdkCounts(...).activeCount`.
  const sdkLine = sdkActiveLine(sdkActiveCount(integrations))
  // B17 D4: a setup-blocked integration (waiting on the user, not a fault)
  // is not a fleet failure — see lib/setupRequired.ts.
  const hasUnhealthy = hasFailingIntegration(integrations)
  // Badge reflects reachability of the Fry backend only. Docker state is a
  // local prerequisite surfaced via the TopBar Docker chip + per-card errors,
  // never via the connectivity badge (users read "Degraded" as "offline").
  const reporting = useReporting()
  const baseConnectivity = deriveConnectivity({
    deviceError,
    integrationsError: error,
    dockerStatus: system?.docker ?? null
  })
  const connectivity = effectiveTopBarConnectivity(baseConnectivity, reporting)
  const algodIssue = extractAlgodConnectivityIssue(integrations)
  const pocBanner = derivePocConnectivityBanner(reporting, algodIssue)
  const dockerChip = system && system.docker !== 'ready' ? system.docker : null

  // FAIL-11: the backend's `elevation-required` event is the only record a
  // suppressed/declined AUTOMATIC hardening attempt used to leave — nothing
  // read it. `subscribeToHardeningStatus` (unit-tested separately, with
  // mocked invoke/listen, against a real behavioural assertion rather than a
  // source-text substring match — see hardeningStatusEffect.test.ts) is the
  // pull-then-listen wiring that makes it reach the UI.
  const [hardeningWarning, setHardeningWarning] = useState<HardeningWarning | null>(null)
  useEffect(() => {
    if (!isTauri()) return
    return subscribeToHardeningStatus({ invoke, listen, setWarning: setHardeningWarning })
  }, [])

  // Discord Bug #8: clear the hardening banner and immediately refresh
  // integration cards when backend hardening completes or unparks Fry dVPN.
  useEffect(() => {
    if (!isTauri()) return
    let cancelled = false
    let unlistenCleared: (() => void) | undefined
    let unlistenUpdated: (() => void) | undefined
    listen('hardening-cleared', () => {
      if (cancelled) return
      setHardeningWarning(null)
      void refetch()
    })
      .then((fn) => {
        if (cancelled) fn()
        else unlistenCleared = fn
      })
      .catch(() => {})
    listen('integrations-updated', () => {
      if (cancelled) return
      void refetch()
    })
      .then((fn) => {
        if (cancelled) fn()
        else unlistenUpdated = fn
      })
      .catch(() => {})
    return () => {
      cancelled = true
      unlistenCleared?.()
      unlistenUpdated?.()
    }
  }, [refetch])

  return (
    <div
      style={{
        display: 'flex',
        height: '100%',
        overflow: 'hidden',
        background: 'var(--bg)',
        fontFamily: 'var(--fb)'
      }}
    >
      <Sidebar page={page} onNav={setPage} activeCount={requiredActive} totalCount={REQUIRED_INTEGRATIONS.length} sdkLine={sdkLine} hasUnhealthy={hasUnhealthy} deviceName={deviceName} minerKey={minerKey} />
      <div style={{ flex: 1, display: 'flex', flexDirection: 'column', overflow: 'hidden' }}>
        <TopBar page={page} connectivity={connectivity} docker={dockerChip} />
        {error && <ErrorBanner error={error} />}
        {pocBanner && <PocConnectivityNotice banner={pocBanner} />}
        {hardeningWarning && (
          <HardeningWarningBanner
            warning={hardeningWarning}
            onDismiss={() => setHardeningWarning(null)}
            onSuccess={() => {
              void refetch()
            }}
          />
        )}
        <div style={{ flex: 1, overflow: 'hidden' }}>
          {page === 'dashboard' && (
            <Dashboard
              intgs={integrations}
              system={system}
              showReportingBanner={false}
              minerKey={minerKey}
              linkedLegacyKeys={linkedLegacyKeys}
              onNavigateIntegrations={() => setPage('integrations')}
            />
          )}
          {page === 'integrations' &&
            (integrations.length === 0 && error ? (
              <IntegrationsErrorCard error={error} onRetry={refetch} />
            ) : (
              <Integrations
                intgs={integrations}
                onToggle={toggle}
                system={system}
                dockerProgress={dockerProgress}
                onForceReinstall={forceReinstall}
                consentPrompt={consentPrompt}
                consentBusy={consentBusy}
                consentActive={consentActive}
                onConsentConfirm={confirmConsent}
                onConsentCancel={cancelConsent}
              />
            ))}
          {page === 'rewards' && <Rewards />}
          {page === 'settings' && <SettingsPage deviceName={deviceName} deregister={deregister} />}
          {page === 'updates' && <Updates />}
        </div>
      </div>
    </div>
  )
}

export default function FEMApp() {
  const [phase, setPhase] = useState<'wizard' | 'app'>('wizard')
  const [deviceName, setDeviceName] = useState('')
  const { device, loading, deregister, setDeviceName: setDeviceNameViaBackend, error: deviceError } = useDevice()

  // B7: surface config recovery/reset warnings produced at load time.
  const [configWarning, setConfigWarning] = useState<string | null>(null)
  useEffect(() => {
    if (!isTauri()) return
    invoke<{ config_warning?: string | null }>('get_settings')
      .then((s) => setConfigWarning(s?.config_warning ?? null))
      .catch(() => {})
  }, [])

  useEffect(() => {
    if (!loading && device) {
      if (device.device_name) {
        // Use stored name
        setDeviceName(device.device_name)
      } else if (device.registered && !deviceName) {
        // Device is registered but has no stored name — generate one and backfill
        const generatedName = makeName()
        setDeviceName(generatedName)
        if (isTauri()) {
          setDeviceNameViaBackend(generatedName).catch((e) => {
            console.warn('Failed to persist device name:', e)
          })
        }
      } else if (!device.registered && !deviceName) {
        // Device not registered yet — use fallback
        setDeviceName('FEM Device')
      }
    }
  }, [device, loading, deviceName, setDeviceNameViaBackend])

  if (loading) return null // wait for get_device_info before deciding Wizard vs AppShell

  // If already registered, skip wizard
  const initialRegistered = device?.registered ?? false
  const effectivePhase = initialRegistered && phase === 'wizard' ? 'app' : phase

  const body =
    effectivePhase === 'wizard' ? (
      <Wizard onDone={(name) => { setDeviceName(name); setPhase('app') }} />
    ) : (
      <AppShell deviceName={deviceName || 'FEM Device'} minerKey={device?.miner_key ?? undefined} linkedLegacyKeys={device?.linked_legacy_keys} deregister={deregister} deviceError={deviceError} />
    )

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%' }}>
      {configWarning && (
        <div
          style={{
            padding: '8px 16px',
            background: 'var(--amb)18',
            borderBottom: '1px solid var(--amb)40',
            fontFamily: 'var(--fb)',
            fontSize: 12,
            color: 'var(--amb)'
          }}
        >
          <strong>Settings notice:</strong> {configWarning}
        </div>
      )}
      <div style={{ flex: 1, minHeight: 0 }}>{body}</div>
    </div>
  )
}
