'use client'

import Link from 'next/link'
import { usePathname } from 'next/navigation'
import {
  Bell,
  Bot,
  Brain,
  Compass,
  Gauge,
  Globe,
  History,
  KeyRound,
  Layers,
  ListChecks,
  Lock,
  Power,
  RadioTower,
  Rocket,
  Route,
  ScanSearch,
  Server,
  ServerCog,
  Settings,
  ShieldCheck,
  UserPlus,
  Users,
  type LucideIcon,
} from 'lucide-react'
import type { ReactNode } from 'react'

import { OrbitPageHead } from '@/components/orbit/orbit-page'
import { useBrowserSession, type BrowserSessionState } from '@/lib/auth/session'

/**
 * The Orbit prototype's `SETTINGS` space: its groups and pages, each mapped to
 * a /settings route. The page strip at the top of every Settings page lists
 * them in group order (the prototype's sheet pills); the page head reads the
 * open page's title and subtitle from here.
 */
export type SettingsGroup = 'Gateway' | 'Access' | 'Health' | 'Connections' | 'Lifecycle'

export type SettingsPage = {
  id: string
  label: string
  href: string
  icon: LucideIcon
  group: SettingsGroup
  sub: string
  /** Who may open the page; the server enforces the same rule on its writes. */
  access?: 'admin' | 'configured-admin'
  /** Reachable by URL and given a head, but not listed in the page strip. */
  unlisted?: boolean
}

const CONFIG_SUB = 'Changes apply to the running gateway and are written to config.toml or .env.'

export const SETTINGS_PAGES: readonly SettingsPage[] = [
  { id: 's-overview', label: 'Overview', href: '/settings/', icon: Gauge, group: 'Gateway', sub: 'Readiness, addresses and the configuration this gateway is running with.' },
  { id: 's-core', label: 'Core', href: '/settings/core/', icon: ServerCog, group: 'Gateway', sub: CONFIG_SUB },
  { id: 's-surfaces', label: 'Surfaces', href: '/settings/surfaces/', icon: Globe, group: 'Gateway', sub: CONFIG_SUB },
  { id: 's-features', label: 'Features', href: '/settings/features/', icon: ListChecks, group: 'Gateway', sub: CONFIG_SUB },
  { id: 's-provider', label: 'Agent provider', href: '/settings/agents/', icon: Brain, group: 'Gateway', sub: 'The API Labby’s built-in Agents call from this server.' },
  { id: 's-advanced', label: 'Advanced', href: '/settings/advanced/', icon: Settings, group: 'Gateway', sub: CONFIG_SUB },
  { id: 's-people', label: 'People and admins', href: '/settings/authentication/', icon: Users, group: 'Access', access: 'configured-admin', sub: 'Who can sign in, and who administers the platform.' },
  { id: 's-teams', label: 'Teams', href: '/settings/teams/', icon: UserPlus, group: 'Access', sub: 'The Teams your account belongs to, and your role in each.' },
  { id: 's-creds', label: 'Credentials', href: '/settings/credentials/', icon: Lock, group: 'Access', sub: 'Where server and gateway credentials are kept. Values are never shown in the browser.' },
  { id: 's-auth', label: 'Sign-in providers', href: '/settings/sign-in/', icon: KeyRound, group: 'Access', sub: 'How operators sign in to this gateway.' },
  { id: 's-agent-accounts', label: 'Agent accounts', href: '/settings/accounts/', icon: Bot, group: 'Access', access: 'admin', sub: 'Your Claude and Codex logins that agent sessions on this gateway run under.' },
  { id: 's-doctor', label: 'Doctor', href: '/settings/doctor/', icon: ShieldCheck, group: 'Health', sub: 'System, access, auth and capability checks for this gateway.' },
  { id: 's-notif', label: 'Notifications', href: '/settings/notifications/', icon: Bell, group: 'Health', access: 'admin', sub: 'Record operational events in Labby and optionally send alerts through Apprise.' },
  { id: 's-tailcat', label: 'Tailcat', href: '/settings/tailcat/', icon: RadioTower, group: 'Connections', access: 'configured-admin', sub: 'Connect the dashboard to this native Labby gateway through browser networking.' },
  { id: 's-relay', label: 'OAuth relay', href: '/settings/relay/', icon: Route, group: 'Connections', sub: 'Public OAuth callback relays this gateway uses.' },
  { id: 's-extract', label: 'Extract', href: '/settings/extract/', icon: ScanSearch, group: 'Connections', sub: 'Find service URLs and credentials on this host and SSH hosts, and apply them to a draft.' },
  { id: 's-depot', label: 'Depot providers', href: '/settings/depot/', icon: Compass, group: 'Connections', access: 'admin', sub: 'Read and discovery provider connections. These providers do not select Administration’s server-owned Depot control authority.' },
  { id: 's-setup', label: 'Setup', href: '/settings/setup/', icon: Rocket, group: 'Lifecycle', sub: 'Setup works on a draft: change, review, commit, finalize. Same flow as labby setup.' },
  { id: 's-hostsvc', label: 'Service and updates', href: '/settings/service/', icon: Power, group: 'Lifecycle', sub: 'The running gateway process, and how to update or restart it.' },
  { id: 's-state', label: 'Backup and restore', href: '/settings/backup/', icon: History, group: 'Lifecycle', sub: 'Disaster-recovery bundles of this gateway’s durable state.' },
  { id: 's-ds', label: 'Design system', href: '/settings/design-system/', icon: Layers, group: 'Lifecycle', sub: 'Labby Aurora: tokens, shell and components, and this console’s theme.' },
  { id: 's-services', label: 'MCP servers', href: '/settings/services/', icon: Server, group: 'Gateway', unlisted: true, sub: 'Connect the tools your Agents and applications use.' },
]

/** Pages this session may open, in the prototype's group order. */
export function settingsPagesFor(session: BrowserSessionState): SettingsPage[] {
  const admin = session.status === 'authenticated' && session.isAdmin === true
  const configuredAdmin = admin && session.status === 'authenticated' && session.isConfiguredAdmin === true
  return SETTINGS_PAGES.filter((page) =>
    page.access === 'configured-admin' ? configuredAdmin : page.access === 'admin' ? admin : true,
  )
}

/** The page whose route contains `pathname`; the Overview only matches exactly. */
export function activeSettingsPage(pathname: string, pages: readonly SettingsPage[]): SettingsPage | undefined {
  const normalized = pathname.endsWith('/') ? pathname : `${pathname}/`
  return pages.find((page) => page.href !== '/settings/' && normalized.startsWith(page.href))
    ?? pages.find((page) => page.href === normalized)
}

/** The prototype's page pills for the Settings space, as in-page navigation. */
export function SettingsPageStrip(): React.ReactElement {
  const pathname = usePathname() ?? ''
  const pages = settingsPagesFor(useBrowserSession())
  const active = activeSettingsPage(pathname, pages)
  return (
    <nav aria-label="Settings pages" className="orbit-pills hs-settings-strip">
      {pages.filter((page) => !page.unlisted).map((page) => {
        const Icon = page.icon
        return (
          <Link key={page.id} href={page.href} className="orbit-pill" aria-current={page.id === active?.id ? 'page' : undefined}>
            <Icon size={14} aria-hidden="true" />
            {page.label}
          </Link>
        )
      })}
    </nav>
  )
}

/** The open Settings page's head: Settings eyebrow, page title, subtitle, actions. */
export function SettingsPageHead({ actions, badge }: { actions?: ReactNode; badge?: Parameters<typeof OrbitPageHead>[0]['badge'] }): React.ReactElement {
  const pathname = usePathname() ?? ''
  const page = activeSettingsPage(pathname, SETTINGS_PAGES)
  return <OrbitPageHead eyebrow="Settings" title={page?.label ?? 'Settings'} sub={page?.sub} badge={badge} actions={actions} />
}
