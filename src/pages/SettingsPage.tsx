import { useEffect, useState } from 'react'
import { Bug, ExternalLink, HardDrive, Info, Key, Monitor, Puzzle, Shield, Wallet } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import Btn from '../components/primitives/Btn'
import CopyField from '../components/primitives/CopyField'
import Divider from '../components/primitives/Divider'
import Lbl from '../components/primitives/Lbl'
import SettingRow from '../components/SettingRow'
import Tog from '../components/primitives/Tog'
import type { DebugLogInfo, FemConfig } from '../lib/types'
import { extractErrorMessage } from '../lib/error'
import { invokeWithFallback, safeInvoke } from '../lib/tauri'
import { useDevice } from '../hooks/useDevice'
import { useRewards } from '../hooks/useRewards'
import { APP_VERSION } from '../lib/version'
import { shouldShowSavedMinerKey } from '../lib/settingsView'
import { deriveRegistrationBadge, registrationLabel } from '../lib/registrationState'
import {
  formatFreeSpace,
  driveLabel,
  STORAGE_CHANGE_CONFIRM,
  storageFallbackMessage,
  type StorageLocation,
} from '../lib/storageLocation'
import { deriveRewardDisplay } from '../lib/rewardReadiness'
import { INTEGRATIONS_DISCLOSURE } from '../lib/integrationsDisclosure'
import {
  DEREGISTER_CONFIRM,
  DEREGISTER_FORCE_CONFIRM,
  SWITCH_KEY_LOCAL_CONFIRM,
  deregisterFailureState,
  IDLE_DEREGISTER_STATE,
  type DeregisterState
} from '../lib/deregisterFlow'

interface SettingSectionProps {
  Icon: LucideIcon
  ico: string
  label: string
  children: React.ReactNode
}

function SettingSection({ Icon, ico, label, children }: SettingSectionProps) {
  return (
    <div
      style={{
        background: 'var(--s1)',
        border: '1px solid var(--b0)',
        borderRadius: 'var(--rad)',
        padding: '18px 20px',
        marginBottom: 12
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 14 }}>
        <Icon size={15} color={ico} />
        <div
          style={{
            fontFamily: 'var(--fh)',
            fontWeight: 700,
            fontSize: 13,
            color: 'var(--txt)',
            letterSpacing: '.03em'
          }}
        >
          {label}
        </div>
      </div>
      {children}
    </div>
  )
}

interface SettingsPageProps {
  deviceName?: string
  deregister: (force?: boolean) => Promise<void>
}

export default function SettingsPage({ deviceName = 'FEM Device', deregister }: SettingsPageProps) {
  const { device, register, switchMinerKeyLocal, refetch } = useDevice()
  const [boot, setBoot] = useState(true)
  const [tray, setTray] = useState(true)
  const [auto, setAuto] = useState(true)
  const [notif, setNotif] = useState(true)
  const [config, setConfig] = useState<FemConfig | null>(null)
  const [configPath, setConfigPath] = useState<string>('')
  // BUG 2: the wallet was render-only once registered, so a typo at setup was permanent.
  const [walletEditing, setWalletEditing] = useState(false)
  const [walletDraft, setWalletDraft] = useState('')
  const [walletError, setWalletError] = useState('')
  const [walletSaving, setWalletSaving] = useState(false)
  // Debug logging: a scrubbed, shareable copy of the log stream, off by default.
  const [debugLog, setDebugLog] = useState<DebugLogInfo | null>(null)
  const [debugLogError, setDebugLogError] = useState('')
  const [debugLogSaving, setDebugLogSaving] = useState(false)

  // BUG 1/4: storage location.
  const [storage, setStorage] = useState<StorageLocation | null>(null)
  const [storageDraft, setStorageDraft] = useState('')
  const [storageError, setStorageError] = useState('')
  const [storageSaving, setStorageSaving] = useState(false)
  const [regKey, setRegKey] = useState('')
  const [regWallet, setRegWallet] = useState('')
  const [regError, setRegError] = useState('')
  const [regLoading, setRegLoading] = useState(false)
  const [exporting, setExporting] = useState(false)
  const [exportResult, setExportResult] = useState<{ ok: boolean; text: string } | null>(null)
  const [deregisterState, setDeregisterState] = useState<DeregisterState>(IDLE_DEREGISTER_STATE)

  // A rejected deregistration used to vanish into a generic error state, so
  // the button read as doing nothing. Surface the reason here, and offer the
  // local-only clear as an explicit second choice — without it a device whose
  // server call keeps failing can never be detached, even by reinstalling.
  const runDeregister = async (force: boolean) => {
    if (!window.confirm(force ? DEREGISTER_FORCE_CONFIRM : DEREGISTER_CONFIRM)) return
    try {
      await deregister(force)
      setDeregisterState(IDLE_DEREGISTER_STATE)
    } catch (e) {
      setDeregisterState(deregisterFailureState(e, force))
    }
  }
  const { rewards } = useRewards()
  const summary = rewards.summary
  // Cold-cache guard (mirrors Dashboard.tsx): don't present a placeholder
  // stake_label/stake_multiplier as if it were confirmed data.
  const { stakeLabel, stakeMultiplierLabel } = deriveRewardDisplay(summary)
  const stakeReady = stakeLabel !== '—'

  useEffect(() => {
    safeInvoke<FemConfig>('get_settings')
      .then((cfg) => {
        setConfig(cfg)
        if (cfg) {
          if (cfg.config_path) setConfigPath(cfg.config_path)
          if (cfg.start_on_boot !== undefined) setBoot(cfg.start_on_boot)
          if (cfg.minimize_to_tray !== undefined) setTray(cfg.minimize_to_tray)
          if (cfg.auto_update !== undefined) setAuto(cfg.auto_update)
          if (cfg.notifications !== undefined) setNotif(cfg.notifications)
        }
      })
      .catch(() => setConfig(null))
    safeInvoke<{ primary: string }>('get_config_paths')
      .then((paths) => {
        if (paths?.primary) setConfigPath(paths.primary)
      })
      .catch(() => {})
  }, [])

  // No file-picker plugin is installed, so the backend picks a Downloads path
  // when we send none and returns where it actually wrote — show that, because
  // a bundle the user can't find is no better than no bundle.
  const handleExportBundle = async () => {
    setExportResult(null)
    setExporting(true)
    try {
      const path = await safeInvoke<string>('export_debug_bundle', {})
      setExportResult({ ok: true, text: path })
    } catch (err) {
      setExportResult({ ok: false, text: extractErrorMessage(err) })
    } finally {
      setExporting(false)
    }
  }

  // The path is resolved by the backend rather than rebuilt here: the UI must
  // show the folder that is actually being written to, not a guess at it.
  useEffect(() => {
    safeInvoke<DebugLogInfo>('get_debug_log_path')
      .then((info) => setDebugLog(info))
      .catch(() => setDebugLog(null))
  }, [])

  const handleDebugLogToggle = async (next: boolean) => {
    setDebugLogError('')
    setDebugLogSaving(true)
    // Do not move the switch optimistically. If the save fails the backend
    // rolls its runtime state back, and a switch showing "on" over a sink that
    // is not writing is worse than a switch that did not move.
    try {
      const info = await safeInvoke<DebugLogInfo>('toggle_debug_logging', { enabled: next })
      setDebugLog(info)
    } catch (err) {
      setDebugLogError(extractErrorMessage(err))
    } finally {
      setDebugLogSaving(false)
    }
  }

  // BUG 1/4: load the storage location alongside settings.
  useEffect(() => {
    safeInvoke<StorageLocation>('get_storage_location')
      .then((loc) => {
        setStorage(loc)
        setStorageDraft(loc.path)
      })
      .catch(() => setStorage(null))
  }, [])

  const refreshConfig = async () => {
    const cfg = await safeInvoke<FemConfig>('get_settings').catch(() => null)
    if (cfg) setConfig(cfg)
  }

  // BUG 2: save the wallet locally. There is deliberately no backend write —
  // payout authority lives on the dashboard and is session-gated.
  const handleWalletSave = async () => {
    const next = walletDraft.trim().toUpperCase()
    setWalletError('')
    if (next.length !== 58 || !/^[A-Z2-7]+$/.test(next)) {
      setWalletError('Enter a valid 58-character Algorand address.')
      return
    }
    setWalletSaving(true)
    try {
      await safeInvoke('set_wallet_address', { address: next })
      // The old page never re-read get_settings after a change, so the
      // displayed value stayed stale until a remount.
      await refreshConfig()
      setWalletEditing(false)
    } catch (e) {
      setWalletError(extractErrorMessage(e))
    } finally {
      setWalletSaving(false)
    }
  }

  const handleSwitchKeyLocal = async () => {
    if (!window.confirm(SWITCH_KEY_LOCAL_CONFIRM)) return
    try {
      await switchMinerKeyLocal()
      setDeregisterState(IDLE_DEREGISTER_STATE)
      await refetch()
      await refreshConfig()
    } catch (e) {
      setDeregisterState({ error: extractErrorMessage(e), offerForce: false })
    }
  }

  const handleStorageSave = async (useDefault: boolean) => {
    setStorageError('')
    const target = useDefault ? null : storageDraft.trim()
    if (!useDefault && !target) {
      setStorageError('Enter a full path beginning with a drive letter, for example D:\FryEdgeMiner.')
      return
    }
    const from = storage?.path ?? 'the current location'
    if (!window.confirm(STORAGE_CHANGE_CONFIRM(from, target ?? 'the default location'))) return
    setStorageSaving(true)
    try {
      const loc = await safeInvoke<StorageLocation>('set_storage_location', { path: target })
      setStorage(loc)
      setStorageDraft(loc.path)
      await refreshConfig()
    } catch (e) {
      setStorageError(extractErrorMessage(e))
    } finally {
      setStorageSaving(false)
    }
  }

  const handleRegister = async () => {
    setRegError('')
    setRegLoading(true)
    try {
      await register(regWallet, regKey || undefined)
      await refetch()
      setRegKey('')
      setRegWallet('')
    } catch (e) {
      setRegError(String(e))
    } finally {
      setRegLoading(false)
    }
  }

  const savePrefs = async (next?: { boot?: boolean; tray?: boolean; auto?: boolean; notif?: boolean }) => {
    try {
      await safeInvoke('save_settings', {
        settings: {
          start_on_boot: next?.boot ?? boot,
          minimize_to_tray: next?.tray ?? tray,
          auto_update: next?.auto ?? auto,
          notifications: next?.notif ?? notif
        }
      })
    } catch (e) {
      console.warn('save_settings failed:', e)
    }
  }

  const isRegistered = device?.registered ?? false
  // BUG 10/RC4: a device with a miner key but no server-confirmed install id
  // used to render as fully "Registered" while silently doing nothing.
  const regBadge = deriveRegistrationBadge(device)

  return (
    <div className="sc" style={{ padding: '20px 24px', overflowY: 'auto', height: '100%' }}>
      <SettingSection Icon={Key} ico="var(--red)" label="Device Identity">
        <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 14, marginBottom: 12 }}>
          <div>
            <Lbl sx={{ marginBottom: 5 }}>Display Name</Lbl>
            <div
              style={{
                fontFamily: 'var(--fl)',
                fontWeight: 700,
                fontSize: 15,
                color: 'var(--teal)',
                letterSpacing: '.03em'
              }}
            >
              {deviceName}
            </div>
          </div>
          <div>
            <Lbl sx={{ marginBottom: 6 }}>Registration</Lbl>
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              {isRegistered ? (
                <>
                  <Shield
                    size={13}
                    color={regBadge === 'finishing' ? 'var(--amb)' : 'var(--teal)'}
                    strokeWidth={2.5}
                  />
                  <span
                    data-testid="registration-badge"
                    style={{
                      fontFamily: 'var(--fb)',
                      fontSize: 13,
                      color: regBadge === 'finishing' ? 'var(--amb)' : 'var(--teal)',
                    }}
                  >
                    {registrationLabel(regBadge)}
                  </span>
                  <span style={{ fontFamily: 'var(--fm)', fontSize: 10, color: 'var(--t2)' }}>{stakeReady ? `${stakeLabel}${stakeLabel.toLowerCase().includes('stake') ? '' : ' stake'}` : 'Stake info loading…'}</span>
                </>
              ) : (
                <>
                  <Shield size={13} color="var(--t2)" strokeWidth={2.5} />
                  <span style={{ fontFamily: 'var(--fb)', fontSize: 13, color: 'var(--t2)' }}>Not registered</span>
                </>
              )}
            </div>
          </div>
        </div>

        {isRegistered ? (
          <>
            <Lbl sx={{ marginBottom: 5 }}>Miner Key</Lbl>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
              <CopyField val={config?.miner_key ?? ''} />
              <Btn v="g" data-testid="switch-miner-key-local" onClick={handleSwitchKeyLocal}>
                Use a different key on this device
              </Btn>
            </div>
          </>
        ) : (
          <>
            {shouldShowSavedMinerKey(isRegistered, config?.miner_key) && (
              <>
                <Lbl sx={{ marginBottom: 5 }}>Saved Miner Key</Lbl>
                <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                  <CopyField val={config?.miner_key ?? ''} />
                  <Btn v="g" data-testid="switch-miner-key-local" onClick={handleSwitchKeyLocal}>
                    Use a different key on this device
                  </Btn>
                </div>
                <div
                  data-testid="unregistered-key-hint"
                  style={{
                    fontFamily: 'var(--fb)',
                    fontSize: 11,
                    color: 'var(--amb)',
                    margin: '6px 0 12px'
                  }}
                >
                  Not registered — this device has a saved miner key but the server does not
                  currently recognize its registration. Register below to start earning again.
                </div>
              </>
            )}
            <Lbl sx={{ marginBottom: 5 }}>Miner Key (optional)</Lbl>
            <input
              className="inp"
              value={regKey}
              onChange={(e) => setRegKey(e.target.value)}
              placeholder="FEM-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
              spellCheck={false}
              style={{
                width: '100%',
                padding: '10px 12px',
                background: 'var(--s2)',
                border: '1px solid var(--b1)',
                borderRadius: 'var(--radsm)',
                color: 'var(--txt)',
                fontFamily: 'var(--fm)',
                fontSize: 12,
                marginBottom: 10
              }}
            />
            <Lbl sx={{ marginBottom: 5 }}>Wallet Address</Lbl>
            <input
              className="inp"
              value={regWallet}
              onChange={(e) => setRegWallet(e.target.value.toUpperCase())}
              placeholder="Your 58-character Algorand address…"
              spellCheck={false}
              style={{
                width: '100%',
                padding: '10px 12px',
                background: 'var(--s2)',
                border: '1px solid var(--b1)',
                borderRadius: 'var(--radsm)',
                color: 'var(--txt)',
                fontFamily: 'var(--fm)',
                fontSize: 12,
                marginBottom: 10
              }}
            />
            {regError && (
              <div style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--red)', marginBottom: 10 }}>{regError}</div>
            )}
            <Btn v="p" onClick={handleRegister} disabled={regLoading || regWallet.length !== 58}>
              {regLoading ? 'Registering…' : 'Register Device'}
            </Btn>
          </>
        )}
        <div style={{ marginTop: 12 }}>
          <Lbl sx={{ marginBottom: 5 }}>Config file</Lbl>
          <div data-testid="config-file-path">
            <CopyField val={configPath || config?.config_path || ''} />
          </div>
        </div>
      </SettingSection>

      <SettingSection Icon={Wallet} ico="var(--amb)" label="Reward Wallet">
        <Lbl sx={{ marginBottom: 6 }}>Algorand Address</Lbl>
        {walletEditing ? (
          <>
            <input
              className="inp"
              value={walletDraft}
              onChange={(e) => setWalletDraft(e.target.value.toUpperCase())}
              placeholder="Your 58-character Algorand address…"
              spellCheck={false}
              data-testid="wallet-edit-input"
              style={{ width: '100%', marginBottom: 8 }}
            />
            {walletError && (
              <div style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--red)', marginBottom: 8 }}>
                {walletError}
              </div>
            )}
            <div style={{ display: 'flex', gap: 8 }}>
              <Btn v="p" onClick={handleWalletSave} disabled={walletSaving || walletDraft.trim().length !== 58}>
                {walletSaving ? 'Saving…' : 'Save'}
              </Btn>
              <Btn v="g" onClick={() => { setWalletEditing(false); setWalletError('') }}>Cancel</Btn>
            </div>
          </>
        ) : (
          <>
            <CopyField val={config?.wallet_address ?? ''} />
            <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
              <Btn
                v="g"
                onClick={() => {
                  setWalletDraft(config?.wallet_address ?? '')
                  setWalletError('')
                  setWalletEditing(true)
                }}
              >
                Edit
              </Btn>
            </div>
            <div style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t2)', marginTop: 10, lineHeight: 1.5 }}>
              This address is stored on this device. Rewards are paid to the wallet on your Fry
              Networks dashboard account — change it there to change where you get paid.
            </div>
            <a
              href="https://dashboard.frynetworks.com/devices"
              target="_blank"
              rel="noreferrer"
              style={{
                display: 'inline-flex', alignItems: 'center', gap: 5, marginTop: 8,
                fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--teal)', textDecoration: 'none',
              }}
            >
              Change payout wallet <ExternalLink size={11} />
            </a>
          </>
        )}
        {isRegistered && (
          <div style={{ display: 'flex', alignItems: 'center', gap: 7, marginTop: 10 }}>
            <Shield size={12} color="var(--teal)" />
            <span style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--t1)' }}>{stakeReady ? `${stakeLabel}${stakeLabel.toLowerCase().includes('stake') ? '' : ' stake'} active` : 'Stake info loading…'}</span>
            <span style={{ fontFamily: 'var(--fm)', fontSize: 12, color: 'var(--teal)' }}>{stakeMultiplierLabel}</span>
          </div>
        )}
      </SettingSection>

      <SettingSection Icon={HardDrive} ico="var(--teal)" label="Storage Location">
        <Lbl sx={{ marginBottom: 6 }}>Where partner data is stored</Lbl>
        <CopyField val={storage?.path ?? ''} />
        <div style={{ fontFamily: 'var(--fm)', fontSize: 12, color: 'var(--t2)', marginTop: 6 }}>
          {formatFreeSpace(storage?.free_gb ?? null)}
          {driveLabel(storage?.path) ? ` on ${driveLabel(storage?.path)}` : ''}
        </div>
        {/* B4 D3 + B13 D5: a startup fallback is not a "restart will fix it"
            situation — restarting cannot make an unavailable drive
            available. Show the fallback message instead of the restart
            banner in that case; the genuine pending-restart case (the user
            just changed the setting) is unaffected. */}
        {storageFallbackMessage(storage) ? (
          <div style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--amb)', marginTop: 8 }}>
            {storageFallbackMessage(storage)}
          </div>
        ) : (
          storage?.pending_restart && (
            <div style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--amb)', marginTop: 8 }}>
              Restart Fry Edge Miner to start using this location.
            </div>
          )
        )}
        <div style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t2)', marginTop: 10, lineHeight: 1.5 }}>
          Storage integrations (Iagon, Storj, Space Acres) size and write here. Point this at a
          bigger drive if this one is short on space.
        </div>
        <input
          className="inp"
          value={storageDraft}
          onChange={(e) => setStorageDraft(e.target.value)}
          placeholder="D:\FryEdgeMiner"
          spellCheck={false}
          data-testid="storage-path-input"
          style={{ width: '100%', marginTop: 10, marginBottom: 8 }}
        />
        {storageError && (
          <div style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--red)', marginBottom: 8 }}>
            {storageError}
          </div>
        )}
        <div style={{ display: 'flex', gap: 8 }}>
          <Btn v="p" onClick={() => handleStorageSave(false)} disabled={storageSaving}>
            {storageSaving ? 'Checking…' : 'Change location'}
          </Btn>
          {storage && !storage.is_default && (
            <Btn v="g" onClick={() => handleStorageSave(true)} disabled={storageSaving}>
              Use default
            </Btn>
          )}
        </div>
      </SettingSection>

      <SettingSection Icon={Bug} ico="var(--amb)" label="Debug Logging">
        <SettingRow
          label="Write detailed debug logs"
          sub="Integration health checks, process starts and crashes, API and reward activity"
        >
          <Tog
            checked={debugLog?.enabled ?? false}
            label="Debug logging"
            data-testid="debug-logging-toggle"
            disabled={debugLogSaving || debugLog === null}
            onChange={(v) => handleDebugLogToggle(v)}
          />
        </SettingRow>
        {debugLogError && (
          <div style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--red)', marginTop: 8 }}>
            {debugLogError}
          </div>
        )}
        <Lbl sx={{ marginTop: 12, marginBottom: 6 }}>Log folder</Lbl>
        <CopyField val={debugLog?.path ?? ''} />
        <div style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t2)', marginTop: 10, lineHeight: 1.5 }}>
          Share this folder with Fry Networks support when reporting issues, or just use Export
          Debug Bundle below — it already includes these logs. Wallet addresses, tokens and your
          Windows username are removed before anything is written, so these files are safe to
          send. Off by default; nothing is written until you turn it on. Logs older than 7 days
          are deleted automatically.
        </div>
      </SettingSection>

      <SettingSection Icon={Puzzle} ico="var(--teal)" label="Optional Integrations">
        <div
          data-testid="settings-optional-disclosure"
          style={{
            background: 'var(--s2)',
            border: '1px solid var(--b1)',
            borderLeft: '3px solid var(--blu)',
            borderRadius: 'var(--radsm)',
            padding: '11px 14px',
            display: 'flex',
            flexDirection: 'column',
            gap: 5
          }}
        >
          <div style={{ fontFamily: 'var(--fh)', fontWeight: 700, fontSize: 12, color: 'var(--txt)' }}>
            {INTEGRATIONS_DISCLOSURE.title}
          </div>
          <div style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--t1)', lineHeight: 1.55 }}>
            {INTEGRATIONS_DISCLOSURE.body}
          </div>
        </div>
      </SettingSection>

      <SettingSection Icon={Monitor} ico="var(--blu)" label="Preferences">
        <SettingRow label="Start on boot" sub="Launch FEM when Windows starts">
          <Tog
            checked={boot}
            label="Start on boot"
            onChange={(v) => {
              setBoot(v)
              savePrefs({ boot: v })
            }}
          />
        </SettingRow>
        <SettingRow label="Minimize to tray" sub="Keep running in the system tray when closed">
          <Tog
            checked={tray}
            label="Minimize to tray"
            onChange={(v) => {
              setTray(v)
              savePrefs({ tray: v })
            }}
          />
        </SettingRow>
        <SettingRow label="Auto-update" sub="Automatically apply FEM updates when available">
          <Tog
            checked={auto}
            label="Auto-update"
            onChange={(v) => {
              setAuto(v)
              savePrefs({ auto: v })
            }}
          />
        </SettingRow>
        <SettingRow label="Notifications" sub="Desktop notifications for reward events and alerts">
          <Tog
            checked={notif}
            label="Notifications"
            onChange={(v) => {
              setNotif(v)
              savePrefs({ notif: v })
            }}
          />
        </SettingRow>
      </SettingSection>

      <SettingSection Icon={Info} ico="var(--t2)" label="About">
        <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr 1fr', gap: 14, marginBottom: 12 }}>
          {[
            ['Version', APP_VERSION],
            ['Platform', 'Windows x64'],
            ['Tauri', '2.11']
          ].map(([l, v]) => (
            <div key={l}>
              <Lbl sx={{ marginBottom: 4 }}>{l}</Lbl>
              <span style={{ fontFamily: 'var(--fm)', fontSize: 13, color: 'var(--txt)' }}>{v}</span>
            </div>
          ))}
        </div>
        <Divider sx={{ marginBottom: 10 }} />
        <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
          <span style={{ fontFamily: 'var(--fb)', fontSize: 12, color: 'var(--t2)' }}>Fry Networks</span>
          <span style={{ color: 'var(--b2)' }}>·</span>
          <span
            style={{
              fontFamily: 'var(--fb)',
              fontSize: 12,
              color: 'var(--red)',
              cursor: 'pointer'
            }}
          >
            frynetworks.com
          </span>
          <span style={{ color: 'var(--b2)' }}>·</span>
          <span
            style={{
              fontFamily: 'var(--fb)',
              fontSize: 12,
              color: 'var(--red)',
              cursor: 'pointer'
            }}
          >
            Discord
          </span>
        </div>
      </SettingSection>

      <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
        {isRegistered && (
          <Btn v="g" onClick={() => runDeregister(false)}>
            Deregister
          </Btn>
        )}
        {deregisterState.offerForce && (
          <Btn v="g" data-testid="deregister-force" onClick={() => runDeregister(true)}>
            Clear local registration anyway
          </Btn>
        )}
        <Btn v="g" data-testid="export-debug-bundle" disabled={exporting} onClick={handleExportBundle}>
          {exporting ? 'Exporting…' : 'Export Debug Bundle'}
        </Btn>
      </div>
      {deregisterState.error && (
        <div
          data-testid="deregister-error"
          style={{
            marginTop: 8,
            fontFamily: 'var(--fb)',
            fontSize: 12,
            color: 'var(--red)'
          }}
        >
          {deregisterState.error}
        </div>
      )}
      {exportResult && (
        <div
          data-testid="export-debug-result"
          style={{
            marginTop: 8,
            fontFamily: 'var(--fm)',
            fontSize: 11,
            lineHeight: 1.5,
            color: exportResult.ok ? 'var(--teal)' : 'var(--amb)',
            wordBreak: 'break-all'
          }}
        >
          {exportResult.ok ? `Saved to ${exportResult.text}` : exportResult.text}
        </div>
      )}
    </div>
  )
}
