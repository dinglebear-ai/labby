'use client'

import * as React from 'react'
import Link from 'next/link'
import { usePathname } from 'next/navigation'
import type { LucideIcon } from 'lucide-react'
import { Keyboard, MessageSquareText, ScrollText, Settings } from 'lucide-react'

import { useConsoleShell } from '@/components/console/console-shell-context'
import type { ConsoleSpace, SpaceId } from '@/components/console/nav-model'
import { OPEN_PHOENIX_EVENT } from '@/lib/command-palette-events'

export type DockTool = { id: string; label: string; href: string; icon: LucideIcon; tip: string }

/** Logs and Settings: shown after the separator when the caller may open them. Logs toggles the drawer; its href is the full page the drawer links to. */
export const ORBIT_DOCK_TOOLS: DockTool[] = [
  { id: 'logs', label: 'Logs', href: '/logs', icon: ScrollText, tip: 'Logs — Ctrl+`' },
  { id: 'settings', label: 'Settings', href: '/settings', icon: Settings, tip: 'Settings' },
]

/**
 * The bottom glass dock: one button per visible space, then the tool buttons.
 * A space button navigates to the space's first item; on the active space it
 * reopens a sheet the operator closed to look at the map.
 */
export function OrbitDock({
  spaces,
  activeSpace,
  tools,
  pips = {},
  lastHrefs = {},
}: {
  spaces: ConsoleSpace[]
  activeSpace: SpaceId | null
  tools: DockTool[]
  /** Attention dots: a space, `phoenix` or a tool id that has something waiting. */
  pips?: Partial<Record<string, boolean>>
  /** The last page visited in each space; a space button returns there. */
  lastHrefs?: Partial<Record<string, string>>
}) {
  const { sheetOpen, setSheetOpen, setShortcutsOpen, logsOpen, setLogsOpen, phoenixDocked } = useConsoleShell()
  const pathname = usePathname() ?? '/'

  return (
    <nav aria-label="Spaces" data-orbit-dock className="orbit-glass orbit-dock">
      {spaces.map((space) => {
        const active = space.id === activeSpace
        const Icon = space.icon
        const href = lastHrefs[space.id] ?? space.items[0]?.href ?? '/'
        return (
          <Link
            key={space.id}
            href={href}
            className="orbit-dock-btn"
            aria-current={active ? 'page' : undefined}
            aria-label={space.label}
            title={`${space.label} — ⌘${space.key}`}
            data-space={space.id}
            onClick={(event) => {
              if (active && !sheetOpen) {
                event.preventDefault()
                setSheetOpen(true)
              }
            }}
          >
            <Icon size={20} strokeWidth={1.7} aria-hidden="true" />
            {active ? <span data-dock-label>{space.label}</span> : null}
            {pips[space.id] ? <span className="orbit-pip" aria-hidden="true" /> : null}
          </Link>
        )
      })}
      <span className="orbit-dock-sep" aria-hidden="true" />
      <button
        type="button"
        className="orbit-dock-btn orbit-dock-phoenix"
        aria-label="Phoenix"
        title="Phoenix — ⌘J"
        data-dock-tool="phoenix"
        aria-pressed={phoenixDocked}
        onClick={() => window.dispatchEvent(new Event(OPEN_PHOENIX_EVENT))}
      >
        <MessageSquareText size={20} strokeWidth={1.7} aria-hidden="true" />
        {pips.phoenix ? <span className="orbit-pip pink" aria-hidden="true" /> : null}
      </button>
      {tools.map((tool) => {
        const Icon = tool.icon
        // Logs toggles the drawer above the dock; the full page stays one link away inside it.
        if (tool.id === 'logs') {
          return (
            <button
              key={tool.id}
              type="button"
              className="orbit-dock-btn"
              aria-label={tool.label}
              aria-pressed={logsOpen}
              title={tool.tip}
              data-dock-tool={tool.id}
              onClick={() => setLogsOpen((open) => !open)}
            >
              <Icon size={20} strokeWidth={1.7} aria-hidden="true" />
              {pips[tool.id] ? <span className="orbit-pip" aria-hidden="true" /> : null}
            </button>
          )
        }
        return (
          <Link key={tool.id} href={tool.href} className="orbit-dock-btn" aria-label={tool.label} title={tool.tip} data-dock-tool={tool.id} aria-current={pathname.startsWith(tool.href) ? 'page' : undefined}>
            <Icon size={20} strokeWidth={1.7} aria-hidden="true" />
            {pips[tool.id] ? <span className="orbit-pip" aria-hidden="true" /> : null}
          </Link>
        )
      })}
      <button
        type="button"
        className="orbit-dock-btn"
        aria-label="Keyboard shortcuts"
        title="Shortcuts — ?"
        data-dock-tool="shortcuts"
        onClick={() => setShortcutsOpen(true)}
      >
        <Keyboard size={20} strokeWidth={1.7} aria-hidden="true" />
      </button>
    </nav>
  )
}
