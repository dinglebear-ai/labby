import assert from 'node:assert/strict'
import test from 'node:test'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { AppRouterContext } from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext, SearchParamsContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import type { DepotArtifact, DepotIngestJob, DepotSource } from '@/lib/api/depot-client'
import type { SkillBundleSummary } from '@/lib/api/artifact-control-client'
import type { SkillLibraryItem } from '@/lib/api/skill-library-client'
import { catalogAge } from './catalog-tile'
import { formatCadence, sourceStatus, CatalogSourcesPage } from './sources-page'
import { jobDuration, jobStatus, CatalogJobsPage } from './jobs-page'
import { formatBytes, uploadStatus, CatalogUploadsPage, type SessionUpload } from './uploads-page'
import { bundleState, bundleVisibility, CatalogBundlesPage } from './bundles-page'
import { needsReview, publicationState, CatalogPublishingPage } from './publishing-page'
import { artifactKindChips, CatalogArtifactsPage } from './artifacts-page'
import { skillState, CatalogSkillsPage } from './skills-page'
import { discoverFoot, discoverTone, CatalogDiscoverPage } from './discover-page'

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
  return <AppRouterContext.Provider value={router as never}><PathnameContext.Provider value="/depot"><SearchParamsContext.Provider value={new URLSearchParams(params) as never}>{node}</SearchParamsContext.Provider></PathnameContext.Provider></AppRouterContext.Provider>
}

test('every catalog page opens with the prototype head', () => {
  const pages: Array<[React.ReactNode, string, string, string]> = [
    [<CatalogSourcesPage key="s" />, 'Catalog · Manage', 'Sources', 'Repositories and providers the catalog ingests from, with refresh cadence.'],
    [<CatalogJobsPage key="j" />, 'Catalog · Manage', 'Jobs', 'Ingest, publish and lifecycle jobs. Failed ones can be retried.'],
    [<CatalogUploadsPage key="u" />, 'Catalog · Manage', 'Uploads', 'Skill archives and marketplace JSON you uploaded for ingest.'],
    [<CatalogPublishingPage key="p" />, 'Catalog · Manage', 'Publishing', 'Publication, visibility, license and review for artifacts leaving your library.'],
    [<CatalogBundlesPage key="b" />, 'Catalog · Library', 'Bundles', 'Packages of skills with visibility and a publish target.'],
    [withParams(<CatalogArtifactsPage />), 'Catalog · Library', 'Artifacts', 'Everything in your library: private, team and public, forks and follows.'],
    [withParams(<CatalogSkillsPage />), 'Catalog · Library', 'Skills', 'Skills callers load through the gateway. Trust and exposure are set per upstream.'],
    [withParams(<CatalogDiscoverPage />), 'Catalog', 'Discover', ''],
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

test('table pages carry the prototype filter label, chips and columns', () => {
  const cases: Array<[React.ReactNode, string, string[], string[]]> = [
    [<CatalogSourcesPage key="s" />, 'Filter sources', ['All', 'Stale'], ['Source', 'Status', 'Revision', 'Synced', 'Cadence']],
    [<CatalogJobsPage key="j" />, 'Filter jobs', ['All', 'Running', 'Failed'], ['Job', 'Kind', 'Status', 'Took']],
    [<CatalogUploadsPage key="u" />, 'Filter uploads', ['All'], ['File', 'Size', 'Status', 'Uploaded']],
    [<CatalogPublishingPage key="p" />, 'Filter artifacts', ['All', 'Review'], ['Artifact', 'Visibility', 'License', 'Revision', 'State']],
    [withParams(<CatalogArtifactsPage />), 'Filter artifacts', ['All'], ['Artifact', 'Kind', 'Revision', 'Source', 'Updated']],
  ]
  for (const [node, filter, chips, columns] of cases) {
    const html = renderToStaticMarkup(node)
    assert.match(html, new RegExp(`aria-label="${filter}"`))
    const chipLabels = [...html.matchAll(/class="orbit-filter-chip" aria-pressed="(?:true|false)">([^<]+)</g)].map(match => match[1])
    assert.deepEqual(chipLabels, chips)
    const headers = [...html.matchAll(/role="columnheader"[^>]*>([^<]*)</g)].map(match => match[1])
    assert.deepEqual(headers, columns)
  }
})

test('uploads says plainly that past uploads are not listed', () => {
  const html = renderToStaticMarkup(<CatalogUploadsPage />)
  assert.match(html, /does not list past uploads yet/)
  assert.match(html, /No uploads in this session/)
})

test('source status and cadence describe persisted schedule state', () => {
  const source = (patch: Partial<DepotSource>): DepotSource => ({ id: 's', kind: 'repo', args: {}, enabled: true, intervalSeconds: 3600, ...patch })
  assert.deepEqual(sourceStatus(source({ enabled: false }), NOW), { label: 'Paused', tone: 'neutral', stale: false })
  assert.equal(sourceStatus(source({ lastError: 'boom' }), NOW).label, 'Failing')
  assert.equal(sourceStatus(source({}), NOW).label, 'Pending')
  assert.equal(sourceStatus(source({ lastSuccessAt: '2026-12-04T11:30:00Z' }), NOW).label, 'Synced')
  assert.deepEqual(sourceStatus(source({ lastSuccessAt: '2026-12-04T08:00:00Z' }), NOW), { label: 'Stale', tone: 'warn', stale: true })
  assert.equal(formatCadence(3600), 'Hourly')
  assert.equal(formatCadence(86_400), 'Daily')
  assert.equal(formatCadence(900), 'Every 15 min')
  assert.equal(formatCadence(7), 'Every 7 s')
})

test('job status groups durable job states into the prototype chips', () => {
  const job = (status: string, patch: Partial<DepotIngestJob> = {}): DepotIngestJob => ({ id: 'j', status, ...patch })
  assert.equal(jobStatus(job('running')).chip, 'running')
  assert.equal(jobStatus(job('queued')).label, 'Queued')
  assert.deepEqual(jobStatus(job('failed')), { label: 'Failed', tone: 'error', chip: 'failed' })
  assert.equal(jobStatus(job('succeeded')).label, 'OK')
  assert.equal(jobDuration(job('succeeded', { startedAt: '2026-12-04T11:00:00Z', finishedAt: '2026-12-04T11:01:05Z' })), '1 min 5 s')
  assert.equal(jobDuration(job('running', { startedAt: '2026-12-04T11:00:00Z' })), '—')
})

test('uploads, bundles and publishing helpers stay honest about state', () => {
  const upload = (state: SessionUpload['state']): SessionUpload => ({ id: 'u', filename: 'a.zip', size: 2048, startedAt: '2026-12-04T11:00:00Z', state })
  assert.equal(uploadStatus(upload({ kind: 'queued' })).label, 'Ingest queued')
  assert.equal(uploadStatus(upload({ kind: 'failed', stage: 'uploading bytes', message: 'x' })).tone, 'error')
  assert.equal(formatBytes(512), '512 B')
  assert.equal(formatBytes(2048), '2 KB')
  assert.equal(formatBytes(3 * 1024 * 1024), '3.0 MB')

  const bundle = (patch: Partial<SkillBundleSummary>): SkillBundleSummary => ({ slug: 'b', description: '', visibility: 'public', members: 2, versions: 0, latestVersion: null, drift: { clean: true, added: [], removed: [], changed: [], missing: [] }, ...patch })
  assert.equal(bundleState(bundle({})), 'Draft')
  assert.equal(bundleState(bundle({ latestVersion: 3 })), 'Published v3')
  assert.equal(bundleState(bundle({ latestVersion: 3, drift: { clean: false, added: [], removed: [], changed: [], missing: [] } })), 'v3 · draft changed')
  assert.deepEqual(bundleVisibility('public'), { label: 'Public', tone: 'success' })

  const artifact = (patch: Partial<DepotArtifact>): DepotArtifact => ({ id: 'a', ...patch })
  assert.equal(needsReview(artifact({ license: { reviewState: 'unreviewed' } })), true)
  assert.equal(needsReview(artifact({ license: { reviewState: 'reviewed' } })), false)
  assert.equal(publicationState(artifact({ license: { reviewState: 'disputed' } })).label, 'Disputed')
  assert.equal(publicationState(artifact({ publication: { state: 'published' } })).label, 'Published')
  assert.equal(publicationState(artifact({})).label, 'Draft')
})

test('artifact kind chips list loaded kinds, keeping an unmatched active kind', () => {
  const chips = artifactKindChips([{ id: '1', kind: 'skill' }, { id: '2', kind: 'skill' }, { id: '3', kind: 'mcp' }], 'agent')
  assert.deepEqual(chips.map(chip => [chip.id, chip.count]), [['all', 3], ['skill', 2], ['mcp', 1], ['agent', 0]])
})

test('skill state separates active, pending-update, draft and archived revisions', () => {
  const item = (patch: Partial<SkillLibraryItem>): SkillLibraryItem => ({ artifact_id: 'a', name: 'n', archived: false, latest_revision_id: 'r2', active_revision_id: 'r2', visibility: 'private', access_label: 'Personal', can_mutate: true, owner: { relationship: 'owner' }, provenance: { source: 'labby' }, materialized: true, current_generation: 1, published_library_version: 1, allowed_actions: [], latest_revision_files: [], ...patch })
  assert.equal(skillState(item({})).label, 'Active')
  assert.equal(skillState(item({ active_revision_id: 'r1' })).label, 'Update')
  assert.equal(skillState(item({ active_revision_id: null })).label, 'Draft')
  assert.equal(skillState(item({ archived: true })).label, 'Archived')
})

test('discover tiles derive tone and footer from real catalog fields', () => {
  assert.equal(discoverTone('mcp-server'), 'protocol')
  assert.equal(discoverTone('skill'), 'pink')
  assert.equal(discoverTone('agent-plugin'), 'pink')
  assert.equal(discoverTone('prompt'), 'accent')
  const base = { providerId: 'p', artifactId: 'a' }
  assert.equal(discoverFoot({ ...base, metrics: { stars: 1200, installs: 30 } }), '★ 1,200 · 30 installs')
  assert.equal(discoverFoot({ ...base, updatedLabel: '2d' }), 'Updated 2d')
  assert.equal(discoverFoot({ ...base }), 'Add to Library')
})

test('catalog age renders relative times and dashes unknown values', () => {
  assert.equal(catalogAge(undefined, NOW), '—')
  assert.equal(catalogAge('not a date', NOW), '—')
  assert.equal(catalogAge('2026-12-04T11:59:30Z', NOW), 'just now')
  assert.equal(catalogAge('2026-12-04T11:15:00Z', NOW), '45 min ago')
  assert.equal(catalogAge('2026-12-01T12:00:00Z', NOW), '3 d ago')
})
