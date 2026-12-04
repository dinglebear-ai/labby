import type { ReactNode } from 'react'
import { Settings as SettingsIcon } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { SettingsPageStrip } from '@/components/orbit/pages/settings/settings-nav'
import { DraftStaleBanner } from '@/components/settings/DraftStaleBanner'

/**
 * The Orbit Settings space: the prototype's page pills, then the open page
 * (its head, an optional banner, and setting-row cards).
 */
export default function SettingsLayout({
  children,
}: {
  children: ReactNode
}): React.ReactElement {
  return (
    <div className="orbit-page" data-settings-page>
      <AppHeader icon={<SettingsIcon size={18} strokeWidth={1.7} />} breadcrumbs={[{ label: 'Settings' }]} />
      <SettingsPageStrip />
      <DraftStaleBanner />
      {children}
    </div>
  )
}
