'use client'

import * as React from 'react'

import { OrbitBadge, type OrbitTone } from '@/components/orbit/orbit-page'

/**
 * The prototype's `cards` page tile (mock.css `mk-tile`): icon box and badge,
 * title, two-line description and a two-part footer. A tile is a button, or a
 * link when `href` is set. Styles live in app/orbit/catalog.css.
 */
export type CatalogTileProps = {
  icon: React.ReactNode
  tone?: OrbitTone
  title: React.ReactNode
  badge?: { tone: OrbitTone; label: string }
  description?: React.ReactNode
  foot?: [React.ReactNode, React.ReactNode?]
  href?: string
  onClick?: () => void
  label?: string
}

export function CatalogTile({ icon, tone = 'accent', title, badge, description, foot, href, onClick, label }: CatalogTileProps) {
  const body = (
    <>
      <span className="catalog-tile-top">
        <span className={`orbit-icon-box orbit-tone-${tone}`} aria-hidden="true">{icon}</span>
        {badge ? <OrbitBadge tone={badge.tone}>{badge.label}</OrbitBadge> : null}
      </span>
      <span className="catalog-tile-title">{title}</span>
      {description ? <p>{description}</p> : null}
      {foot ? <span className="catalog-tile-foot"><span>{foot[0]}</span>{foot[1] ? <span>{foot[1]}</span> : null}</span> : null}
    </>
  )
  if (href) return <a href={href} className="catalog-tile" aria-label={label}>{body}</a>
  return <button type="button" className="catalog-tile" aria-label={label} onClick={onClick}>{body}</button>
}

export function CatalogTiles({ children, label }: { children: React.ReactNode; label?: string }) {
  return <div className="catalog-tiles" role={label ? 'group' : undefined} aria-label={label}>{children}</div>
}

/** Empty or unavailable state inside a glass card, worded as the page's own fact. */
export function CatalogEmpty({ children, action }: { children: React.ReactNode; action?: React.ReactNode }) {
  return (
    <section className="orbit-card">
      <div className="orbit-empty">{children}{action ? <div className="mt-3 flex justify-center">{action}</div> : null}</div>
    </section>
  )
}

/** Relative age for ISO timestamps, `—` when absent or unparseable. */
export function catalogAge(value?: string | null, now = Date.now()): string {
  if (!value) return '—'
  const time = Date.parse(value)
  if (!Number.isFinite(time)) return '—'
  const seconds = Math.max(0, Math.round((now - time) / 1000))
  if (seconds < 60) return 'just now'
  const minutes = Math.round(seconds / 60)
  if (minutes < 60) return `${minutes} min ago`
  const hours = Math.round(minutes / 60)
  if (hours < 48) return `${hours} h ago`
  return `${Math.round(hours / 24)} d ago`
}

/** Refresh interval in the largest whole unit it divides into. */
export function formatCadence(seconds: number): string {
  if (seconds % 86_400 === 0) return seconds === 86_400 ? 'Daily' : `Every ${seconds / 86_400} d`
  if (seconds % 3_600 === 0) return seconds === 3_600 ? 'Hourly' : `Every ${seconds / 3_600} h`
  if (seconds % 60 === 0) return `Every ${seconds / 60} min`
  return `Every ${seconds} s`
}
