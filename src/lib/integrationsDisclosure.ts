/**
 * Canonical transparency disclosure for optional third-party integrations.
 *
 * Single source of truth imported by Integrations, Onboarding (Step2Review),
 * Settings, and Dashboard so every user-facing surface stays clear, factual,
 * transparent, and consistent.
 */

export const CORE_INTEGRATION_NAMES = ['Olostep', 'Fry dVPN'] as const

export const INTEGRATIONS_DISCLOSURE_TITLE = 'Optional Third-Party Integrations'

export const INTEGRATIONS_DISCLOSURE_BODY =
  'Third-party integrations outside of Olostep and Fry dVPN are optional. ' +
  'Fry Networks includes them purely as a convenience so you can earn additional tokens from one place without having to separately download, install, and configure each third-party app yourself. ' +
  "In some cases, you can earn more by directly running each third-party integration's own native software. " +
  "Olostep and Fry dVPN are Fry's core integrations, and optional third-party integrations can be left off at any time."

export const INTEGRATIONS_DISCLOSURE_SHORT =
  "Olostep and Fry dVPN are Fry's core integrations. Other third-party integrations are optional conveniences to earn from one place and can be left off at any time — in some cases, you can earn more by directly running their own native software."

export interface IntegrationsDisclosureContent {
  readonly title: string
  readonly body: string
  readonly shortNote: string
  readonly coreIntegrations: readonly string[]
  readonly bullets: readonly string[]
}

export const INTEGRATIONS_DISCLOSURE: IntegrationsDisclosureContent = {
  title: INTEGRATIONS_DISCLOSURE_TITLE,
  body: INTEGRATIONS_DISCLOSURE_BODY,
  shortNote: INTEGRATIONS_DISCLOSURE_SHORT,
  coreIntegrations: CORE_INTEGRATION_NAMES,
  bullets: [
    "Olostep and Fry dVPN are Fry's core integrations; all other third-party integrations are optional and can be left off at any time.",
    'Fry Networks includes optional third-party integrations as a convenience so you can earn additional tokens from one place without separately downloading, installing, and configuring each app.',
    "In some cases, you can earn more by directly running each third-party integration's own native software.",
  ],
}
