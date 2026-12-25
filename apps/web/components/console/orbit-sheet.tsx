'use client'

import * as React from 'react'
import Link from 'next/link'
import { usePathname } from 'next/navigation'
import { X } from 'lucide-react'

import { CapabilityHealthBanner } from '@/components/console/capability-health-banner'
import { useConsoleShell } from '@/components/console/console-shell-context'
import { isNavItemActive, mapHrefForSpace, type ConsoleSpace } from '@/components/console/nav-model'
import { useRouter } from 'next/navigation'

/** Left edge of the sheet while Phoenix is docked as the 440px left column. */
/** Right edge of the sheet while an inspector (344px + gutters) is open. */
export const INSPECTOR_CLEARANCE = '384px'

export const PHOENIX_DOCKED_LEFT = '484px'

/** The `main` landmark, where the shell's skip link lands. */
export const SHEET_MAIN_ID = 'console-main'

/**
 * The glass sheet every page renders in. Its header carries the space, the
 * space's page pills and the AppHeader crumb/action slots; the body is the
 * console's single scroll container and `main` landmark.
 */
export function OrbitSheet({
  space,
  title,
  activeItemId,
  counts = {},
  children,
}: {
  space: ConsoleSpace | null
  title: string
  /** Overrides route matching for the active pill (Settings matches by page). */
  activeItemId?: string
  /** Queue counts shown on a pill, keyed by nav item id; zero shows nothing. */
  counts?: Partial<Record<string, number>>
  children: React.ReactNode
}) {
  const pathname = usePathname() ?? '/'
  const router = useRouter()
  const { setCrumbSlot, setActionSlot, setSheetOpen, mapAvailable, phoenixDocked, inspector } = useConsoleShell()
  const Icon = space?.icon

  return (
    <section
      data-orbit-sheet
      aria-label={space?.label ?? title}
      className="orbit-glass orbit-sheet"
      // The prototype narrows the sheet to 384px from the right while an inspector is open.
      style={{ left: phoenixDocked ? PHOENIX_DOCKED_LEFT : undefined, right: inspector ? INSPECTOR_CLEARANCE : undefined }}
    >
      <header data-topbar="1" data-sheet-head className="orbit-sheet-head">
        <span className="orbit-sheet-title">
          {Icon ? <Icon size={16} strokeWidth={1.8} aria-hidden="true" style={{ color: 'var(--aurora-accent-strong)' }} /> : null}
          {space?.label ?? title}
        </span>
        {space && space.items.length > 1 ? (
          <nav aria-label={`${space.label} pages`} className="orbit-pills">
            {space.items.map((item) => {
              const active = activeItemId !== undefined ? item.id === activeItemId : isNavItemActive(item.href, pathname)
              return (
                <Link
                  key={item.id}
                  href={item.href}
                  className="orbit-pill"
                  aria-current={active ? 'page' : undefined}
                  title={item.tooltip}
                >
                  {item.label}
                  {counts[item.id] ? <sup>{counts[item.id]}</sup> : null}
                </Link>
              )
            })}
          </nav>
        ) : null}
        <div ref={setCrumbSlot} data-crumb-slot className="orbit-crumbs" />
        <div style={{ flex: 1 }} />
        <div ref={setActionSlot} data-actioncluster="1" className="empty:!hidden" style={{ flexShrink: 0, display: 'flex', alignItems: 'center', gap: 5 }} />
        <button
          type="button"
          className="orbit-icon-btn"
          aria-label="Back to the map"
          title="Back to the map — Esc"
          onClick={() => (mapAvailable ? setSheetOpen(false) : router.push(mapHrefForSpace(space?.id ?? null)))}
        >
          <X size={16} strokeWidth={1.8} aria-hidden="true" />
        </button>
      </header>
      <main id={SHEET_MAIN_ID} tabIndex={-1} data-main-scroll="1" className="orbit-sheet-body outline-none">
        {/* The prototype raises degraded capabilities only where they matter: Servers, Browsers and Doctor. */}
        {/^\/(gateways|browsers|settings\/doctor)\b/.test(pathname) ? <CapabilityHealthBanner /> : null}
        {children}
      </main>
    </section>
  )
}
