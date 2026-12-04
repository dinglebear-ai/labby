'use client'

import Link from 'next/link'
import { usePathname } from 'next/navigation'

import { LabbyIcon } from '@/components/labby-icon'
import { useBrowserSession } from '@/lib/auth/session'

const CATALOG_ROUTES = ['/depot', '/create', '/library']
const WORKSPACE_ROUTES = ['/agents', '/tasks', '/dev-containers', '/projects', '/stash']

function onRoute(pathname: string, routes: readonly string[]): boolean {
  return routes.some((route) => pathname === route || pathname.startsWith(`${route}/`))
}

/** Realm tone of the badge: team workspace (success), catalog (accent), otherwise pink. */
export function realmTone(pathname: string, teamActive: boolean): { color: string; background: string; border: string } {
  if (onRoute(pathname, WORKSPACE_ROUTES) && teamActive) {
    return { color: 'var(--aurora-success)', background: 'var(--aurora-success)', border: 'color-mix(in srgb, var(--aurora-success) 32%, transparent)' }
  }
  if (onRoute(pathname, CATALOG_ROUTES)) {
    return { color: 'var(--aurora-accent-strong)', background: 'var(--aurora-accent-primary)', border: 'color-mix(in srgb, var(--aurora-accent-primary) 30%, transparent)' }
  }
  return { color: 'var(--aurora-accent-pink)', background: 'var(--aurora-accent-pink)', border: 'color-mix(in srgb, var(--aurora-accent-pink-deep) 38%, transparent)' }
}

/** Top-left wordmark with the realm badge; links to Discover as the sidebar brand did. */
export function BrandMark() {
  const pathname = usePathname() ?? '/'
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const tone = realmTone(pathname, authority?.activeOwner.kind === 'team' || Boolean(authority?.activeTeamId))
  return (
    <Link
      href="/depot"
      data-brand
      aria-label="Labby — Discover"
      style={{ display: 'inline-flex', alignItems: 'center', gap: 8, height: 46, textDecoration: 'none', color: 'var(--aurora-text-primary)' }}
    >
      <LabbyIcon size={30} />
      <span data-hide-mobile style={{ display: 'inline-flex', alignItems: 'center', gap: 7 }}>
        <span style={{ fontFamily: 'var(--font-display)', fontWeight: 800, fontSize: 15, letterSpacing: '0.01em', whiteSpace: 'nowrap' }}>
          Lab<span style={{ color: 'var(--aurora-accent-strong)' }}>by</span>
        </span>
        <span
          data-realm-badge="1"
          style={{
            display: 'inline-flex',
            alignItems: 'center',
            height: 15,
            padding: '0 5px',
            borderRadius: 4,
            border: `1px solid ${tone.border}`,
            background: `color-mix(in srgb, ${tone.background} 9%, transparent)`,
            fontSize: 8,
            fontWeight: 700,
            letterSpacing: '0.12em',
            color: tone.color,
          }}
        >
          LABBY
        </span>
      </span>
    </Link>
  )
}
