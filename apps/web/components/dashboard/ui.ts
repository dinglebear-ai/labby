/** Toggles, table wrappers, list rows (radius-2). */
export const DASH_CONTROL = 'rounded-aurora-2'
/** Pills, hover rows, icon tiles, chips — the smallest elements (radius-1). */
export const DASH_INNER = 'rounded-aurora-1'
/** Secondary metric number (drawer + panel stats). Apply a color class alongside. */
export const DASH_METRIC_SM = 'font-display text-[19px] leading-none font-extrabold tabular-nums'

/**
 * Pill-toggle tone driven by Aurora tokens, so it reads in light AND dark.
 * Flat, where the shared `pillTone` helper has a lifted fill.
 */
export function dashPill(active: boolean): string {
  return active
    ? 'border-aurora-accent-primary/45 bg-[color-mix(in_srgb,var(--aurora-accent-primary)_16%,transparent)] text-aurora-text-primary'
    : 'border-transparent text-aurora-text-muted hover:text-aurora-text-primary'
}
