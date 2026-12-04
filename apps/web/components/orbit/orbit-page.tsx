'use client'

import * as React from 'react'
import Link from 'next/link'
import { ArrowRight, Search, TriangleAlert } from 'lucide-react'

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
  badge?: { tone: OrbitTone; label: string; pulse?: boolean }
  actions?: React.ReactNode
}) {
  return (
    <div className="orbit-page-head" data-orbit-page-head>
      <div className="orbit-page-titles">
        <span className="orbit-page-eyebrow">{eyebrow}</span>
        <div className="orbit-page-title-row">
          <h1 className="orbit-page-title">{title}</h1>
          {badge ? <OrbitBadge tone={badge.tone} pulse={badge.pulse}>{badge.label}</OrbitBadge> : null}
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

export function OrbitBadge({ tone, pulse, children }: { tone: OrbitTone; pulse?: boolean; children: React.ReactNode }) {
  return (
    <span className={`orbit-badge orbit-badge-${tone}`}>
      <span className={`orbit-dot orbit-dot-${tone}${pulse ? ' orbit-pulse' : ''}`} aria-hidden="true" />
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
  children,
}: {
  search: string
  onSearch: (value: string) => void
  placeholder: string
  chips?: ReadonlyArray<{ id: string; label: string; count?: number }>
  active?: string
  onChip?: (id: string) => void
  children?: React.ReactNode
}) {
  return (
    <div className="orbit-toolbar">
      <label className="orbit-search">
        <Search size={16} strokeWidth={1.7} aria-hidden="true" />
        <input className="orbit-input" aria-label={placeholder} placeholder={placeholder} value={search} onChange={(event) => onSearch(event.target.value)} />
      </label>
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
export function OrbitTable<Row>({
  columns,
  rows,
  rowKey,
  onOpen,
  rowHref,
  rowLabel,
  trailing,
  empty = 'Nothing matches. Clear the filter to see everything.',
  minWidth = 760,
  trailingWidth,
}: {
  columns: ReadonlyArray<OrbitColumn<Row>>
  rows: readonly Row[]
  rowKey: (row: Row) => string
  onOpen?: (row: Row) => void
  /** Makes the whole row a link (a stretched anchor), so no router is needed. */
  rowHref?: (row: Row) => string
  rowLabel?: (row: Row) => string
  trailing?: (row: Row) => React.ReactNode
  empty?: React.ReactNode
  minWidth?: number
  /** Width of the trailing action cell; fixed so rows stay on the header grid. */
  trailingWidth?: string
}) {
  const template = orbitTableTemplate(columns.map((column) => column.width), trailingWidth)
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
            tabIndex={onOpen ? 0 : undefined}
            aria-label={rowLabel?.(row)}
            style={{ gridTemplateColumns: template }}
            onClick={(event) => {
              if ((event.target as HTMLElement).closest('button, a, input, [role="menuitem"]')) return
              onOpen?.(row)
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && event.target === event.currentTarget) onOpen?.(row)
            }}
          >
            {rowHref ? <Link href={rowHref(row)} className="orbit-tr-link" aria-label={rowLabel?.(row) ?? 'Open'} /> : null}
            {columns.map((column) => (
              <span key={column.id} role="cell" className="orbit-td" style={column.align === 'end' ? { textAlign: 'right' } : undefined}>{column.render(row)}</span>
            ))}
            <span role="cell" className="orbit-td orbit-td-trail">
              {trailing ? trailing(row) : onOpen || rowHref ? <ArrowRight size={14} className="orbit-row-open" aria-hidden="true" /> : null}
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
