'use client'

import Link from 'next/link'

import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

/** Settings › OAuth relay: relay status is not reported to the browser. */
export function RelaySettingsPage(): React.ReactElement {
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="OAuth relay">
        <SettingsNotReported>This gateway does not report its OAuth relay machines or relay checks in the browser.</SettingsNotReported>
        <SettingsRow
          label="Upstream OAuth"
          description="Each server’s OAuth sign-in, including its callback, is managed on the server’s connection."
          control={<Link href="/gateways" className="orbit-btn orbit-btn-outline">Open Servers</Link>}
        />
        <SettingsRow
          label="Gateway checks"
          description="Doctor runs the auth and proxy checks this gateway does report."
          control={<Link href="/settings/doctor/" className="orbit-btn orbit-btn-outline">Open Doctor</Link>}
        />
      </SettingsCard>
    </>
  )
}
