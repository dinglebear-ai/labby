'use client'

import * as React from 'react'
import Link from 'next/link'
import type { LucideIcon } from 'lucide-react'
import { Keyboard, ScrollText, Settings } from 'lucide-react'

import { useConsoleShell } from '@/components/console/console-shell-context'
import type { ConsoleSpace, SpaceId } from '@/components/console/nav-model'

export type DockTool = { id: string; label: string; href: string; icon: LucideIcon; tip: string }

/** Logs and Settings: shown after the separator when the caller may open them. */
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
}: {
  spaces: ConsoleSpace[]
  activeSpace: SpaceId | null
  tools: DockTool[]
}) {
  const { sheetOpen, setSheetOpen, setShortcutsOpen } = useConsoleShell()

  return (
    <nav aria-label="Spaces" data-orbit-dock className="orbit-glass orbit-dock">
      {spaces.map((space) => {
        const active = space.id === activeSpace
        const Icon = space.icon
        const href = space.items[0]?.href ?? '/'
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
          </Link>
        )
      })}
      {tools.length ? <span className="orbit-dock-sep" aria-hidden="true" /> : null}
      {tools.map((tool) => {
        const Icon = tool.icon
        return (
          <Link key={tool.id} href={tool.href} className="orbit-dock-btn" aria-label={tool.label} title={tool.tip} data-dock-tool={tool.id}>
            <Icon size={20} strokeWidth={1.7} aria-hidden="true" />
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
