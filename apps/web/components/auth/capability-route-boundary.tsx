'use client'

import { usePathname } from 'next/navigation'

import { AURORA_COMPACT_TITLE, AURORA_MUTED_LABEL } from '@/components/aurora/tokens'
import { mayOpenPage } from '@/components/auth/page-access'
import { authorityIdentity, useBrowserSession } from '@/lib/auth/session'

export function CapabilityRouteBoundary({ children }: { children: React.ReactNode }) {
  const pathname = usePathname()
  const session = useBrowserSession()
  if (session.status !== 'authenticated') return children
  if (mayOpenPage(session, pathname)) {
    // Remounting on the shared authority/project identity discards page state
    // loaded under a previous workspace, principal, capability set, or
    // project-bound session. The backend remains the final authorization
    // boundary when the durable authority projection is unavailable.
    const contextKey = `${session.user.sub}:${session.projectId ?? ''}:${authorityIdentity(session.authority)}`
    return <div className="contents" key={contextKey}>{children}</div>
  }
  return (
    <main className="mx-auto flex min-h-[60vh] max-w-xl items-center px-6">
      <section role="alert" className="w-full rounded-xl border border-aurora-border-default bg-aurora-panel-medium p-6">
        <p className={AURORA_MUTED_LABEL}>Workspace access</p>
        <h1 className={`${AURORA_COMPACT_TITLE} mt-2 text-aurora-text-primary`}>You can&apos;t open this page from where you are</h1>
        <p className="mt-2 text-sm text-aurora-text-secondary">Switch to another team or project, or to your own space, or ask an owner to let you in.</p>
      </section>
    </main>
  )
}
