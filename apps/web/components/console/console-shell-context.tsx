'use client'

import * as React from 'react'
import { usePathname } from 'next/navigation'

import { useBrowserSession } from '@/lib/auth/session'
import { mapKindForPath, type MapKind } from '@/components/console/nav-model'

/**
 * Shell coordination for the Orbit console chrome.
 *
 * Pages render inside one glass sheet, contributing only their breadcrumb
 * trail and action cluster through `<AppHeader />`, which portals into the
 * slots the sheet registers here. On Home the live map sits behind the sheet,
 * which starts closed there; every other route opens with the sheet open.
 */

type ConsoleShellContextValue = {
  /** Whether a live map shows on this route: a map page, desktop width, and a caller allowed its data. */
  mapAvailable: boolean
  /** Which map this route shows behind a closed sheet. */
  mapKind: MapKind | null
  sheetOpen: boolean
  setSheetOpen: (open: boolean) => void
  inspector: React.ReactNode | null
  setInspector: (node: React.ReactNode | null) => void
  shortcutsOpen: boolean
  setShortcutsOpen: (open: boolean, returnFocus?: HTMLElement | null) => void
  shortcutsReturnFocus: React.RefObject<HTMLElement | null>
  /** The logs drawer above the dock (dock Logs button, Ctrl+`). It stays open across navigation. */
  logsOpen: boolean
  setLogsOpen: React.Dispatch<React.SetStateAction<boolean>>
  /** The logs drawer's tab; Code Mode's "Open in dock" opens it on `code`. */
  logsTab: 'logs' | 'code'
  setLogsTab: React.Dispatch<React.SetStateAction<'logs' | 'code'>>
  /** Phoenix is open, docked as the left column; the sheet, pill and dock move aside. */
  phoenixDocked: boolean
  setPhoenixDocked: (docked: boolean) => void
  crumbSlot: HTMLElement | null
  setCrumbSlot: (node: HTMLElement | null) => void
  actionSlot: HTMLElement | null
  setActionSlot: (node: HTMLElement | null) => void
}

const ConsoleShellContext = React.createContext<ConsoleShellContextValue | null>(null)

export function useConsoleShell() {
  const ctx = React.useContext(ConsoleShellContext)
  if (!ctx) throw new Error('useConsoleShell must be used inside <ConsoleShellProvider>')
  return ctx
}

/** Non-throwing variant — lets `AppHeader` render harmlessly outside the shell (tests, storybook). */
export function useOptionalConsoleShell() {
  return React.useContext(ConsoleShellContext)
}

export const DESKTOP_QUERY = '(min-width: 901px)'

/** A query string means the link points at page state, so the sheet opens over the map. */
function hasPageQuery(): boolean {
  return typeof window !== 'undefined' && window.location.search.length > 1
}

function subscribeDesktop(onChange: () => void) {
  if (typeof window === 'undefined' || !window.matchMedia) return () => {}
  const media = window.matchMedia(DESKTOP_QUERY)
  media.addEventListener('change', onChange)
  return () => media.removeEventListener('change', onChange)
}

function desktopSnapshot() {
  return typeof window !== 'undefined' && Boolean(window.matchMedia?.(DESKTOP_QUERY).matches)
}

/** True above the 900px mobile breakpoint. */
export function useIsDesktop(): boolean {
  return React.useSyncExternalStore(subscribeDesktop, desktopSnapshot, () => false)
}

/**
 * The map a route shows, if the viewport and caller allow it. The maps read
 * admin-only gateway actions.
 */
export function canShowMap(pathname: string, desktop: boolean, capabilities: readonly string[] | undefined, mock: boolean): MapKind | null {
  const kind = mapKindForPath(pathname)
  if (!kind || !desktop) return null
  if (mock) return kind
  return capabilities?.includes('platform.manage') ? kind : null
}

export function ConsoleShellProvider({ children }: { children: React.ReactNode }) {
  const pathname = usePathname() ?? '/'
  const session = useBrowserSession()
  const capabilities = session.status === 'authenticated' ? session.authority?.capabilities : undefined
  const desktop = useIsDesktop()
  const mapKind = canShowMap(pathname, desktop, capabilities, process.env.NEXT_PUBLIC_MOCK_DATA === 'true')
  const mapAvailable = mapKind !== null

  const [sheetOpen, setSheetOpen] = React.useState(() => !mapAvailable || hasPageQuery())
  const [inspector, setInspector] = React.useState<React.ReactNode | null>(null)
  const [shortcutsOpen, setShortcutsOpenState] = React.useState(false)
  const shortcutsReturnFocus = React.useRef<HTMLElement | null>(null)
  const setShortcutsOpen = React.useCallback((open: boolean, returnFocus?: HTMLElement | null) => {
    if (open) shortcutsReturnFocus.current = returnFocus ?? null
    setShortcutsOpenState(open)
  }, [])
  const [logsOpen, setLogsOpen] = React.useState(false)
  const [logsTab, setLogsTab] = React.useState<'logs' | 'code'>('logs')
  const [phoenixDocked, setPhoenixDocked] = React.useState(false)
  const [crumbSlot, setCrumbSlot] = React.useState<HTMLElement | null>(null)
  const [actionSlot, setActionSlot] = React.useState<HTMLElement | null>(null)

  // Every navigation re-derives the sheet: closed only where a map can show,
  // unless the URL carries page state (a drill-down or a selected item).
  React.useEffect(() => {
    setSheetOpen(!mapAvailable || hasPageQuery())
    setInspector(null)
  }, [pathname, mapAvailable])

  const value = React.useMemo<ConsoleShellContextValue>(
    () => ({
      mapAvailable,
      mapKind,
      sheetOpen,
      setSheetOpen,
      inspector,
      setInspector,
      shortcutsOpen,
      setShortcutsOpen,
      shortcutsReturnFocus,
      logsOpen,
      setLogsOpen,
      logsTab,
      setLogsTab,
      phoenixDocked,
      setPhoenixDocked,
      crumbSlot,
      setCrumbSlot,
      actionSlot,
      setActionSlot,
    }),
    [mapAvailable, mapKind, sheetOpen, inspector, shortcutsOpen, setShortcutsOpen, logsOpen, logsTab, phoenixDocked, crumbSlot, actionSlot],
  )

  return <ConsoleShellContext.Provider value={value}>{children}</ConsoleShellContext.Provider>
}
