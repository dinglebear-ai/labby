'use client'

import * as React from 'react'
import { Search } from 'lucide-react'

import { ConsoleStatusStrip, useConsoleStatus } from '@/components/console/console-status-strip'
import { ConsoleNotifications } from '@/components/console/console-notifications'
import { AccountMenu, WorkspaceSwitcher } from '@/components/console/account-menu'
import { BrandMark } from '@/components/console/brand-mark'
import { OPEN_COMMAND_PALETTE_EVENT } from '@/lib/command-palette-events'

function isMacOS() {
  if (typeof navigator === 'undefined') return false
  return /mac/i.test(navigator.platform || navigator.userAgent)
}

/**
 * Floating top chrome over the backdrop: the brand mark on the left, the
 * command pill centred between two equal rails, and the status, notification,
 * workspace and account cluster on the right. Page breadcrumbs and actions
 * live in the sheet header, not here.
 */
export function ConsoleTopbar() {
  const status = useConsoleStatus(true)
  const [modKey, setModKey] = React.useState('⌘')

  React.useEffect(() => {
    setModKey(isMacOS() ? '⌘' : 'Ctrl')
  }, [])

  const openPalette = React.useCallback(() => {
    window.dispatchEvent(new Event(OPEN_COMMAND_PALETTE_EVENT))
  }, [])

  return (
    <div data-orbit-chrome className="orbit-chrome">
      <div data-chrome-rail="left" className="orbit-chrome-rail">
        <BrandMark />
      </div>

      <button
        type="button"
        data-searchbar="1"
        onClick={openPalette}
        aria-label="Search or run a command"
        className="orbit-glass orbit-command"
      >
        <Search size={16} strokeWidth={1.7} aria-hidden="true" style={{ flexShrink: 0 }} />
        <span data-search-label="1" style={{ flex: 1, textAlign: 'left', whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>
          Ask, search, or run an action
        </span>
        <kbd data-search-shortcut="1" aria-hidden="true" className="orbit-kbd max-[520px]:!hidden">
          {modKey}K
        </kbd>
      </button>

      <div data-chrome-rail="right" className="orbit-chrome-rail" style={{ justifyContent: 'flex-end' }}>
        <ConsoleStatusStrip state={status} />
        <ConsoleNotifications state={status} />
        <WorkspaceSwitcher />
        <AccountMenu placement="topbar" />
      </div>
    </div>
  )
}
