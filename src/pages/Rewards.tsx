import { Coins, Shield, TrendingUp } from 'lucide-react'
import Lbl from '../components/primitives/Lbl'
import StatCard from '../components/StatCard'
import Tag from '../components/primitives/Tag'
import { formatRewardTokens, formatRewardWithToken } from '../lib/formatReward'
import { GATES } from '../lib/integrationMeta'
import { useRewards, type HourlyGates } from '../hooks/useRewards'
import { deriveRewardDisplay, sanitizeNonNegative, stakeSubtitle } from '../lib/rewardReadiness'

export default function Rewards() {
  const { rewards } = useRewards()
  const { rows, hourlyGates, summary } = rewards
  // Cold-cache guard (mirrors Dashboard.tsx): don't show a placeholder
  // base_reward/stake_multiplier as if it were confirmed data.
  const {
    estimated,
    rewardToken,
    baseReward: fullDayEst,
    stakeMultiplierLabel,
    stakeLabel,
    tokens,
    isMultiToken,
    estimatedSummary,
    baseSummary
  } = deriveRewardDisplay(summary)
  const totalEarned = rows.reduce((sum, r) => sum + sanitizeNonNegative(r.reward), 0).toFixed(2)
  const multiTokenTotals = isMultiToken
    ? tokens.map((t) => ({
        name: t.name,
        asa_id: t.asaId,
        amount: rows.reduce((sum, r) => {
          const match = r.rewardTokens?.find((rt) => rt.name === t.name && rt.asa_id === t.asaId)
          return sum + sanitizeNonNegative(match?.amount)
        }, 0)
      }))
    : []
  const multiTokenTotalsSummary = isMultiToken ? formatRewardTokens(multiTokenTotals) : undefined
  // B22 D3: "Full Day Est." is base_reward — no multipliers — so its caption
  // must say that, not "at full proportion" (which reads as if the stake
  // multiplier were already applied). sub2 reconciles it with the actual
  // "Now:" estimate (the same figure Dashboard's Daily Estimate shows), so
  // the two pages' daily figures have an on-screen relationship.
  const integrationPct =
    summary?.integration_multiplier !== undefined
      ? Math.round(sanitizeNonNegative(summary.integration_multiplier) * 100)
      : null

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
      <div style={{ display: 'flex', gap: 12, flexWrap: 'wrap' }}>
        <StatCard
          Icon={Coins}
          label="Total Earned"
          value={totalEarned}
          sub={isMultiToken ? `${rewardToken} primary (${tokens.length} tokens)` : `${rewardToken} lifetime`}
          sub2={isMultiToken && multiTokenTotalsSummary !== '—' ? multiTokenTotalsSummary : undefined}
          accent="var(--teal)"
        />
        <StatCard
          Icon={TrendingUp}
          label="Full Day Est."
          value={fullDayEst}
          sub={
            fullDayEst === '—'
              ? '—'
              : isMultiToken
                ? `${baseSummary} base, before the ${stakeMultiplierLabel} stake multiplier`
                : `${rewardToken} base, before the ${stakeMultiplierLabel} stake multiplier`
          }
          sub2={estimated === '—' ? undefined : `Now: ${isMultiToken ? estimatedSummary : `${estimated} ${rewardToken}`}/day${integrationPct === null ? '' : ` at ${integrationPct}% of full`}`}
          accent="var(--amb)"
        />
        <StatCard Icon={Shield} label="Staking Tier" value={stakeMultiplierLabel} sub={stakeSubtitle(stakeLabel)} accent="var(--red)" />
      </div>

      {isMultiToken && (
        <div
          data-testid="rewards-multi-token-panel"
          style={{
            background: 'var(--s1)',
            border: '1px solid var(--b0)',
            borderRadius: 'var(--rad)',
            padding: '12px 16px'
          }}
        >
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 10 }}>
            <div style={{ fontFamily: 'var(--fh)', fontWeight: 700, fontSize: 12, color: 'var(--txt)' }}>
              Simultaneous Multi-Token Rewards
            </div>
            <Tag v="info">{tokens.length} tokens active</Tag>
          </div>
          <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(175px, 1fr))', gap: 10 }}>
            {tokens.map((t, idx) => (
              <div
                key={`${t.name}-${t.asaId}-${idx}`}
                style={{
                  background: 'var(--s0)',
                  border: '1px solid var(--b0)',
                  borderRadius: 'var(--radsm)',
                  padding: '10px 12px'
                }}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', gap: 6, marginBottom: 4 }}>
                  <span style={{ fontFamily: 'var(--fh)', fontWeight: 700, fontSize: 13, color: 'var(--teal)' }}>{t.name}</span>
                  {t.asaId && (
                    <span style={{ fontFamily: 'var(--fm)', fontSize: 10, color: 'var(--t2)' }}>ASA {t.asaId}</span>
                  )}
                </div>
                <div style={{ fontFamily: 'var(--fm)', fontSize: 15, fontWeight: 500, color: 'var(--txt)' }}>
                  {t.estimatedDaily} {t.name}/day
                </div>
                <div style={{ fontFamily: 'var(--fb)', fontSize: 10, color: 'var(--t2)', marginTop: 2 }}>
                  Base: {t.baseAmount} {t.name}/day
                </div>
              </div>
            ))}
          </div>
        </div>
      )}

      <div
        style={{
          background: 'var(--s1)',
          border: '1px solid var(--b0)',
          borderRadius: 'var(--rad)',
          overflow: 'hidden'
        }}
      >
        <div
          style={{
            padding: '11px 16px',
            borderBottom: '1px solid var(--b0)',
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center'
          }}
        >
          <div style={{ fontFamily: 'var(--fh)', fontWeight: 700, fontSize: 13, color: 'var(--txt)' }}>Reward History</div>
          <Tag v="info">Epoch 1 live</Tag>
        </div>
        <table style={{ width: '100%', borderCollapse: 'collapse', fontSize: 13 }}>
          <thead>
            <tr style={{ background: 'var(--s0)' }}>
              {['Date', 'Reward', 'Slots', 'Factor', 'Status'].map((h) => (
                <th key={h} style={{ padding: '7px 14px', textAlign: 'left', borderBottom: '1px solid var(--b0)' }}>
                  <Lbl>{h}</Lbl>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((r, i) => {
              const hasPositiveMultiTokens = Boolean(
                r.rewardTokens &&
                  r.rewardTokens.length > 1 &&
                  r.rewardTokens.some((t) => sanitizeNonNegative(t.amount) > 0)
              )
              const cleanReward = sanitizeNonNegative(r.reward)
              const hasReward = hasPositiveMultiTokens || cleanReward > 0
              return (
                <tr
                  key={r.date}
                  className="rr"
                  style={{
                    borderBottom: '1px solid var(--b0)',
                    background: i % 2 ? 'var(--s0)' : 'transparent',
                    transition: 'background .12s'
                  }}
                >
                  <td style={{ padding: '10px 14px', fontFamily: 'var(--fb)', color: 'var(--txt)' }}>{r.date}</td>
                  <td
                    style={{
                      padding: '10px 14px',
                      fontFamily: 'var(--fm)',
                      fontSize: 13,
                      color: hasReward ? 'var(--teal)' : 'var(--t2)',
                      fontWeight: hasReward ? 500 : 400
                    }}
                  >
                    {hasPositiveMultiTokens
                      ? formatRewardTokens(r.rewardTokens)
                      : cleanReward > 0
                        ? formatRewardWithToken(r.reward, rewardToken)
                        : '—'}
                  </td>
                  <td
                    style={{
                      padding: '10px 14px',
                      fontFamily: 'var(--fm)',
                      fontSize: 13,
                      color: 'var(--t1)'
                    }}
                  >
                    {r.slots}/144
                  </td>
                  <td
                    style={{
                      padding: '10px 14px',
                      fontFamily: 'var(--fm)',
                      fontSize: 13,
                      color: 'var(--t2)'
                    }}
                  >
                    {r.factor.toFixed(3)}
                  </td>
                  <td style={{ padding: '10px 14px' }}>
                    {r.status === 'paid' ? <Tag v="paid">Paid</Tag> : <Tag v="def">No data</Tag>}
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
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
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center',
            marginBottom: 12
          }}
        >
          <div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <div style={{ fontFamily: 'var(--fh)', fontWeight: 600, fontSize: 12, color: 'var(--txt)' }}>PoC Heatmap — 6 gates × 24 hours</div>
              <span
                data-testid="poc-heatmap-tz"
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
            <div style={{ fontFamily: 'var(--fb)', fontSize: 11, color: 'var(--t2)' }}>Today · {GATES.join(' · ')}</div>
          </div>
          <div style={{ display: 'flex', gap: 10 }}>
            {[
              ['pass', 'var(--teal)', 1],
              ['pending', 'var(--b0)', 0.25]
            ].map(([l, c, o]) => (
              <div key={l as string} style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                <div style={{ width: 7, height: 7, background: c as string, borderRadius: 1, opacity: o as number }} />
                <span style={{ fontFamily: 'var(--fb)', fontSize: 10, color: 'var(--t2)' }}>{l}</span>
              </div>
            ))}
          </div>
        </div>
        <div style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
          {GATES.map((g) => {
            const gateKey = (g === 'mac' ? 'mac_match' : g) as keyof HourlyGates
            return (
              <div key={g} style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                <div style={{
                  width: 32,
                  fontFamily: 'var(--fm)',
                  fontSize: 8,
                  color: 'var(--t2)',
                  textAlign: 'right',
                  flexShrink: 0
                }}>
                  {g}
                </div>
                <div style={{ display: 'grid', gridTemplateColumns: 'repeat(24,1fr)', gap: 2, flex: 1 }}>
                  {Array.from({ length: 24 }, (_, h) => {
                    const hour = hourlyGates[h]
                    const pass = hour ? hour[gateKey] : false
                    return (
                      <div
                        key={`${g}-${h}`}
                        title={`${g} · ${String(h).padStart(2, '0')}:00–${String(h).padStart(2, '0')}:59 UTC — ${pass ? 'pass' : 'pending'}`}
                        style={{
                          height: 10,
                          borderRadius: 1,
                          background: !pass ? 'var(--b0)' : 'var(--teal)',
                          opacity: !pass ? 0.25 : 1
                        }}
                      />
                    )
                  })}
                </div>
              </div>
            )
          })}
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 4, marginTop: 4 }}>
          <div style={{ width: 32, flexShrink: 0 }} />
          <div style={{ display: 'grid', gridTemplateColumns: 'repeat(24,1fr)', gap: 2, flex: 1 }}>
            {Array.from({ length: 24 }, (_, h) => (
              <div
                key={h}
                style={{
                  fontFamily: 'var(--fm)',
                  fontSize: 7,
                  color: 'var(--t2)',
                  textAlign: 'center'
                }}
              >
                {h % 6 === 0 ? `${String(h).padStart(2, '0')}h` : ''}
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  )
}
