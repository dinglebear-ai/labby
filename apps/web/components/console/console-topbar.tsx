'use client'

import * as React from 'react'
import { Search } from 'lucide-react'

import type { ConsoleStatusState } from '@/components/console/console-status-strip'
import { ConsoleNotifications } from '@/components/console/console-notifications'
import { AccountMenu } from '@/components/console/account-menu'
import { BrandMark } from '@/components/console/brand-mark'
import { OPEN_COMMAND_PALETTE_EVENT } from '@/lib/command-palette-events'
import { useCommandCatalog } from '@/lib/hooks/use-command-catalog'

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
export function ConsoleTopbar({ status }: { status: ConsoleStatusState }) {
  // Shares the palette's cached catalog request, so the count costs no extra fetch.
  const catalog = useCommandCatalog()
  const actionCount = catalog.data.reduce((sum, service) => sum + service.actions.length, 0)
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
        aria-label="Search and filter"
        className="orbit-glass orbit-command"
      >
        <Search size={16} strokeWidth={1.7} aria-hidden="true" style={{ flexShrink: 0 }} />
        <span data-search-label="1" style={{ flex: 1, textAlign: 'left', whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>
          {actionCount > 0 ? `Ask, search, or run any of ${actionCount} actions` : 'Ask, search, or run any action'}
        </span>
        <kbd data-search-shortcut="1" aria-hidden="true" className="orbit-kbd max-[520px]:!hidden">
          {modKey}K
        </kbd>
      </button>

      <div data-chrome-rail="right" className="orbit-chrome-rail" style={{ justifyContent: 'flex-end' }}>
        <ConsoleNotifications state={status} />
        <AccountMenu placement="topbar" />
      </div>
    </div>
  )
}
