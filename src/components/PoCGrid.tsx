import type { PocSlotUi } from '../lib/types'

interface PoCGridProps {
  slots: PocSlotUi[]
}

/**
 * Format an explicit UTC time-range tooltip for a 10-minute PoC slot (0..143)
 * so users in non-UTC timezones see the exact UTC window each bar represents.
 */
export function formatPocSlotTooltip(slotIndex: number, done: boolean, pass: boolean | null): string {
  const clamped = Math.max(0, Math.min(143, Math.floor(slotIndex)))
  const startMinutes = clamped * 10
  const endMinutes = startMinutes + 9
  const fmt = (mins: number) =>
    `${String(Math.floor(mins / 60)).padStart(2, '0')}:${String(mins % 60).padStart(2, '0')}`
  const status = !done ? 'pending' : pass ? 'pass' : 'fail'
  return `Slot ${clamped} (${fmt(startMinutes)}–${fmt(endMinutes)} UTC): ${status}`
}

export default function PoCGrid({ slots }: PoCGridProps) {
  return (
    <div
      data-slot-tz="UTC"
      style={{ display: 'grid', gridTemplateColumns: 'repeat(24,1fr)', gap: 2, marginBottom: 5 }}
    >
      {slots.map(({ done, pass }, i) => (
        <div
          key={i}
          title={formatPocSlotTooltip(i, done, pass)}
          style={{
            height: 8,
            borderRadius: 1,
            background: !done ? 'var(--b0)' : pass ? 'var(--teal)' : 'var(--red)',
            opacity: !done ? 0.25 : 1
          }}
        />
      ))}
    </div>
  )
}
