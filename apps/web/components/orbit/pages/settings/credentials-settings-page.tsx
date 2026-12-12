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
      <SettingsCard title="Credentials">
        <SettingsRow
          label="Server credentials"
          description="Bearer tokens, API keys and upstream OAuth sign-ins are set on each server’s connection."
          control={<Link href="/gateways" className="orbit-btn orbit-btn-outline">Open Servers</Link>}
        />
        <SettingsRow
          label="Gateway environment"
          description="Secret settings in .env are write-only; the environment reference on Advanced shows which keys are secret."
          control={<Link href="/settings/advanced/" className="orbit-btn orbit-btn-outline">Open Advanced</Link>}
        />
        <SettingsNotReported>This gateway does not list stored credentials in the browser.</SettingsNotReported>
      </SettingsCard>
    </>
  )
}
