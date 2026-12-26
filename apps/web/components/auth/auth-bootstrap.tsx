'use client'

import * as React from 'react'
import { SWRConfig } from 'swr'
import { toast } from 'sonner'
import { getBrowserSessionContextIdentity, ownerBootstrapOffered } from '../../lib/auth/session-store.ts'

import { LoginScreen } from './login-screen.tsx'
import { OwnerSetupScreen } from './owner-setup-screen.tsx'
import { shouldBypassBrowserSessionAuth } from '../../lib/auth/auth-mode.ts'
import { loadBrowserSession, useBrowserSession } from '../../lib/auth/session.ts'
import { takeSetupHandoff } from '../../lib/auth/setup-link.ts'

type AuthBootstrapProps = {
  children: React.ReactNode
}

export function AuthBootstrap({ children }: AuthBootstrapProps) {
  const session = useBrowserSession()
  const bypassBrowserSessionAuth = shouldBypassBrowserSessionAuth()

  React.useEffect(() => {
    if (!bypassBrowserSessionAuth && session.status === 'loading') {
      void loadBrowserSession()
    }
  }, [bypassBrowserSessionAuth, session.status])

  // The sign-in screen redeems a setup link. A signed-in tab has no use for one,
  // so it only takes the capability out of the address bar.
  const signedIn = session.status === 'authenticated'
  React.useEffect(() => {
    if (!signedIn) return
    takeSetupHandoff()
    // Opening a link to the page this tab already shows changes only the fragment.
    window.addEventListener('hashchange', takeSetupHandoff)
    return () => window.removeEventListener('hashchange', takeSetupHandoff)
  }, [signedIn])

  // An effect here runs after the page's own Toaster has mounted, so the
  // notice also shows on the first paint after a reload.
  const unavailableWorkspace = session.status === 'authenticated' ? session.unavailableWorkspace : undefined
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const activeOwner = authority?.activeOwner
  // The same name the workspace switcher shows.
  const activeWorkspace = !activeOwner || activeOwner.kind === 'personal'
    ? 'Personal'
    : authority.projects.find((project) => project.id === activeOwner.id)?.name ?? activeOwner.id
  React.useEffect(() => {
    if (!unavailableWorkspace) return
    const name = unavailableWorkspace.length > 80 ? `${unavailableWorkspace.slice(0, 79)}…` : unavailableWorkspace
    toast.warning(`${name} is no longer available to you. This tab now shows ${activeWorkspace}.`, {
      id: 'workspace-unavailable', duration: Infinity, closeButton: true,
    })
  }, [unavailableWorkspace, activeWorkspace])

  if (bypassBrowserSessionAuth) {
    return <>{children}</>
  }

  if (session.status === 'loading') {
    return (
      <div className="flex min-h-screen items-center justify-center text-sm text-aurora-text-muted">
        Checking session…
      </div>
    )
  }

  const returnTo =
    typeof window === 'undefined'
      ? '/'
      : `${window.location.pathname}${window.location.search}${window.location.hash}`

  if (session.status === 'unauthenticated') {
    return <LoginScreen returnTo={returnTo} />
  }

  if (session.status === 'auth_error') {
    return (
      <LoginScreen
        errorMessage={session.message}
        requestId={session.requestId}
        returnTo={returnTo}
      />
    )
  }

  if (session.authorityState === 'transport' || session.authorityState === 'unprovisioned') {
    return (
      <OwnerSetupScreen
        authorityState={session.authorityState}
        bootstrapAvailable={ownerBootstrapOffered(session)}
        configuredAdmin={session.isConfiguredAdmin}
        loginAvailable={session.loginAvailable}
        email={session.user.email}
        remediation={session.remediation}
      />
    )
  }

  return (
    <SWRConfig key={getBrowserSessionContextIdentity()} value={{ provider: () => new Map() }}>
      {children}
    </SWRConfig>
  )
}
