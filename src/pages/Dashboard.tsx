import { Activity, ArrowRight, Coins, Info, MessageCircle, Puzzle, type LucideIcon } from 'lucide-react'
import Dot from '../components/primitives/Dot'
import EmptyState from '../components/primitives/EmptyState'
import Lbl from '../components/primitives/Lbl'
import PoCGrid from '../components/PoCGrid'
import StatCard from '../components/StatCard'
import TierBadge from '../components/primitives/TierBadge'
import Divider from '../components/primitives/Divider'
import { useRewards } from '../hooks/useRewards'
import { useReporting } from '../hooks/useReporting'
import { condenseError } from '../lib/error'
import { activeFraction } from '../lib/integrationCount'
import { integrationBadge } from '../lib/integrationBadge'
import { REQUIRED_INTEGRATIONS, type IntegrationTier } from '../lib/integrationMeta'
import { SECOND_REQUIRED_BOOST, countActive, isActive } from '../lib/rewardModel'
import { rewardBreakdown } from '../lib/rewardBreakdown'
import { SDK_REPORT_LINE } from '../lib/support'
import { sdkActiveLine, sdkCounts, splitByRewardRole, splitByTier, tierCounts } from '../lib/tierSplit'
import { deriveRewardDisplay } from '../lib/rewardReadiness'
import { INTEGRATIONS_DISCLOSURE } from '../lib/integrationsDisclosure'
import { summarizeLegacyConsolidation } from '../lib/legacyConsolidation'
import {
  derivePocConnectivityBanner,
  type HealthStatus,
  type LifecycleState,
  type SystemStatus,
} from '../lib/types'

interface DashboardIntegration {
  id: string
  name: string
  Icon: LucideIcon
  col: string
  enabled: boolean
  healthy: boolean
  health: HealthStatus
  lifecycle: LifecycleState
  version: string | null
  tier: IntegrationTier
  unavailable_reason?: string | null
  /** G4 review finding 15: needed to compute dockerBlocked the same way
   *  Integrations.tsx does, so a docker-requiring, uninstalled, disabled
   *  integration reads 'Unavailable' here too, not 'Not installed'. */
  requires_docker: boolean
}

interface DashboardProps {
  intgs: DashboardIntegration[]
  /** G4 review finding 15: without this the tile could never know docker
   *  wasn't ready, so it could never agree with the card's 'Unavailable'
   *  state — the one input B14's original fix didn't thread through. */
  system?: SystemStatus | null
  /** AppShell already renders the global PoC/Algod connectivity banner across all pages. */
  showReportingBanner?: boolean
  /** R40: Active FEM key + detected same-PC legacy keys for consolidation visibility. */
  minerKey?: string
  linkedLegacyKeys?: string[]
  /** S5: Optional navigation callback so the integration summary note links straight to Integrations. */
  onNavigateIntegrations?: () => void
}

/**
 * One integration tile. `compact` shrinks it for the community section: the
 * hierarchy between the two tiers is carried by density, not by a second
 * accent colour, so the official partners stay the thing you read first.
 */
function MiniCard({
  intg,
  compact,
  dockerNotReady
}: {
  intg: DashboardIntegration
  compact: boolean
  dockerNotReady: boolean
}) {
  const { id, name, Icon, col, enabled } = intg
  // G4 review finding 15: same input Integrations.tsx computes
  // (dockerNote={intg.requires_docker && dockerNotReady ? ... : null},
  // dockerBlocked = !!dockerNote) — without it this tile could read 'Not
  // installed' while the card reads 'Unavailable' for the same integration.
  const dockerBlocked = intg.requires_docker && dockerNotReady
  // B14 D2: same shared ladder the Integrations card uses — see
  // ../lib/integrationBadge.ts — so the two pages can never disagree.
  const badge = integrationBadge({ ...intg, dockerBlocked })
  // Dot only knows 4 statuses (no 'info'); the badge's 'info' states
  // (Installing/Starting/Setup required) read as attention-amber here, same
  // as the sidebar's convention for "needs a look, not a failure".
  const dotStatus = badge.dot === 'info' ? 'warn' : badge.dot
  const box = compact ? 24 : 30
  return (
    <div
      style={{
        display: 'flex',
        alignItems: 'center',
        gap: compact ? 7 : 9,
        padding: compact ? '7px 10px' : '10px 12px',
        background: compact ? 'var(--s0)' : 'var(--s1)',
        border: '1px solid var(--b0)',
        borderRadius: 'var(--rad)',
        opacity: enabled ? 1 : 0.5
      }}
    >
      <div
        style={{
          width: box,
          height: box,
          borderRadius: 'var(--radsm)',
          background: `${col}12`,
          border: `1px solid ${col}22`,
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
          flexShrink: 0
        }}
      >
        <Icon size={compact ? 12 : 14} color={col} />
      </div>
      <div style={{ flex: 1, minWidth: 0 }}>
        <div
          style={{
            fontFamily: 'var(--fh)',
            fontWeight: 600,
            fontSize: compact ? 11 : 12,
            color: 'var(--txt)',
            whiteSpace: 'nowrap',
            overflow: 'hidden',
            textOverflow: 'ellipsis'
          }}
        >
          {name}
        </div>
        <div data-testid={`tile-status-${id}`} style={{ fontFamily: 'var(--fb)', fontSize: compact ? 10 : 11, color: 'var(--t2)' }}>
          {badge.label}
        </div>
      </div>
      <Dot status={dotStatus} />
    </div>
  )
}

export default function Dashboard({
  intgs,
  system,
  showReportingBanner = true,
  minerKey,
  linkedLegacyKeys,
  onNavigateIntegrations
}: DashboardProps) {
  const { rewards } = useRewards()
  const reporting = useReporting()
  const isUnregisteredKey = Boolean(
    reporting?.unregistered_key || reporting?.key_auto_generated_unregistered,
  )
  const legacyConsolidation = summarizeLegacyConsolidation(minerKey, linkedLegacyKeys)
  // G4 review finding 15: same formula as Integrations.tsx's dockerNotReady,
  // so a tile can agree with the card on whether a docker-requiring
  // integration is 'Unavailable' rather than merely 'Not installed'.
  const dockerNotReady = !!system && system.docker !== 'ready'
  // B2 + Discord Bug #7: truthful reporting banner derived from the shared
  // helper so Dashboard and AppShell agree on connectivity diagnostics.
  const pocBanner = showReportingBanner ? derivePocConnectivityBanner(reporting) : null
  const summary = rewards.summary
  // One required integration active earns the full base reward; the second is
  // the largest single boost. Optional integrations earn whether or not a
  // required one is running. "Active" is enabled AND healthy everywhere on this
  // page — counting an enabled-but-unhealthy integration promised a reward the
  // server never pays (E7: "2/2 · 100%" beside a red Fry dVPN card).
  const counts = countActive(intgs)
  const requiredActive = counts.required
  // B22 D2: prefer the summary's own breakdown — the numbers the "Daily
  // Estimate" figure beside this label was actually computed from — over
  // the live list, which polls independently and can be a snapshot newer
  // or older than the summary. Falls back to the live-list computation when
  // the summary has none (older backend / not ready / browser preview).
  const { requiredPct, boostPct: boostPercent, optionalActive, secondRequired } = rewardBreakdown(summary, counts)
  const pct = String(requiredPct)
  // F2: presentation split only — `available`/`pct` above still feed the
  // reward breakdown from the full list, exactly as before. The official tier
  // splits again by reward role, so the two required cards get their own
  // section and the partner grid does not repeat them.
  const { official: officialIntgs, sdk: sdkIntgs } = splitByTier(intgs)
  const { required: requiredIntgs, boost: partnerIntgs } = splitByRewardRole(officialIntgs)
  // Denominators count the cards actually rendered in each section. Excluding
  // unavailable members from the total while still rendering their cards is
  // what produced "COMMUNITY / SDK 3/4 active" above five visible cards (E7).
  const partner = { activeCount: partnerIntgs.filter(isActive).length, availableTotal: partnerIntgs.length }
  const sdk = { activeCount: sdkIntgs.filter(isActive).length, availableTotal: sdkIntgs.length }
  const sdkLine = sdkActiveLine(sdk.activeCount)
  const slotHits = rewards.slots.filter((s) => s.done).length
  // Cold-cache guard: a summary can exist before the PoC-loop's first tick
  // has warmed base_reward/stake data. Rendering those fields as if real
  // (1.0x multiplier, 0.00 base) misleads the user — show placeholders
  // instead until both readiness flags are true (see deriveRewardDisplay).
  const {
    estimated,
    rewardToken,
    rewardAsa,
    baseReward,
    stakeMultiplierLabel,
    tokens,
    isMultiToken,
    estimatedSummary,
    baseSummary
  } = deriveRewardDisplay(summary)
  return (
    <div
      className="sc"
      style={{
        padding: '20px 24px',
        display: 'flex',
        flexDirection: 'column',
        gap: 16,
        overflowY: 'auto',
        height: '100%'
      }}
    >
      {pocBanner && (
        <div
          role="alert"
          data-testid="dashboard-poc-connectivity-banner"
          style={{
            padding: '10px 14px',
            background: pocBanner.severity === 'error' ? 'var(--red)18' : 'var(--amb)18',
            border: `1px solid ${pocBanner.severity === 'error' ? 'var(--red)40' : 'var(--amb)40'}`,
            borderRadius: 'var(--rad)',
            fontFamily: 'var(--fb)',
            fontSize: 12,
            color: pocBanner.severity === 'error' ? 'var(--red)' : 'var(--amb)'
          }}
        >
          <strong>{pocBanner.headline}.</strong>{' '}
          {condenseError(pocBanner.detail)}
          {pocBanner.remediation && (
            <div style={{ marginTop: 4, color: 'var(--txt)', fontWeight: 500 }}>
              {pocBanner.remediation}
            </div>
          )}
        </div>
      )}
      {legacyConsolidation && (
        <div
          data-testid="dashboard-legacy-consolidation"
          style={{
            padding: '10px 14px',
            background: 'var(--s2)',
            border: '1px solid var(--b1)',
            borderRadius: 'var(--rad)',
            fontFamily: 'var(--fb)',
            fontSize: 12,
            color: 'var(--t1)',
            display: 'flex',
            flexDirection: 'column',
            gap: 6
          }}
        >
          <div style={{ fontWeight: 600, color: 'var(--txt)' }}>{legacyConsolidation.headline}</div>
          <div>{legacyConsolidation.guidance}</div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
            {legacyConsolidation.mappings.map((m) => (
              <span
                key={m.legacyKey}
                style={{
                  fontFamily: 'var(--fm)',
                  fontSize: 10,
                  padding: '2px 7px',
                  borderRadius: 'var(--radsm)',
                  background: 'var(--s1)',
                  border: '1px solid var(--b0)',
                  color: m.isActivePrimary ? 'var(--teal)' : 'var(--t2)'
                }}
              >
                {m.prefix} → {m.femTwin ?? m.legacyKey}
                {m.isActivePrimary ? ' (active)' : ' (consolidated)'}
              </span>
            ))}
          </div>
        </div>
      )}
      <div style={{ display: 'flex', gap: 12, flexWrap: 'wrap' }}>
        <StatCard
          Icon={Puzzle}
          label="Required Active"
          value={`${requiredActive} / ${REQUIRED_INTEGRATIONS.length}`}
          sub={`${pct}% base + ${boostPercent}% boost`}
          sub2={sdkLine ?? undefined}
          accent="var(--teal)"
        />
        <StatCard
          Icon={Coins}
          label="Daily Estimate"
          value={isUnregisteredKey ? '0.00' : estimated}
          sub={
            isUnregisteredKey
              ? 'UNREGISTERED KEY — NOT EARNING'
              : isMultiToken
                ? `${rewardToken} primary · ${tokens.length} simultaneous tokens`
                : rewardAsa && rewardAsa !== '—'
                  ? `${rewardToken} (ASA ${rewardAsa})`
                  : rewardToken
          }
          sub2={!isUnregisteredKey && isMultiToken ? estimatedSummary : undefined}
          accent={isUnregisteredKey ? 'var(--red)' : 'var(--amb)'}
        />
        <StatCard Icon={Activity} label="PoC Score" value={isUnregisteredKey ? '0.000' : (slotHits / 144).toFixed(3)} sub={isUnregisteredKey ? '0 / 144 (unregistered key)' : `${slotHits} / 144 slot hits today`} accent="var(--red)" />
      </div>

      <div
        data-testid="dashboard-optional-disclosure"
        style={{
          background: 'var(--s1)',
          border: '1px solid var(--b0)',
          borderLeft: '3px solid var(--blu)',
          borderRadius: 'var(--rad)',
          padding: '10px 14px',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 12,
          flexWrap: 'wrap'
        }}
      >
        <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8, flex: 1, minWidth: 220 }}>
          <Info size={13} color="var(--blu)" style={{ flexShrink: 0, marginTop: 2 }} />
          <span style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t1)', lineHeight: 1.5 }}>
            {INTEGRATIONS_DISCLOSURE.shortNote}
          </span>
        </div>
        {onNavigateIntegrations && (
          <button
            type="button"
            onClick={onNavigateIntegrations}
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: 4,
              background: 'none',
              border: 'none',
              padding: 0,
              cursor: 'pointer',
              fontFamily: 'var(--fb)',
              fontSize: 11,
              fontWeight: 600,
              color: 'var(--teal)',
              flexShrink: 0
            }}
          >
            Manage in Integrations <ArrowRight size={11} />
          </button>
        )}
      </div>

      {intgs.length === 0 ? (
        <div>
          <Lbl sx={{ marginBottom: 9 }}>Integration Status</Lbl>
          <EmptyState message="No integration data" />
        </div>
      ) : (
        <>
          <div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 9, marginBottom: 9 }}>
              <Lbl>Required Integrations</Lbl>
              <TierBadge kind="required" />
              <span style={{ fontFamily: 'var(--fm)', fontSize: 11, color: 'var(--t2)' }}>
                {requiredActive}/{REQUIRED_INTEGRATIONS.length} active
              </span>
            </div>
            <div style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t1)', marginBottom: 8 }}>
              One required active = full base reward · both active = +
              {Math.round(SECOND_REQUIRED_BOOST * 100)}% boost
            </div>
            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill,minmax(185px,1fr))', gap: 8 }}>
              {requiredIntgs.map((i) => (
                <MiniCard key={i.id} intg={i} compact={false} dockerNotReady={dockerNotReady} />
              ))}
            </div>
          </div>

          <div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 9, marginBottom: 9 }}>
              <Lbl>Official Partners</Lbl>
              <TierBadge kind="official" />
              <span style={{ fontFamily: 'var(--fm)', fontSize: 11, color: 'var(--t2)' }}>
                {partner.activeCount}/{partner.availableTotal} active
              </span>
            </div>
            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill,minmax(185px,1fr))', gap: 8 }}>
              {partnerIntgs.map((i) => (
                <MiniCard key={i.id} intg={i} compact={false} dockerNotReady={dockerNotReady} />
              ))}
            </div>
          </div>

          {sdkIntgs.length > 0 && (
            <div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 9, marginBottom: 7, flexWrap: 'wrap' }}>
                <Lbl>Community / SDK</Lbl>
                <TierBadge kind="experimental" />
                <span style={{ fontFamily: 'var(--fm)', fontSize: 11, color: 'var(--t2)' }}>
                  {sdk.activeCount}/{sdk.availableTotal} active
                </span>
              </div>
              <div
                style={{
                  fontFamily: 'var(--fb)',
                  fontSize: 11,
                  color: 'var(--t1)',
                  display: 'flex',
                  alignItems: 'center',
                  gap: 4,
                  marginBottom: 8
                }}
              >
                <MessageCircle size={11} style={{ flexShrink: 0 }} /> {SDK_REPORT_LINE}
              </div>
              <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill,minmax(160px,1fr))', gap: 7 }}>
                {sdkIntgs.map((i) => (
                  <MiniCard key={i.id} intg={i} compact dockerNotReady={dockerNotReady} />
                ))}
              </div>
            </div>
          )}
        </>
      )}

      <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 12 }}>
        <div
          style={{
            background: 'var(--s1)',
            border: '1px solid var(--b0)',
            borderRadius: 'var(--rad)',
            padding: '14px 16px'
          }}
        >
          <div
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              marginBottom: 10
            }}
          >
            <div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <div style={{ fontFamily: 'var(--fh)', fontWeight: 600, fontSize: 12, color: 'var(--txt)' }}>PoC Slots</div>
                <span
                  data-testid="poc-slots-tz"
                  style={{
                    fontFamily: 'var(--fm)',
                    fontSize: 9,
                    color: 'var(--t2)',
                    background: 'var(--s3)',
                    padding: '1px 5px',
                    borderRadius: 'var(--radsm)'
                  }}
                >
                  00h–23h UTC
                </span>
              </div>
              <div style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t2)' }}>Today · 144 slots</div>
              {isUnregisteredKey && (
                <div style={{ fontFamily: 'var(--fb)', fontSize: 10, color: 'var(--red)', marginTop: 2 }}>
                  Unregistered key — slots not accepted
                </div>
              )}
            </div>
            <span style={{ fontFamily: 'var(--fm)', fontSize: 11, color: isUnregisteredKey ? 'var(--red)' : 'var(--teal)' }}>
              {isUnregisteredKey ? '0/144' : `${slotHits}/144`}
            </span>
          </div>
          <PoCGrid slots={isUnregisteredKey ? rewards.slots.map(() => ({ done: false, pass: null })) : rewards.slots} />
          <div style={{ display: 'flex', justifyContent: 'space-between' }}>
            {['00:00', '06:00', '12:00', '18:00', '23:50'].map((t) => (
              <span key={t} style={{ fontFamily: 'var(--fm)', fontSize: 8, color: 'var(--t2)' }}>{t}</span>
            ))}
          </div>
        </div>

        <div
          style={{
            background: 'var(--s1)',
            border: '1px solid var(--b0)',
            borderRadius: 'var(--rad)',
            padding: '14px 16px'
          }}
        >
          <div
            style={{
              fontFamily: 'var(--fh)',
              fontWeight: 600,
              fontSize: 12,
              color: 'var(--txt)',
              marginBottom: 12
            }}
          >
            Reward Breakdown
          </div>
          <div style={{ marginBottom: 12 }}>
            <div style={{ display: 'flex', justifyContent: 'space-between', marginBottom: 4 }}>
              <span style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t1)' }}>Required active</span>
              <span style={{ fontFamily: 'var(--fm)', fontSize: 11, color: 'var(--teal)' }}>{activeFraction(requiredActive, 2)}</span>
            </div>
            <div style={{ height: 4, background: 'var(--b1)', borderRadius: 2, overflow: 'hidden' }}>
              <div
                style={{
                  height: '100%',
                  width: '100%',
                  transform: `scaleX(${requiredPct / 100})`,
                  transformOrigin: 'left',
                  background: 'var(--teal)',
                  borderRadius: 2,
                  transition: 'transform .5s ease'
                }}
              />
            </div>
          </div>
          <Divider sx={{ marginBottom: 10 }} />
          {isMultiToken && (
            <div
              data-testid="dashboard-multi-token-breakdown"
              style={{
                background: 'var(--s0)',
                border: '1px solid var(--b0)',
                borderRadius: 'var(--radsm)',
                padding: '8px 10px',
                marginBottom: 10,
                display: 'flex',
                flexDirection: 'column',
                gap: 5
              }}
            >
              <div style={{ fontFamily: 'var(--fh)', fontWeight: 600, fontSize: 10, color: 'var(--t2)', letterSpacing: '.04em', textTransform: 'uppercase' }}>
                Simultaneous tokens ({tokens.length})
              </div>
              {tokens.map((t, idx) => (
                <div key={`${t.name}-${t.asaId}-${idx}`} style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', gap: 8 }}>
                  <span style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t1)' }}>
                    <strong style={{ color: 'var(--txt)' }}>{t.name}</strong>
                    {t.asaId ? <span style={{ fontFamily: 'var(--fm)', fontSize: 10, color: 'var(--t2)' }}> · ASA {t.asaId}</span> : null}
                  </span>
                  <span style={{ fontFamily: 'var(--fm)', fontSize: 11, color: isUnregisteredKey ? 'var(--red)' : 'var(--teal)', whiteSpace: 'nowrap' }}>
                    {isUnregisteredKey ? '0.00' : t.estimatedDaily} {t.name}/day
                  </span>
                </div>
              ))}
            </div>
          )}
          {[
            ['Base reward', baseReward === '—' ? '—' : isMultiToken ? baseSummary : `${baseReward} ${rewardToken}`, 'var(--txt)'],
            ['Staking mult', stakeMultiplierLabel, 'var(--teal)'],
            ['Required proportion', `${requiredPct}%`, 'var(--txt)'],
            [
              'Second required boost',
              secondRequired ? `+${Math.round(SECOND_REQUIRED_BOOST * 100)}%` : '—',
              secondRequired ? 'var(--teal)' : 'var(--t1)'
            ],
            [
              'Boost',
              `+${boostPercent}% (${optionalActive} optional active)`,
              'var(--teal)'
            ],
            ['BYOD factor', '1.0×', 'var(--t1)']
          ].map(([l, v, c]) => (
            <div key={l as string} style={{ display: 'flex', justifyContent: 'space-between', gap: 8, marginBottom: 6 }}>
              <span style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t2)', flexShrink: 0 }}>{l as string}</span>
              <span style={{ fontFamily: 'var(--fm)', fontSize: 11, color: c as string, textAlign: 'right' }}>{v as string}</span>
            </div>
          ))}
          <Divider sx={{ margin: '8px 0' }} />
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
            <span style={{ fontFamily: 'var(--fh)', fontWeight: 700, fontSize: 12, color: 'var(--txt)' }}>Yesterday</span>
            <span style={{ fontFamily: 'var(--fm)', fontSize: 14, color: 'var(--teal)' }}>—</span>
          </div>
        </div>
      </div>
    </div>
  )
}
