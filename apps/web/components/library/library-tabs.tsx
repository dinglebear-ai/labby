'use client'

import { Archive, Box, FileCode2, Wrench } from 'lucide-react'

/**
 * Library umbrella pages. The four primary tabs render; `skills` is the
 * Skills page under the same Library hero, which highlights no primary tab.
 */
type LibrarySection = 'artifacts' | 'loadouts' | 'snippets' | 'skills' | 'tools'

const LIBRARY_TABS = [
  ['artifacts', '/library', 'Artifacts', Box, 'var(--aurora-text-primary)'],
  ['loadouts', '/loadouts', 'Loadouts', Archive, 'var(--aurora-accent-primary)'],
  ['snippets', '/snippets', 'Snippets', FileCode2, 'var(--aurora-accent-strong)'],
  ['tools', '/tools', 'Tools', Wrench, 'var(--aurora-warn)'],
] as const

function formatLibraryCount(value: number | undefined) {
  if (value === undefined) return '—'
  return value >= 1000 ? `${Math.round(value / 100) / 10}K` : String(value)
}

/**
 * The Library section nav, rendered as a hero footer. Every section reserves a
 * count pill; unknown live counts render as `—` rather than disappearing and
 * shifting the tab geometry.
 */
export function LibraryTabs({ active, counts = {} }: { active: LibrarySection; counts?: Partial<Record<LibrarySection, number>> }) {
  return <nav aria-label="Library sections" data-library-tabs="1" className="aurora-scrollbar flex max-w-full gap-0.5 overflow-x-auto rounded-b-aurora-3 border-t border-aurora-border-subtle bg-aurora-control-surface" style={{ height: 40, paddingInline: 16 }}>
    {LIBRARY_TABS.map(([id, href, label, Icon, color]) => <a key={id} href={href} aria-current={active === id ? 'page' : undefined} className="inline-flex shrink-0 items-center whitespace-nowrap border-b-2 border-transparent font-semibold text-aurora-text-muted transition-colors hover:text-aurora-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary aria-[current=page]:border-aurora-accent-primary aria-[current=page]:text-aurora-text-primary" style={{ height: 39, gap: 7, paddingInline: 12, fontSize: 13 }}>
      <Icon aria-hidden="true" style={{ color, width: 14, height: 14 }} />{label}
      <span title={counts[id] === undefined ? 'Count unavailable for the current authority' : undefined} className={`inline-flex items-center justify-center rounded-[5px] border font-bold tabular-nums ${active === id ? 'border-aurora-accent-primary bg-aurora-selected-bg text-aurora-accent-strong' : 'border-aurora-border-default bg-aurora-page-bg text-aurora-text-muted'}`} style={{ height: 18, minWidth: 22, paddingInline: 5, fontSize: 10 }}>{formatLibraryCount(counts[id])}</span>
    </a>)}
  </nav>
}
