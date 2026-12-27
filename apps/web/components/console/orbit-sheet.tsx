'use client'

import * as React from 'react'
import Link from 'next/link'
import { usePathname } from 'next/navigation'
import { X } from 'lucide-react'

import { CapabilityHealthBanner } from '@/components/console/capability-health-banner'
import { useConsoleShell } from '@/components/console/console-shell-context'
import { isNavItemActive, mapHrefForSpace, type ConsoleSpace } from '@/components/console/nav-model'
import { useRouter } from 'next/navigation'

/** Right edge of the sheet while an inspector (344px + gutters) is open. */
export const INSPECTOR_CLEARANCE = '384px'

/** Left edge of the sheet while Phoenix is docked as the 440px left column. */
export const PHOENIX_DOCKED_LEFT = '484px'

/** The `main` landmark, where the shell's skip link lands. */
export const SHEET_MAIN_ID = 'console-main'

/** Width of the fade on a side with more pills; `.orbit-pills` in globals.css uses the same. */
const PILL_FADE = 24

/** Marks the sides of the strip that have more pills, for the fade in globals.css. */
function markHiddenPills(strip: HTMLElement) {
  const end = strip.scrollWidth - strip.clientWidth
  strip.toggleAttribute('data-more-before', strip.scrollLeft > 1)
  strip.toggleAttribute('data-more-after', strip.scrollLeft < end - 1)
}

/** Scrolls the strip, and nothing around it, when the open page's pill is not fully in view. */
function showCurrentPill(strip: HTMLElement) {
  const pill = strip.querySelector<HTMLElement>('[aria-current="page"]')
  if (!pill) return
  const start = pill.offsetLeft - strip.offsetLeft
  const left = start - strip.scrollLeft
  if (left >= PILL_FADE && left + pill.offsetWidth <= strip.clientWidth - PILL_FADE) return
  strip.scrollLeft = start - (strip.clientWidth - pill.offsetWidth) / 2
}

/**
 * Keeps the open page's pill in view when the page or the strip's width changes. A new count or a
 * late font only changes the pills, so it moves the strip only if the user has not scrolled it.
 */
function usePillStrip(pages: string | undefined) {
  const ref = React.useRef<HTMLElement | null>(null)
  React.useLayoutEffect(() => {
    const strip = ref.current
    if (!strip) return
    showCurrentPill(strip)
    markHiddenPills(strip)
    const onScroll = () => markHiddenPills(strip)
    strip.addEventListener('scroll', onScroll, { passive: true })
    let width = strip.clientWidth
    let placed = strip.scrollLeft
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => {
      if (strip.clientWidth !== width || strip.scrollLeft === placed) {
        width = strip.clientWidth
        showCurrentPill(strip)
        placed = strip.scrollLeft
      }
      markHiddenPills(strip)
    })
    observer?.observe(strip)
    for (const pill of strip.children) observer?.observe(pill)
    return () => {
      strip.removeEventListener('scroll', onScroll)
      observer?.disconnect()
    }
  }, [pages])
  return ref
}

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
  const isActive = (item: ConsoleSpace['items'][number]) => (activeItemId !== undefined ? item.id === activeItemId : isNavItemActive(item.href, pathname))
  // Pages can join a space once the session is known, so the list is part of the key.
  const pillStrip = usePillStrip(space ? [space.id, space.items.find(isActive)?.id, ...space.items.map((item) => item.id)].join(' ') : undefined)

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
          <nav ref={pillStrip} aria-label={`${space.label} pages`} className="orbit-pills">
            {space.items.map((item) => {
              const active = isActive(item)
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
