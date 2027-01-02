'use client'

import Link from 'next/link'
import { usePathname } from 'next/navigation'
import {
  BadgeCheck,
  Bell,
  Bot,
  Gauge,
  Globe,
  History,
  KeyRound,
  Laptop,
  Layers,
  ListChecks,
  Lock,
  Power,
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
export type SettingsGroup = 'Gateway' | 'Access' | 'Health' | 'Connections' | 'Running Labby'

export type SettingsPage = {
  id: string
  label: string
  href: string
  icon: LucideIcon
  group: SettingsGroup
  sub: string
  /** Other words people may search for, such as an older name. */
  keywords?: readonly string[]
  /** Who may open the page; the server enforces the same rule on its writes. */
  access?: 'admin' | 'configured-admin'
  /** Reachable by URL and given a head, but not listed in the page strip. */
  unlisted?: boolean
}

const CONFIG_SUB = 'Changes work right away. Labby saves them in config.toml or .env.'

export const SETTINGS_PAGES: readonly SettingsPage[] = [
  { id: 's-overview', label: 'Overview', href: '/settings/', icon: Gauge, group: 'Gateway', sub: 'Whether Labby is ready, its addresses and its settings.' },
  { id: 's-core', label: 'Core', href: '/settings/core/', icon: ServerCog, group: 'Gateway', sub: CONFIG_SUB },
  { id: 's-surfaces', label: 'Ways to connect', href: '/settings/surfaces/', keywords: ['surfaces'], icon: Globe, group: 'Gateway', sub: CONFIG_SUB },
  { id: 's-features', label: 'Features', href: '/settings/features/', icon: ListChecks, group: 'Gateway', sub: CONFIG_SUB },
  { id: 's-advanced', label: 'Advanced', href: '/settings/advanced/', icon: Settings, group: 'Gateway', sub: CONFIG_SUB },
  { id: 's-people', label: 'People and admins', href: '/settings/authentication/', icon: Users, group: 'Access', access: 'configured-admin', sub: 'Who can sign in, and who is an administrator.' },
  { id: 's-teams', label: 'Teams', href: '/settings/teams/', icon: UserPlus, group: 'Access', sub: 'The Teams your account belongs to, and your role in each.' },
  { id: 's-creds', label: 'Keys and passwords', href: '/settings/credentials/', keywords: ['credentials'], icon: Lock, group: 'Access', sub: 'Where the keys and passwords of Labby and your servers are kept. They are never shown in the browser.' },
  { id: 's-auth', label: 'Sign-in providers', href: '/settings/sign-in/', icon: KeyRound, group: 'Access', sub: 'How people sign in to this Labby.' },
  { id: 's-agent-accounts', label: 'Agent accounts', href: '/settings/accounts/', icon: Bot, group: 'Access', access: 'admin', sub: 'Your Claude and Codex logins that agent sessions on this Labby run under.' },
  { id: 's-approvals', label: 'Approvals', href: '/settings/approvals/', icon: BadgeCheck, group: 'Access', access: 'admin', sub: 'What Claude may do in your chats without asking you again.' },
  { id: 's-doctor', label: 'Doctor', href: '/settings/doctor/', icon: ShieldCheck, group: 'Health', sub: 'Checks of this Labby: the machine, sign-in, access and features.' },
  { id: 's-notif', label: 'Notifications', href: '/settings/notifications/', icon: Bell, group: 'Health', access: 'admin', sub: 'What happened on this Labby earlier.' },
  { id: 's-devices', label: 'Agent devices', href: '/settings/devices/', icon: Laptop, group: 'Connections', access: 'admin', sub: 'Your other machines that run agent sessions through this Labby.' },
  { id: 's-relay', label: 'Sign-in helper', href: '/settings/relay/', keywords: ['oauth relay'], icon: Route, group: 'Connections', access: 'admin', sub: 'Other machines that this Labby helps to sign in.' },
  { id: 's-extract', label: 'Extract', href: '/settings/extract/', icon: ScanSearch, group: 'Connections', sub: 'Find services you already use, on this machine and your SSH machines, and fill them in.' },
  { id: 's-setup', label: 'Setup', href: '/settings/setup/', icon: Rocket, group: 'Running Labby', sub: 'Change what you like, look it over, then save. Nothing changes before that.' },
  { id: 's-hostsvc', label: 'Service and updates', href: '/settings/service/', icon: Power, group: 'Running Labby', sub: 'Whether Labby is running, and how to update or restart it.' },
  { id: 's-state', label: 'Backup and restore', href: '/settings/backup/', icon: History, group: 'Running Labby', sub: 'Backups of everything this Labby has saved.' },
  { id: 's-ds', label: 'Design system', href: '/settings/design-system/', keywords: ['theme', 'tokens'], icon: Layers, group: 'Running Labby', sub: "Labby's colors, type and parts." },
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
