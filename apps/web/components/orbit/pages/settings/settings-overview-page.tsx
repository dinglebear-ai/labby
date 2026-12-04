'use client'

import { SettingsOverviewCards, useSettingsOverviewSnapshot } from '@/components/settings/SettingsOverview'
import { SettingsPageHead } from './settings-nav'
import { useReadinessState } from './use-readiness'

/** Settings › Overview: the prototype's summary rows for this gateway. */
export function SettingsOverviewPage(): React.ReactElement {
  const snapshot = useSettingsOverviewSnapshot()
  const readiness = useReadinessState()
  const verified = readiness?.checks.filter((check) => check.status === 'verified').length ?? 0
  return (
    <>
      <SettingsPageHead />
      <SettingsOverviewCards
        snapshot={snapshot}
        readiness={readiness ? { verified, total: readiness.checks.length, ready: readiness.ready } : undefined}
      />
    </>
  )
}
