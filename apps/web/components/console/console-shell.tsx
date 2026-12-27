'use client'

import * as React from 'react'
import dynamic from 'next/dynamic'
import { usePathname, useRouter, useSearchParams } from 'next/navigation'

import { ConsoleShellProvider, useConsoleShell } from '@/components/console/console-shell-context'
import { ConsoleTopbar } from '@/components/console/console-topbar'
import { ORBIT_DOCK_TOOLS, OrbitDock } from '@/components/console/orbit-dock'
import { OrbitSheet, SHEET_MAIN_ID } from '@/components/console/orbit-sheet'
import { consoleNavItems, consoleSpaces, isNavItemActive, mapHrefForSpace, spaceForPath, spacelessTitle, visibleSpaces } from '@/components/console/nav-model'
import Link from 'next/link'
import { useStashSupported } from '@/components/console/use-stash-supported'
import { isEditableTarget, isInsideOverlay, resolveShortcut } from '@/components/console/orbit-shortcuts'
import { OrbitShortcutsDialog } from '@/components/console/orbit-shortcuts-dialog'
import { OrbitLogsDrawer } from '@/components/console/orbit-logs-drawer'
import { OPEN_PHOENIX_EVENT } from '@/lib/command-palette-events'
import { mayOpenPage } from '@/components/auth/page-access'
import { useBrowserSession } from '@/lib/auth/session'
import { OrbitBackdrop } from '@/components/orbit/orbit-backdrop'
import { activeSettingsPage, settingsPagesFor } from '@/components/orbit/pages/settings/settings-nav'
import { Settings as SettingsIcon } from 'lucide-react'
import type { ConsoleSpace } from '@/components/console/nav-model'
import { useConsoleStatus } from '@/components/console/console-status-strip'
import { useDegradedCapabilities } from '@/components/console/capability-health-banner'
import { usePillCounts } from '@/components/console/use-pill-counts'

/** The live map loads only where it shows, so its code never counts toward a route's initial JS. */
const MapHost = dynamic(() => import('@/components/orbit/home-map'), { ssr: false })

const ConsoleGlobalTools = dynamic(
  () => import('@/components/console/console-global-tools').then((module) => module.ConsoleGlobalTools),
  { ssr: false },
)

/**
 * The Orbit console frame: floating chrome and a bottom dock over the
 * backdrop, with every page rendered inside one glass sheet.
 */
export function ConsoleShell({
  children,
  overlay,
}: {
  children: React.ReactNode
  /** Rendered inside the shell context but outside the sheet (the command palette), so it works on map pages too. */
  overlay?: React.ReactNode
}) {
  return (
    <ConsoleShellProvider>
      <ConsoleShellFrame>{children}</ConsoleShellFrame>
      {overlay}
    </ConsoleShellProvider>
  )
}

/**
 * Reports the address that reopens the current page. A page without a pill,
 * such as one server's, is nothing without its query, so the query is part of
 * its address. It sits in its own Suspense boundary because the static export
 * has no query to render.
 */
function OpenPageHref({ onChange }: { onChange: (href: string) => void }) {
  const pathname = usePathname() ?? '/'
  const query = useSearchParams()?.toString()
  const listed = consoleNavItems.some((item) => isNavItemActive(item.href, pathname))
  const href = query && !listed ? `${pathname}?${query}` : pathname
  React.useEffect(() => onChange(href), [href, onChange])
  return null
}

function ConsoleShellFrame({
  children,
}: {
  children: React.ReactNode
}) {
  const pathname = usePathname() ?? '/'
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const mock = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'
  const stashSupported = useStashSupported(authority)
  const router = useRouter()
  const { phoenixDocked, sheetOpen, setSheetOpen, inspector, setInspector, mapAvailable, mapKind, setShortcutsOpen, logsOpen, setLogsOpen } = useConsoleShell()

  const spaces = React.useMemo(
    () => visibleSpaces(authority?.capabilities ?? [], stashSupported, mock),
    [authority?.capabilities, stashSupported, mock],
  )
  const activeSpaceId = spaceForPath(pathname)
  const activeSpace = consoleSpaces.find((space) => space.id === activeSpaceId) ?? null
  // The dock and ⌘1–5 return to the last page used in each space, as the prototype does.
  const [lastHrefs, setLastHrefs] = React.useState<Partial<Record<string, string>>>({})
  const rememberHref = React.useCallback((href: string) => {
    if (activeSpaceId) setLastHrefs((current) => (current[activeSpaceId] === href ? current : { ...current, [activeSpaceId]: href }))
  }, [activeSpaceId])
  const settingsPages = settingsPagesFor(session)
  const settingsSpace: ConsoleSpace | null = pathname === '/settings' || pathname.startsWith('/settings/')
    ? {
        id: 'settings',
        label: 'Settings',
        icon: SettingsIcon,
        key: ',',
        items: settingsPages.filter((page) => !page.unlisted).map((page) => ({ id: page.id, label: page.label, href: page.href, icon: page.icon, tooltip: page.sub })),
      }
    : null
  const sheetSpace = settingsSpace ?? (activeSpace ? spaces.find((space) => space.id === activeSpace.id) ?? activeSpace : null)
  const activeSettingsId = settingsSpace ? activeSettingsPage(pathname, settingsPages)?.id : undefined
  const tools = mock || authority?.capabilities.includes('platform.manage') ? ORBIT_DOCK_TOOLS : []
  // One status poller for the whole chrome: the bell and the dock's attention dots.
  const status = useConsoleStatus(true)
  const attention = status.kind === 'ready' && ((status.attention?.length ?? 0) > 0 || (status.alerts?.length ?? 0) > 0)
  // Settings carries a warn pip while Doctor reports degraded capabilities, as in the prototype.
  const capabilities = useDegradedCapabilities()
  const pips = { home: attention, gateway: attention, settings: capabilities.degraded.length > 0 }
  const pillCounts = usePillCounts(activeSpaceId, status.kind === 'ready' ? status.attention?.length ?? 0 : 0)

  // One keydown listener for the dock, Phoenix, Logs, `?` and Esc. Bubble
  // phase, so a field, menu or dialog that handles a key first wins.
  React.useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const action = resolveShortcut(event, {
        spaces,
        editable: isEditableTarget(event.target),
        overlay: isInsideOverlay(event.target),
        sheetOpen,
        mapAvailable,
        logsOpen,
        inspectorOpen: Boolean(inspector),
        phoenixOpen: phoenixDocked,
      })
      if (!action) return
      event.preventDefault()
      // A held key repeats. The repeats belong to the first press, which may have closed something above the page.
      if (event.repeat) return
      switch (action.kind) {
        case 'space': {
          const href = lastHrefs[action.id] ?? spaces.find((space) => space.id === action.id)?.items[0]?.href
          if (action.id === activeSpaceId && !sheetOpen) setSheetOpen(true)
          else if (href) router.push(href)
          break
        }
        case 'toggleLogs':
          setLogsOpen((open) => !open)
          break
        case 'closeLogs':
          setLogsOpen(false)
          break
        case 'phoenix':
          window.dispatchEvent(new Event(OPEN_PHOENIX_EVENT))
          break
        case 'shortcuts':
          setShortcutsOpen(true)
          break
        case 'closeSheet':
          setSheetOpen(false)
          break
        case 'backToMap':
          router.push(mapHrefForSpace(activeSpaceId))
          break
        case 'closeInspector':
          setInspector(null)
          break
        case 'settings':
          if (mayOpenPage(session, '/settings')) router.push('/settings')
          break
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [session, spaces, sheetOpen, mapAvailable, logsOpen, inspector, phoenixDocked, activeSpaceId, lastHrefs, router, setSheetOpen, setShortcutsOpen, setLogsOpen, setInspector])

  return (
    <div
      className="console-root orbit-root"
      data-sheet-open={sheetOpen ? 'true' : undefined}
      data-screen-label="Gateway Console"
      data-phoenix-docked={phoenixDocked ? 'left' : undefined}
    >
      <React.Suspense fallback={null}><OpenPageHref onChange={rememberHref} /></React.Suspense>
      {/* First tab stop: past the chrome and the sheet header to the page. A closed sheet has no page to skip to. */}
      {sheetOpen ? (
        <a
          href={`#${SHEET_MAIN_ID}`}
          className="sr-only focus:not-sr-only focus:absolute focus:left-6 focus:top-6 focus:z-[calc(var(--z-popover)+2)] focus:rounded-aurora-1 focus:border focus:border-aurora-border-strong focus:bg-aurora-panel-strong focus:px-4 focus:py-2.5 focus:text-sm focus:font-semibold focus:text-aurora-text-primary focus:outline-2 focus:outline-offset-2 focus:outline-aurora-accent-primary"
          onClick={(event) => {
            // Move focus only: a fragment would stay in the address and in the history.
            event.preventDefault()
            document.getElementById(SHEET_MAIN_ID)?.focus()
          }}
        >
          Skip to content
        </a>
      ) : null}
      <OrbitBackdrop />
      {mapKind ? <MapHost kind={mapKind} activity={pathname === '/usage' || pathname.startsWith('/usage/')} /> : null}
      {mapKind && !sheetOpen && !phoenixDocked && sheetSpace ? (
        <nav aria-label={`${sheetSpace.label} pages`} className="orbit-glass orbit-floating-pills" data-floating-pills>
          {sheetSpace.items.map((item) => {
            const active = isNavItemActive(item.href, pathname)
            const Icon = item.icon
            return (
              <Link key={item.id} href={item.href} className="orbit-pill" aria-current={active ? 'page' : undefined} title={item.tooltip}>
                {/* As in the prototype, only a space's map pill carries an icon. */}
                {item.map ? <Icon size={15} strokeWidth={1.8} aria-hidden="true" /> : null}
                {item.label}
                {pillCounts[item.id] ? <sup>{pillCounts[item.id]}</sup> : null}
              </Link>
            )
          })}
        </nav>
      ) : null}
      <ConsoleTopbar status={status} />

      {sheetOpen ? (
        <OrbitSheet space={sheetSpace} title={spacelessTitle(pathname)} activeItemId={activeSettingsId} counts={pillCounts}>
          {children}
        </OrbitSheet>
      ) : null}

      {inspector ? (
        <aside
          data-orbit-inspector
          aria-label="Inspector"
          className="orbit-glass orbit-inspector"
        >
          {inspector}
        </aside>
      ) : null}

      {tools.some((tool) => tool.id === 'logs') ? <OrbitLogsDrawer /> : null}
      <OrbitDock spaces={spaces} activeSpace={activeSpaceId} tools={tools} pips={pips} lastHrefs={lastHrefs} />
      <ConsoleGlobalTools />
      <OrbitShortcutsDialog />
    </div>
  )
}
