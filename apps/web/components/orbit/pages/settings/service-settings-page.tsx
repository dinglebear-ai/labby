'use client'

import { OrbitBadge } from '@/components/orbit/orbit-page'
import { connectionAge, useOverviewRuntime } from '@/components/dashboard/runtime-panels'
import { SettingsCard, SettingsRow, SettingsValue } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from './settings-nav'

/** Settings › Service and updates: the running process from the health endpoint. */
export function ServiceSettingsPage(): React.ReactElement {
  const { health } = useOverviewRuntime()
  const data = health.data
  const status = data?.status
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Service">
        <SettingsRow
          label="Service"
          description="The Labby that answers this page."
          control={
            health.error ? <OrbitBadge tone="error">Unreachable</OrbitBadge>
              : !data ? <SettingsValue>{health.isLoading ? 'Checking…' : 'Not reported'}</SettingsValue>
                : <OrbitBadge tone={status === 'ok' || status === 'healthy' ? 'success' : 'warn'}>{status ?? 'unknown'}</OrbitBadge>
          }
        />
        <SettingsRow label="Process" description="Its process number on the computer that runs Labby." control={<SettingsValue>{data?.pid ?? 'Not reported'}</SettingsValue>} />
        <SettingsRow label="Uptime" description="Time since the process started." control={<SettingsValue>{typeof data?.uptime_s === 'number' ? connectionAge(data.uptime_s) : 'Not reported'}</SettingsValue>} />
        <SettingsRow label="Mode" description="How Labby is running." control={<SettingsValue>{data?.mode ?? 'Not reported'}</SettingsValue>} />
        <SettingsRow label="Update" description="Update it on the computer that runs Labby. This page can’t update or restart it." control={<SettingsValue>labby host update</SettingsValue>} />
      </SettingsCard>
    </>
  )
}
