export interface LegacyKeyMapping {
  legacyKey: string
  prefix: string
  roleLabel: string
  femTwin: string | null
  isActivePrimary: boolean
}

export interface LegacyConsolidationSummary {
  headline: string
  guidance: string
  activeFemKey: string | null
  mappings: LegacyKeyMapping[]
}

export const CONSOLIDATION_BANNER_COPY =
  'Fry Edge Miner consolidates all PC workloads (RDN/Diiisco, Olostep/AEM, FryVPN, and partner/SDK integrations) under 1 active FEM- key per physical PC. Toggle integrations here rather than running separate legacy keys on the same machine.'

const ROLE_BY_PREFIX: Record<string, string> = {
  RDN: 'Compute Node (Diiisco / RDN)',
  AEM: 'AI / Olostep Miner (AEM)',
  BM: 'Bandwidth Miner (Mysterium / BM)',
  SDN: 'Storage Decentralization Node (Space Acres)',
  SVN: 'Storage Validator Node (Space Acres)',
  HWM: 'Hardware Weather Miner (HWM)',
  OSM: 'Outdoor Satellite Miner (OSM)',
}

export function deriveFemTwinFromLegacy(legacyKey: string): string | null {
  const trimmed = legacyKey.trim()
  const dashIdx = trimmed.indexOf('-')
  if (dashIdx <= 0) return null
  const body = trimmed.slice(dashIdx + 1)
  if (!/^[A-Za-z0-9]{32}$/.test(body)) return null
  return `FEM-${body}`
}

/**
 * R40: Summarize detected/linked same-PC legacy keys (e.g., RDN + Olostep/AEM + AI)
 * under the FEM single-key-per-PC consolidation architecture.
 */
export function summarizeLegacyConsolidation(
  activeFemKey: string | null | undefined,
  linkedLegacyKeys: ReadonlyArray<string> | null | undefined,
): LegacyConsolidationSummary | null {
  if (!linkedLegacyKeys || linkedLegacyKeys.length === 0) return null
  const cleanActive = activeFemKey?.trim() || null
  const seen = new Set<string>()
  const mappings: LegacyKeyMapping[] = []

  for (const raw of linkedLegacyKeys) {
    const key = raw.trim()
    if (!key || seen.has(key)) continue
    seen.add(key)
    const prefix = key.split('-')[0].toUpperCase()
    const femTwin = deriveFemTwinFromLegacy(key)
    mappings.push({
      legacyKey: key,
      prefix,
      roleLabel: ROLE_BY_PREFIX[prefix] ?? `Legacy ${prefix} Miner`,
      femTwin,
      isActivePrimary: Boolean(cleanActive && femTwin && femTwin === cleanActive),
    })
  }

  if (mappings.length === 0) return null

  return {
    headline: `Same-PC Legacy Keys Consolidated Under 1 Active FEM- Key (${mappings.length} detected)`,
    guidance:
      'Fry Edge Miner consolidates RDN, Olostep/AEM, FryVPN, and partner workloads under 1 active FEM- key per physical PC. Sibling migrated legacy keys on dashboard.frynetworks.com stay Inactive by design unless moved to separate PCs.',
    activeFemKey: cleanActive,
    mappings,
  }
}
