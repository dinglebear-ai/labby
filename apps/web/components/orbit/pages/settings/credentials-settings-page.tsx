'use client'

import Link from 'next/link'

import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

/** Settings › Credentials: where credentials live; the browser never lists stored values. */
export function CredentialsSettingsPage(): React.ReactElement {
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Keys and passwords">
        <SettingsRow
          label="Server keys and passwords"
          description="Keys and sign-ins are set on each server’s own page."
          control={<Link href="/gateways" className="orbit-btn orbit-btn-outline">Open Servers</Link>}
        />
        <SettingsRow
          label="Labby's variables"
          description="Secret settings in .env are write-only; the environment reference on Advanced shows which keys are secret."
          control={<Link href="/settings/advanced/" className="orbit-btn orbit-btn-outline">Open Advanced</Link>}
        />
        <SettingsNotReported>Labby does not list saved keys and passwords in the browser.</SettingsNotReported>
      </SettingsCard>
    </>
  )
}
