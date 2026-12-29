'use client'

import Link from 'next/link'
import { useState } from 'react'
import useSWR from 'swr'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitButton } from '@/components/orbit/orbit-page'
import { setupApi, type CredentialAction } from '@/lib/api/setup-client'
import { upstreamOauthApi } from '@/lib/api/upstream-oauth-client'
import { getBrowserSessionEpoch } from '@/lib/auth/session-store'
import { hasMockDataAuthMode } from '@/lib/auth/auth-mode'
import { openIsolatedOauthPopup } from '@/lib/oauth-popup'

import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

/** Settings › Credentials: where credentials live; the browser never lists stored values. */
export function CredentialsSettingsPage(): React.ReactElement {
  const { data, error, isLoading, mutate } = useSWR(
    hasMockDataAuthMode() ? null : ['credentials', getBrowserSessionEpoch()], setupApi.credentials,
    { shouldRetryOnError: false },
  )
  const [pending, setPending] = useState<{ label: string; name: string; action: CredentialAction }>()
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string>()

  async function confirm() {
    if (!pending || busy) return
    setBusy(true)
    const { service, action, params: { upstream } } = pending.action
    try {
      if (service !== 'gateway') throw new Error('This action needs a newer Labby.')
      if (action === 'gateway.oauth.start') {
        const popup = openIsolatedOauthPopup()
        if (!popup) throw new Error('Allow popups for this site and try again.')
        try {
          const { authorization_url } = await upstreamOauthApi.start(upstream)
          popup.location.href = authorization_url
        } catch {
          popup.close()
          throw new Error('Could not start sign-in. Check the server connection and try again.')
        }
      } else if (action === 'gateway.oauth.clear') {
        await upstreamOauthApi.clear(upstream)
      } else if (action === 'gateway.oauth.google_revoke') {
        await upstreamOauthApi.revokeGoogle(upstream)
      } else {
        throw new Error('This action needs a newer Labby.')
      }
      setPending(undefined)
      await mutate()
    } catch (reason) {
      setProblem(reason instanceof Error ? reason.message : 'Credential change failed.')
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Manage access">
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
      </SettingsCard>
      <SettingsCard title="Stored credentials">
        {isLoading && <SettingsNotReported>Loading credentials…</SettingsNotReported>}
        {error && <p className="hs-not-reported" role="alert">{error.message}</p>}
        {data?.problem && <p className="hs-not-reported" role="alert">{data.problem}</p>}
        {data?.credentials.length === 0 && <SettingsNotReported>No credentials found.</SettingsNotReported>}
        {data?.credentials.map(item => (
          <SettingsRow key={item.id} label={item.name}
            description={<>
              <span className="block">{item.owner} · {item.kept_in}</span>
              <span className="block">{item.used_by.length ? 'Used by ' + item.used_by.join(', ') : 'No reported uses'}</span>
              {item.expires_at && <span className="block">Expires {item.expires_at}{item.renews && ' · Renews automatically'}</span>}
              {item.change}
            </>}
            control={<>
              <OrbitBadge tone={item.state === 'ok' ? 'success' : item.state === 'unused' ? 'neutral' : 'warn'}>{item.state}</OrbitBadge>
              {([['Sign in again', item.sign_in_again], ['Remove', item.remove]] as const).map(([label, action]) =>
                action && <OrbitButton key={label} onClick={() => { setProblem(undefined); setPending({ label, name: item.name, action }) }}>{label}</OrbitButton>
              )}
            </>} />
        ))}
      </SettingsCard>
      {pending && <ActionConfirmationDialog open title={pending.label + ' · ' + pending.name}
        description={pending.action.says} confirmLabel={pending.label} busy={busy}
        onOpenChange={open => { if (!open) setPending(undefined) }} onConfirm={() => void confirm()}
        error={problem ? { title: 'Could not change credential', detail: problem } : undefined} />}
    </>
  )
}
