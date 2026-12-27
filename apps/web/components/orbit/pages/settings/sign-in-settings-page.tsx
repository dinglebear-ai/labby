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
  const mock = hasMockDataAuthMode()
  // The session response reports offered methods, not which credentials are set.
  const answered = session.status === 'authenticated' || session.status === 'unauthenticated'
  const browserOffer = mock ? false : answered ? session.loginAvailable : undefined
  const bearerOffer = mock ? false : bearer ? true : answered ? session.bearerLoginAvailable : undefined
  const methodLabel = (offer: boolean | undefined) => offer === true ? 'Available' : offer === false ? 'Not offered' : 'Not reported'
  const consoleLabel = mock ? 'Mock preview' : bearer ? 'API token' : session.status === 'authenticated' ? 'Browser session'
    : session.status === 'unauthenticated' ? 'No browser session' : session.status === 'loading' ? 'Checking session…' : 'Session unavailable'
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Sign-in providers">
        <SettingsRow
          label="Browser sign-in"
          description="OAuth sign-in for operators in this browser."
          control={<OrbitBadge tone={browserOffer === true ? 'success' : 'neutral'}>{methodLabel(browserOffer)}</OrbitBadge>}
        />
        <SettingsRow
          label="Token sign-in"
          description="Whether token sign-in is offered; token configuration is not reported."
          control={<OrbitBadge tone={bearerOffer === true ? 'success' : 'neutral'}>{methodLabel(bearerOffer)}</OrbitBadge>}
        />
        <SettingsRow
          label="This console"
          description="How requests from this page authenticate."
          control={<SettingsValue>{consoleLabel}</SettingsValue>}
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
