'use client'

import Link from 'next/link'
import useSWR from 'swr'
import { setupApi } from '@/lib/api/setup-client'
import { getBrowserSessionEpoch } from '@/lib/auth/session-store'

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
  const { data, error, isLoading } = useSWR(
    !mock && (bearer || session.status === 'authenticated') ? ['sign-in-providers', getBrowserSessionEpoch()] : null,
    setupApi.signInProviders, { shouldRetryOnError: false },
  )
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
      <SettingsCard title="Console access">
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
          description="Check which settings are in place. Client IDs and secrets stay on the gateway."
          control={<Link href="/settings/advanced/" className="orbit-btn orbit-btn-outline">Open Advanced</Link>}
        />
        {isLoading && <SettingsNotReported>Checking providers…</SettingsNotReported>}
        {error && <p className="hs-not-reported" role="alert">{error.message}</p>}
        {data?.problem && <p className="hs-not-reported" role="alert">{data.problem}</p>}
        {data?.public_address && <SettingsRow label="Labby address" control={<SettingsValue>{data.public_address}</SettingsValue>} />}
      </SettingsCard>
      {data?.providers?.map((provider) => (
        <SettingsCard key={provider.id} title={provider.name} description={provider.description}
          action={<OrbitBadge tone={provider.state === 'in_use' ? 'success' : 'neutral'}>{provider.state.replaceAll('_', ' ')}</OrbitBadge>}>
          {provider.warning && <div role="alert" className="hs-result text-aurora-warn">
            <div>{provider.warning.message}
              <ol className="list-decimal pl-5">{provider.warning.steps.map(step => <li key={step}>{step}</li>)}</ol>
            </div>
          </div>}
          {provider.return_address && <SettingsRow layout="stacked" label="Return address" control={<SettingsValue>{provider.return_address}</SettingsValue>} />}
          {provider.settings.map(item => (
            <SettingsRow key={item.name} label={item.label} description={item.name}
              control={<SettingsValue>{item.set ? 'Configured' : item.optional ? 'Optional' : 'Missing'}</SettingsValue>} />
          ))}
        </SettingsCard>
      ))}
    </>
  )
}
