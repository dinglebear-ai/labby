import Link from 'next/link'

import type { SettingsFieldSpec } from '@/lib/api/setup-client'

const LINE = { display: 'block', marginTop: 4 } as const

/** What Labby says about a setting besides its description: one case, what a change does, and where to look next. */
export function SettingsExplanation({ field, related }: {
  field: SettingsFieldSpec
  /** The setting to look at next, and where it is. */
  related?: { label: string; href: string }
}) {
  return (
    <>
      {field.for_example ? <span style={LINE}>For example: {field.for_example}</span> : null}
      {field.effect ? <span style={{ ...LINE, color: 'var(--aurora-text-primary)' }}>{field.effect}</span> : null}
      {related ? <span style={LINE}>See also: <Link href={related.href} className="underline">{related.label}</Link></span> : null}
    </>
  )
}
