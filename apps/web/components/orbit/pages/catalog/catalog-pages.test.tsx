import assert from 'node:assert/strict'
import test from 'node:test'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { AppRouterContext } from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext, SearchParamsContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import type { SkillLibraryItem } from '@/lib/api/skill-library-client'
import { catalogAge, formatCadence } from './catalog-tile'
import { CatalogArtifactsPage } from './artifacts-page'
import { skillState, CatalogSkillsPage } from './skills-page'

const NOW = Date.parse('2026-12-04T12:00:00Z')

function head(html: string) {
  return {
    eyebrow: html.match(/class="orbit-page-eyebrow">([^<]*)</)?.[1],
    title: html.match(/class="orbit-page-title">([^<]*)</)?.[1],
    sub: html.match(/class="orbit-page-sub">([^<]*)</)?.[1],
  }
}

function withParams(node: React.ReactNode, params = '') {
  const router = { push() {}, replace() {}, refresh() {}, back() {}, forward() {}, prefetch() {} }
  return <AppRouterContext.Provider value={router as never}><PathnameContext.Provider value="/library"><SearchParamsContext.Provider value={new URLSearchParams(params) as never}>{node}</SearchParamsContext.Provider></PathnameContext.Provider></AppRouterContext.Provider>
}

test('every catalog page opens with the prototype head', () => {
  const pages: Array<[React.ReactNode, string, string, string]> = [
    [withParams(<CatalogArtifactsPage />), 'Catalog · Library', 'Artifacts', 'Everything in your library, private and shared. Make, import, check, turn on and archive versions.'],
    [withParams(<CatalogSkillsPage />), 'Catalog · Library', 'Skills', 'Skills your apps load through Labby. For each server you choose whether to trust and share its skills.'],
  ]
  for (const [node, eyebrow, title, sub] of pages) {
    const html = renderToStaticMarkup(node)
    const found = head(html)
    assert.equal(found.eyebrow, eyebrow, title)
    assert.equal(found.title, title)
    if (sub) assert.equal(found.sub?.replace(/&#x27;/g, "'"), sub)
    assert.doesNotMatch(html, /data-console-hero/, `${title} has no old hero`)
  }
})

test('skill state separates active, pending-update, draft and archived revisions', () => {
  const item = (patch: Partial<SkillLibraryItem>): SkillLibraryItem => ({ artifact_id: 'a', name: 'n', archived: false, latest_revision_id: 'r2', active_revision_id: 'r2', visibility: 'private', access_label: 'Personal', can_mutate: true, owner: { relationship: 'owner' }, provenance: { source: 'labby' }, materialized: true, current_generation: 1, published_library_version: 1, allowed_actions: [], latest_revision_files: [], ...patch })
  assert.equal(skillState(item({})).label, 'Active')
  assert.equal(skillState(item({ active_revision_id: 'r1' })).label, 'Update')
  assert.equal(skillState(item({ active_revision_id: null })).label, 'Draft')
  assert.equal(skillState(item({ archived: true })).label, 'Archived')
})

test('catalog age renders relative times and dashes unknown values', () => {
  assert.equal(catalogAge(undefined, NOW), '—')
  assert.equal(catalogAge('not a date', NOW), '—')
  assert.equal(catalogAge('2026-12-04T11:59:30Z', NOW), 'just now')
  assert.equal(catalogAge('2026-12-04T11:15:00Z', NOW), '45 min ago')
  assert.equal(catalogAge('2026-12-01T12:00:00Z', NOW), '3 d ago')
})

test('cadence names the largest whole unit of a refresh interval', () => {
  assert.equal(formatCadence(3600), 'Hourly')
  assert.equal(formatCadence(86_400), 'Daily')
  assert.equal(formatCadence(900), 'Every 15 min')
  assert.equal(formatCadence(7), 'Every 7 s')
})
