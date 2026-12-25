'use client'

import Link from 'next/link'

import { OrbitBadge } from '@/components/orbit/orbit-page'
import { SettingsCard, SettingsRow, SettingsValue } from '@/components/settings/SettingsChrome'
import { hasMockDataAuthMode, isStandaloneBearerAuthMode } from '@/lib/auth/auth-mode'
import { useBrowserSession } from '@/lib/auth/session'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

/** Settings › Sign-in providers: the ways to sign in that the server offers, and the one this console uses. */
export function SignInSettingsPage(): React.ReactElement {
  const session = useBrowserSession()
  const bearer = isStandaloneBearerAuthMode()
  // How this session was made says nothing about OAuth: a token signs in too.
  const browserActive = session.status === 'authenticated' && session.loginAvailable === true
  const bearerActive = bearer || (session.status === 'authenticated' && session.bearerLoginAvailable === true)
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Sign-in providers">
        <SettingsRow
          label="Browser sign-in"
          description="OAuth sign-in for operators in this browser."
          control={
            session.status === 'loading'
              ? <SettingsValue>Checking…</SettingsValue>
              : <OrbitBadge tone={browserActive ? 'success' : 'neutral'}>{browserActive ? 'Active' : 'Off'}</OrbitBadge>
          }
        />
        <SettingsRow
          label="Bearer break-glass"
          description="Static API token for emergencies and headless clients."
          control={<OrbitBadge tone={bearerActive ? 'success' : 'neutral'}>{bearerActive ? 'Active' : 'Off'}</OrbitBadge>}
        />
        <SettingsRow
          label="This console"
          description="How requests from this page authenticate."
          control={<SettingsValue>{hasMockDataAuthMode() ? 'Mock preview' : bearer ? 'API token' : 'Browser session'}</SettingsValue>}
        />
        <SettingsRow
          label="Provider configuration"
          description="Provider client IDs and secrets are read-only in the browser and shown redacted."
          control={<Link href="/settings/advanced/" className="orbit-btn orbit-btn-outline">Open Advanced</Link>}
        />
        <SettingsNotReported>This gateway does not report which OAuth providers are configured.</SettingsNotReported>
      </SettingsCard>
    </>
  )
}
