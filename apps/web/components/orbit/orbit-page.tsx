'use client'

import * as React from 'react'
import Link from 'next/link'
import { toast } from 'sonner'
import { ArrowRight, Search, TriangleAlert, X, type LucideIcon } from 'lucide-react'

import { useMayOpenPage } from '@/components/auth/page-access'
import { useOptionalConsoleShell } from '@/components/console/console-shell-context'

/**
 * The Orbit page kit: the prototype's page pattern as small components every
 * page composes — a page head, an optional banner, a filter toolbar with
 * chips, glass cards and a grid table. Styling lives in globals.css under
 * `.orbit-page-*`, `.orbit-card`, `.orbit-tbl` and friends.
 */

export type OrbitTone = 'success' | 'warn' | 'error' | 'accent' | 'protocol' | 'pink' | 'neutral'

export function OrbitPageHead({
  eyebrow,
  title,
  sub,
  badge,
  actions,
}: {
  eyebrow: string
  title: React.ReactNode
  sub?: React.ReactNode
  badge?: { tone: OrbitTone; label: string; icon?: LucideIcon; pulse?: boolean }
  actions?: React.ReactNode
}) {
  return (
    <div className="orbit-page-head" data-orbit-page-head>
      <div className="orbit-page-titles">
        <span className="orbit-page-eyebrow">{eyebrow}</span>
        <div className="orbit-page-title-row">
          <h1 className="orbit-page-title">{title}</h1>
          {badge ? <OrbitBadge tone={badge.tone} icon={badge.icon} pulse={badge.pulse}>{badge.label}</OrbitBadge> : null}
        </div>
        {sub ? <p className="orbit-page-sub">{sub}</p> : null}
      </div>
      {actions ? <div className="orbit-page-actions">{actions}</div> : null}
    </div>
  )
}

export function OrbitButton({
  tone = 'outline',
  icon,
  children,
  className,
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & { tone?: 'outline' | 'primary' | 'ghost'; icon?: React.ReactNode }) {
  return (
    <button type="button" data-visible-label className={`orbit-btn orbit-btn-${tone}${className ? ` ${className}` : ''}`} {...props}>
      {icon}
      {children}
    </button>
  )
}

export function OrbitBadge({ tone, icon: Icon, pulse, children }: { tone: OrbitTone; icon?: LucideIcon; pulse?: boolean; children: React.ReactNode }) {
  return (
    <span className={`orbit-badge orbit-badge-${tone}`}>
      {Icon
        ? <Icon size={12} strokeWidth={2.4} className={pulse ? 'orbit-pulse' : undefined} aria-hidden="true" />
        : <span className={`orbit-dot orbit-dot-${tone}${pulse ? ' orbit-pulse' : ''}`} aria-hidden="true" />}
      {children}
    </span>
  )
}

export function OrbitBanner({ title, children, action }: { title: React.ReactNode; children?: React.ReactNode; action?: React.ReactNode }) {
  return (
    <div className="orbit-banner" role="status">
      <TriangleAlert size={16} strokeWidth={1.8} aria-hidden="true" style={{ color: 'var(--aurora-warn)', flexShrink: 0 }} />
      <span className="orbit-banner-text"><b>{title}</b>{children ? <> <span className="orbit-muted">{children}</span></> : null}</span>
      {action ? <span className="orbit-banner-action">{action}</span> : null}
    </div>
  )
}

export function OrbitToolbar({
  search,
  onSearch,
  placeholder,
  chips,
  active,
  onChip,
  beside,
  children,
}: {
  search: string
  onSearch: (value: string) => void
  placeholder: string
  chips?: ReadonlyArray<{ id: string; label: string; count?: number }>
  active?: string
  onChip?: (id: string) => void
  /** A choice that belongs to the search field, right after it. */
  beside?: React.ReactNode
  children?: React.ReactNode
}) {
  return (
    <div className="orbit-toolbar">
      <label className="orbit-search">
        <Search size={16} strokeWidth={1.7} aria-hidden="true" />
        <input className="orbit-input" aria-label={placeholder} placeholder={placeholder} value={search} onChange={(event) => onSearch(event.target.value)} />
      </label>
      {beside}
      {chips ? (
        <div className="orbit-chips" role="group" aria-label="Filter">
          {chips.map((chip) => (
            <button key={chip.id} type="button" className="orbit-filter-chip" aria-pressed={active === chip.id} onClick={() => onChip?.(chip.id)}>
              {chip.label}
              {typeof chip.count === 'number' ? <span className="orbit-chip-count">{chip.count}</span> : null}
            </button>
          ))}
        </div>
      ) : null}
      {children ? <div className="orbit-toolbar-extra">{children}</div> : null}
    </div>
  )
}

export function OrbitCard({ title, actions, children, className }: { title?: React.ReactNode; actions?: React.ReactNode; children: React.ReactNode; className?: string }) {
  return (
    <section className={`orbit-card${className ? ` ${className}` : ''}`}>
      {title || actions ? (
        <div className="orbit-card-head">
          {title ? <h2 className="orbit-card-title">{title}</h2> : <span />}
          {actions}
        </div>
      ) : null}
      {children}
    </section>
  )
}

export type OrbitColumn<Row> = {
  id: string
  label: string
  /** CSS grid track, e.g. `1.4fr` or `100px`. */
  width: string
  render: (row: Row) => React.ReactNode
  align?: 'end'
}

/**
 * Column template shared by the header and every row. Each row is its own
 * grid, so `fr` tracks get a zero minimum: otherwise one long cell widens its
 * own row's columns and they drift from the header.
 */
export function orbitTableTemplate(widths: readonly string[], trailingWidth = '40px'): string {
  return [...widths.map((width) => (/^\d*\.?\d+fr$/.test(width) ? `minmax(0, ${width})` : width)), trailingWidth].join(' ')
}

/**
 * Grid table: uppercase header, 52px rows with hairline separators, a row
 * click target and a trailing cell for row actions or the open arrow.
 */
type TableInspectorDisplay = Pick<React.ComponentProps<typeof OrbitInspector>, 'title' | 'meta' | 'fields'>

// The shell keeps the inspector node while table props refresh. Update just the
// displayed fields without replacing the chosen inspector or its action callbacks.
function rowInspectorDisplay(initial: TableInspectorDisplay) {
  let current = initial
  const listeners = new Set<() => void>()
  return {
    read: () => current,
    subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener) } },
    update: (next: TableInspectorDisplay) => { current = next; listeners.forEach((listener) => listener()) },
  }
}

function TableRowInspector({ display, ...props }: Omit<React.ComponentProps<typeof OrbitInspector>, keyof TableInspectorDisplay> & { display: ReturnType<typeof rowInspectorDisplay> }) {
  const values = React.useSyncExternalStore(display.subscribe, display.read, display.read)
  return <OrbitInspector {...props} {...values} />
}

export function OrbitTable<Row>({
  columns,
  rows,
  rowKey,
  onOpen,
  canOpen,
  rowHref,
  rowLabel,
  trailing,
  empty = 'Nothing matches. Clear the filter to see everything.',
  minWidth = 760,
  trailingWidth,
  inspect,
  title,
}: {
  columns: ReadonlyArray<OrbitColumn<Row>>
  rows: readonly Row[]
  rowKey: (row: Row) => string
  onOpen?: (row: Row) => void
  /** False for a row `onOpen` may not open for this session: it can still be selected, but offers no way in. */
  canOpen?: (row: Row) => boolean
  /** Makes the whole row a link (a stretched anchor), so no router is needed. */
  rowHref?: (row: Row) => string
  rowLabel?: (row: Row) => string
  trailing?: (row: Row) => React.ReactNode
  empty?: React.ReactNode
  minWidth?: number
  /** Width of the trailing action cell; fixed so rows stay on the header grid. */
  trailingWidth?: string
  /**
   * Inside the console a click selects the row and opens an inspector (the
   * prototype's behaviour); double-click or Enter opens it. Pass a renderer for
   * a richer inspector, or `false` to keep click-to-open.
   */
  inspect?: false | ((row: Row, close: () => void) => React.ReactNode)
  /** Page name shown as the auto-inspector's meta line. */
  title?: string
}) {
  const template = orbitTableTemplate(columns.map((column) => column.width), trailingWidth)
  const shell = useOptionalConsoleShell()
  const selecting = Boolean(shell) && inspect !== false && Boolean(onOpen || rowHref)
  const [selectedKey, setSelectedKey] = React.useState<string | null>(null)
  const links = React.useRef(new Map<string, HTMLAnchorElement>())
  const passThrough = React.useRef(false)
  const shown = React.useRef<React.ReactNode>(null)
  const display = React.useRef<ReturnType<typeof rowInspectorDisplay> | null>(null)
  const displayOf = (row: Row): TableInspectorDisplay => ({
    title: rowLabel?.(row)?.split(', ')[0] ?? rowKey(row),
    meta: title,
    fields: columns.slice(1).map((column) => ({ label: column.label, value: column.render(row) })),
  })
  // Another surface (Escape, a second table, a map) closed or replaced the inspector: let the row go.
  const inspector = shell?.inspector ?? null
  React.useEffect(() => { if (!inspector || inspector !== shown.current) setSelectedKey(null) }, [inspector])
  React.useEffect(() => {
    if (!selectedKey || !inspector || inspector !== shown.current || !display.current) return
    const row = rows.find((candidate) => rowKey(candidate) === selectedKey)
    if (row) display.current.update(displayOf(row))
    else display.current.update({ ...display.current.read(), meta: [title, 'Not in current list'].filter(Boolean).join(' · ') })
  })

  const opens = (row: Row) => Boolean(rowHref || (onOpen && (canOpen?.(row) ?? true)))
  const openRow = (row: Row) => {
    const link = links.current.get(rowKey(row))
    if (link) {
      passThrough.current = true
      link.click()
    } else if (opens(row)) onOpen?.(row)
  }
  const selectRow = (row: Row) => {
    const key = rowKey(row)
    const close = () => { setSelectedKey(null); shell?.setInspector(null) }
    setSelectedKey(key)
    const values = typeof inspect === 'function' ? null : rowInspectorDisplay(displayOf(row))
    display.current = values
    shown.current = values
      ? <TableRowInspector
          key={key}
          icon={ArrowRight}
          display={values}
          secondary={rowHref ? { label: 'Copy link', run: async () => {
            try {
              await navigator.clipboard.writeText(new URL(rowHref(row), window.location.href).toString())
              toast.success('Link copied')
            } catch {
              toast.error('Could not copy link. Use the row link to copy its address.')
            }
          } } : undefined}
          primary={opens(row) ? { label: 'Open', run: () => openRow(row) } : undefined}
          onClose={close}
        />
      : typeof inspect === 'function' ? inspect(row, close) : null
    shell?.setInspector(shown.current)
  }
  const step = (from: Row, delta: 1 | -1, element: HTMLElement) => {
    const index = rows.findIndex((candidate) => rowKey(candidate) === rowKey(from))
    const next = rows[index + delta]
    if (!next) return
    selectRow(next)
    const target = links.current.get(rowKey(next)) ?? (delta > 0 ? element.nextElementSibling : element.previousElementSibling)
    if (target instanceof HTMLElement) target.focus()
  }
  return (
    <section className="orbit-card orbit-table-wrap">
      <div className="orbit-tbl" role="table" style={{ minWidth }}>
        <div className="orbit-th" role="row" style={{ gridTemplateColumns: template }}>
          {columns.map((column) => (
            <span key={column.id} role="columnheader" style={column.align === 'end' ? { textAlign: 'right' } : undefined}>{column.label}</span>
          ))}
          <span aria-hidden="true" />
        </div>
        {rows.map((row) => (
          <div
            key={rowKey(row)}
            role="row"
            className="orbit-tr"
            data-orbit-row={rowKey(row)}
            // One tab stop per row. A linked row's stop is its link, which also carries the name;
            // the row itself only takes the focus of a click beside the link.
            tabIndex={opens(row) || selecting ? (rowHref ? -1 : 0) : undefined}
            aria-label={rowHref ? undefined : rowLabel?.(row)}
            aria-selected={selecting ? selectedKey === rowKey(row) : undefined}
            style={{ gridTemplateColumns: template, cursor: canOpen && !opens(row) && !selecting ? 'default' : undefined }}
            onClick={(event) => {
              if ((event.target as HTMLElement).closest('button, a:not(.orbit-tr-link), input, [role="menuitem"]')) return
              if (selecting) selectRow(row)
              else if (opens(row)) onOpen?.(row)
            }}
            onDoubleClick={(event) => {
              if (!selecting || (event.target as HTMLElement).closest('button, a:not(.orbit-tr-link), input, [role="menuitem"]')) return
              openRow(row)
            }}
            onKeyDown={(event) => {
              const onLink = selecting && event.target === links.current.get(rowKey(row))
              if (event.target !== event.currentTarget && !onLink) return
              const modified = event.metaKey || event.ctrlKey || event.altKey
              if (event.key === 'Enter') {
                // The browser opens a link in a new tab or window.
                if (onLink && (modified || event.shiftKey)) return
                event.preventDefault()
                if (event.repeat) return // A held key is still the first press.
                if (selecting && selectedKey !== rowKey(row)) selectRow(row)
                else openRow(row)
              }
              if (modified) return // Ctrl/⌘+J is the shell's.
              if (selecting && (event.key === 'j' || event.key === 'ArrowDown')) { event.preventDefault(); step(row, 1, event.currentTarget) }
              if (selecting && (event.key === 'k' || event.key === 'ArrowUp')) { event.preventDefault(); step(row, -1, event.currentTarget) }
            }}
          >
            {columns.map((column, index) => (
              <span key={column.id} role="cell" className="orbit-td" style={column.align === 'end' ? { textAlign: 'right' } : undefined}>
                {/* A row may hold only cells, so the link sits in the first one and is stretched over the row. */}
                {index === 0 && rowHref ? (
                  <Link
                    href={rowHref(row)}
                    ref={(element) => { if (element) links.current.set(rowKey(row), element); else links.current.delete(rowKey(row)) }}
                    className="orbit-tr-link"
                    aria-label={rowLabel?.(row) ?? 'Open'}
                    onClick={(event) => {
                      // A plain click selects; double-click, Enter and modified clicks open.
                      if (passThrough.current) { passThrough.current = false; return }
                      if (selecting && !event.metaKey && !event.ctrlKey && !event.shiftKey && event.button === 0) event.preventDefault()
                    }}
                  />
                ) : null}
                {column.render(row)}
              </span>
            ))}
            <span role="cell" className="orbit-td orbit-td-trail">
              {trailing ? trailing(row) : opens(row) ? <ArrowRight size={14} className="orbit-row-open" aria-hidden="true" /> : null}
            </span>
          </div>
        ))}
        {rows.length === 0 ? <div className="orbit-empty">{empty}</div> : null}
      </div>
    </section>
  )
}

export function OrbitCellName({ icon, tone = 'accent', mono, children }: { icon: React.ReactNode; tone?: OrbitTone; mono?: boolean; children: React.ReactNode }) {
  return (
    <span className="orbit-cell-name">
      <span className={`orbit-icon-box orbit-tone-${tone}`} aria-hidden="true">{icon}</span>
      <span className={mono ? 'orbit-mono' : undefined}>{children}</span>
    </span>
  )
}

/** Proportional bar for a share of the busiest row (used where no series exists). */
export function OrbitMeter({ value, max, tone = 'accent' }: { value: number; max: number; tone?: OrbitTone }) {
  const pct = max > 0 && value > 0 ? Math.max(4, Math.round((value / max) * 100)) : 0
  return (
    <span className={`orbit-meter orbit-tone-${tone}`} aria-hidden="true">
      <span style={{ width: `${pct}%` }} />
    </span>
  )
}

export type InspectorAction = { label: string; icon: LucideIcon; action: string; danger?: boolean; busy?: boolean; run: () => void }
export type InspectorLink = { label: string; href?: string; run?: () => void }

/** Area and line paths for a sparkline in a 100×40 box; flat when there is no traffic. */
export function sparkPaths(series: readonly number[]): { line: string; area: string } | null {
  if (series.length < 2) return null
  const max = Math.max(...series, 0)
  const points = series.map((value, index) => [(index / (series.length - 1)) * 100, 36 - (max > 0 ? (value / max) * 30 : 0)])
  const line = `M${points.map(([x, y]) => `${x.toFixed(1)} ${y.toFixed(1)}`).join(' L')}`
  return { line, area: `${line} L100 40 L0 40 Z` }
}

/**
 * The Orbit prototype's inspector: icon box, title and meta, badges, a big
 * figure with an optional sparkline, fields, a list, an ACTIONS list and a
 * secondary/primary footer. A footer link shows only when the session may
 * open its page.
 */
export function OrbitInspector({
  icon: Icon,
  tone = 'accent',
  title,
  mono,
  meta,
  badges = [],
  big,
  bigLabel,
  bigTone,
  spark,
  fields = [],
  list,
  actions = [],
  secondary,
  primary,
  onClose,
  children,
}: {
  icon: LucideIcon
  tone?: OrbitTone
  title: string
  mono?: boolean
  meta?: string
  badges?: Array<{ tone: OrbitTone; label: string; icon?: LucideIcon }>
  big?: string
  bigLabel?: string
  bigTone?: 'accent' | 'warn'
  spark?: readonly number[]
  fields?: Array<{ label: string; value: React.ReactNode; mono?: boolean }>
  list?: { title: string; rows: Array<{ a: string; b: string }>; empty?: string }
  actions?: InspectorAction[]
  secondary?: InspectorLink
  primary?: InspectorLink
  onClose: () => void
  children?: React.ReactNode
}) {
  const paths = spark ? sparkPaths(spark) : null
  const mayOpen = useMayOpenPage()
  const offered = (link: InspectorLink | undefined) => link && (!link.href || mayOpen(link.href)) ? link : undefined
  const footer = { secondary: offered(secondary), primary: offered(primary) }
  const footerButton = (link: InspectorLink, primaryTone: boolean) => link.href
    ? <Link href={link.href} className={`orbit-btn orbit-btn-sm${primaryTone ? ' orbit-btn-primary' : ' orbit-btn-ghost'}`} style={primaryTone ? { marginLeft: 'auto' } : undefined}>{link.label}{primaryTone ? <ArrowRight aria-hidden="true" /> : null}</Link>
    : <OrbitButton tone={primaryTone ? 'primary' : 'ghost'} onClick={link.run} style={primaryTone ? { marginLeft: 'auto' } : undefined}>{link.label}{primaryTone ? <ArrowRight aria-hidden="true" /> : null}</OrbitButton>
  return (
    <div className="orbit-insp" data-inspector>
      <div className="orbit-insp-head">
        <span className={`orbit-icon-box orbit-insp-icon orbit-tone-${tone}`}><Icon aria-hidden="true" /></span>
        <div className="orbit-insp-title-wrap">
          <div className={`orbit-insp-title${mono ? ' mono' : ''}`} title={title}>{title}</div>
          {meta ? <span className="orbit-insp-meta">{meta}</span> : null}
        </div>
        <button type="button" className="orbit-icon-btn" aria-label="Close details" title="Close — Esc" onClick={onClose}>
          <X size={16} strokeWidth={1.8} aria-hidden="true" />
        </button>
      </div>
      <div className="orbit-insp-body">
        {badges.length ? <div className="orbit-insp-badges">{badges.map((badge) => <OrbitBadge key={badge.label} tone={badge.tone} icon={badge.icon}>{badge.label}</OrbitBadge>)}</div> : null}
        {big ? (
          <div className="orbit-insp-big">
            <span className={bigTone === 'warn' ? 'warn' : undefined}>{big}</span>
            {bigLabel ? <small>{bigLabel}</small> : null}
          </div>
        ) : null}
        {paths ? (
          <svg className="orbit-insp-spark" viewBox="0 0 100 40" preserveAspectRatio="none" aria-hidden="true">
            <path className="fill" d={paths.area} />
            <path className="line" d={paths.line} />
          </svg>
        ) : null}
        {children}
        {fields.length ? (
          <dl className="orbit-insp-fields">
            {fields.map((field) => (
              <React.Fragment key={field.label}>
                <dt>{field.label}</dt>
                <dd className={field.mono ? 'mono' : undefined}>{field.value}</dd>
              </React.Fragment>
            ))}
          </dl>
        ) : null}
        {list ? (
          <div className="orbit-insp-list">
            <span className="orbit-eyebrow">{list.title}</span>
            {list.rows.length
              ? list.rows.map((row) => <div key={row.a} className="orbit-insp-row"><span>{row.a}</span><small>{row.b}</small></div>)
              : <span className="orbit-muted">{list.empty ?? 'Nothing yet.'}</span>}
          </div>
        ) : null}
        {actions.length ? (
          <div className="orbit-insp-actions">
            <span className="orbit-eyebrow">Actions</span>
            {actions.map((action) => {
              const ActionIcon = action.icon
              return (
                <button key={action.action} type="button" className={`orbit-insp-action${action.danger ? ' danger' : ''}`} disabled={action.busy} onClick={action.run}>
                  <ActionIcon size={14} aria-hidden="true" />
                  <span>{action.label}</span>
                  <small>{action.action}</small>
                </button>
              )
            })}
          </div>
        ) : null}
      </div>
      {footer.secondary || footer.primary ? (
        <div className="orbit-insp-foot">
          {footer.secondary ? footerButton(footer.secondary, false) : null}
          {footer.primary ? footerButton(footer.primary, true) : null}
        </div>
      ) : null}
    </div>
  )
}

