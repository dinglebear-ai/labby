import test from 'node:test'
import assert from 'node:assert/strict'
import http from 'node:http'
import { once } from 'node:events'
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import path from 'node:path'
import os from 'node:os'
import { chromium } from 'playwright'
import { publishPreviewExport, exportPath } from './preview-export.ts'

const APP = new URL('../../', import.meta.url)

test('production Discover uses retrieved catalog evidence and recovers on desktop/mobile', { timeout: 240000 }, async t => {
  // Mock builds bypass the real Depot client. Use the production adapter with
  // intercepted authorized contract fixtures to verify the live rendering path.
  const built = await promisify(execFile)('pnpm', ['run', 'build'], {
    cwd: APP, env: { ...process.env, NEXT_PUBLIC_MOCK_DATA: 'false', NEXT_PUBLIC_API_TOKEN: '' },
    timeout: 180000, maxBuffer: 4 * 1024 * 1024,
  }).catch(error => {
    console.error(error.stdout ?? '', error.stderr ?? '')
    throw error
  })
  if (process.env.DISCOVER_SCREENSHOTS) {
    await mkdir(process.env.DISCOVER_SCREENSHOTS, { recursive: true })
    await writeFile(path.join(process.env.DISCOVER_SCREENSHOTS, 'production-build.log'), built.stdout + built.stderr)
  }
  const root = await mkdtemp(path.join(os.tmpdir(), 'labby-discover-contract-'))
  await publishPreviewExport(new URL('out/', APP).pathname, exportPath(root))
  t.after(() => rm(root, { recursive: true, force: true }))
  const server = http.createServer(async (request, response) => {
    const pathname = new URL(request.url!, 'http://localhost').pathname
    try {
      const bytes = await readFile(path.join(exportPath(root), pathname, pathname.endsWith('/') ? 'index.html' : ''))
      response.setHeader('Content-Type', pathname.endsWith('.js') ? 'application/javascript' : pathname.endsWith('.css') ? 'text/css' : pathname.endsWith('.json') ? 'application/json' : 'text/html')
      response.end(bytes)
    } catch { response.writeHead(404).end() }
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => server.close())
  const address = server.address()
  assert.ok(address && typeof address !== 'string')
  const browser = await chromium.launch({ headless: true })
  t.after(() => browser.close())
  const artifacts = [
    { providerId: 'catalog-a', artifactId: 'skill', kind: 'skill', title: 'Review changes', description: 'Review a scoped change before publishing.', namespace: 'community', sourceOrigin: 'github', currentRevision: { id: 'revision-skill', authoredAt: '2026-10-01T12:00:00Z' } },
    { providerId: 'catalog-b', artifactId: 'loadout', kind: 'loadout', title: 'Operations loadout', description: 'A reported loadout for incident response.', namespace: 'operations', sourceOrigin: 'ard', currentRevision: { id: 'revision-loadout', authoredAt: '2026-10-02T12:00:00Z' } },
    { providerId: 'catalog-a', artifactId: 'agent', kind: 'agent', title: 'Release reviewer', description: 'Check a release against its acceptance criteria.', namespace: 'releases', sourceOrigin: 'mcp-registry', currentRevision: { id: 'revision-agent', authoredAt: '2026-10-03T10:00:00Z' } },
  ]
  // A dozen cards, classified sources, and long titles reproduce the real mock
  // catalog's intrinsic/absolute-descendant layout pressure.
  artifacts.push(...Array.from({ length: 9 }, (_, index) => ({
    providerId: index % 2 ? 'catalog-b' : 'catalog-a', artifactId: `extra-${index}`,
    kind: 'skill', title: `Long-reported-artifact-title-${'catalog-evidence-'.repeat(5)}${index}`,
    description: 'Reported artifact description '.repeat(8), namespace: 'community', sourceOrigin: 'github',
    currentRevision: { id: `revision-extra-${index}`, authoredAt: '2026-09-30T12:00:00Z' },
  })))
  for (const width of [1440, 320, 390]) {
    const page = await browser.newPage({ viewport: { width, height: 1000 } })
    page.setDefaultTimeout(10000)
    await page.addInitScript(() => localStorage.setItem('theme', 'dark'))
    const errors: string[] = []
    page.on('pageerror', error => errors.push(error.message))
    let mode: 'failed' | 'complete' | 'partial' | 'empty' = 'failed'
    let first = true, reads = 0
    let release!: () => void
    const initial = new Promise<void>(resolve => { release = resolve })
    await page.route('**/auth/session', route => route.fulfill({ json: {
      authenticated: true, user: { sub: 'fixture-reader' }, expires_at: Date.now() + 3600000,
      csrf_token: 'fixture-csrf', authority_state: 'ready', principal_id: 'fixture-reader',
      organization_id: 'fixture-installation', authority_generation: 1, active_owner: { kind: 'personal', id: 'fixture-reader' },
      teams: [], projects: [], capabilities: ['scope.read', 'scope.manage', 'platform.manage'],
    } }))
    await page.route('**/v1/**', async route => {
      const pathname = new URL(route.request().url()).pathname
      if (pathname === '/v1/depot/providers') return route.fulfill({ json: ['catalog-a', 'catalog-b'].map(id => ({ id, name: id, enabled: true, health: { state: 'healthy', observedAt: null, provenance: null, retryNotBefore: null } })) })
      if (pathname === '/v1/depot/artifacts/detail') {
        const request = route.request().postDataJSON()
        assert.deepEqual(request, { providerId: 'catalog-b', artifactId: 'loadout' })
        // The provider omits optional metadata, including inside present objects.
        // Production detail decoding must preserve the provider's sparse evidence.
        return route.fulfill({ json: {
          schemaVersion: 'labby.depot-compatibility/v2', providerId: 'catalog-b', artifactId: 'loadout',
          artifact: { id: 'loadout', kind: 'loadout', name: 'Operations loadout', currentRevisionId: 'revision-loadout',
            descriptor: { id: 'loadout', kind: 'loadout', name: 'Operations loadout' },
            currentRevision: { id: 'revision-loadout' }, provenance: {}, license: {} },
        } })
      }
      if (pathname !== '/v1/depot/discover') return route.fulfill({ status: 503, json: { kind: 'fixture_unavailable', message: 'Runtime data unavailable in the isolated fixture.' } })
      const request = route.request().postDataJSON()
      assert.equal(request.provider, null)
      // On desktop the galaxy map behind the sheet reads the same catalog with
      // its own page size; only the Discover sheet's searches are counted and gated.
      const sheetSearch = request.limit === 50
      if (sheetSearch) reads++
      if (sheetSearch && first) { first = false; await initial }
      const failed = mode === 'failed'
      const rows = failed || mode === 'empty' ? [] : artifacts
      return route.fulfill({ json: {
        schemaVersion: 'labby.depot-compatibility/v2', scope: 'all', scopeEpoch: 'fixture', items: rows,
        providerOutcomes: [], failures: failed ? [{ providerId: 'catalog-a', kind: 'index_not_ready' }] : mode === 'partial' ? [{ providerId: 'catalog-c', kind: 'unavailable' }] : [],
        coverageComplete: mode === 'complete' || mode === 'empty', knownTotal: failed ? null : rows.length,
        totalIsExact: mode === 'complete' || mode === 'empty', state: failed ? 'all_failed' : mode, nextCursor: null,
      } })
    })
    const discover = page.locator('[data-catalog-page="discover"]')
    const tiles = discover.locator('.catalog-tile')
    const loadout = tiles.filter({ hasText: 'Operations loadout' })
    const snapshot = async (state: string) => {
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth), false, `${state} overflow at ${width}px`)
      if (process.env.DISCOVER_SCREENSHOTS) {
        await discover.screenshot({ path: path.join(process.env.DISCOVER_SCREENSHOTS, `discover-${width}-${state}-collections.png`), animations: 'disabled' })
        await page.screenshot({ path: path.join(process.env.DISCOVER_SCREENSHOTS, `discover-${width}-${state}-page.png`), animations: 'disabled' })
      }
    }
    // Desktop opens Discover on the galaxy map; the dock's Catalog button opens the page's sheet.
    const openDiscover = async () => {
      if (width > 900) {
        await page.locator('[data-orbit-map]').first().waitFor()
        if (!await page.locator('[data-orbit-sheet]').count()) await page.getByRole('navigation', { name: 'Spaces' }).getByRole('link', { name: 'Catalog', exact: true }).click()
      }
      await discover.waitFor()
    }
    await page.goto(`http://127.0.0.1:${address.port}/depot/`, { waitUntil: 'domcontentloaded' })
    await openDiscover()
    await discover.getByText('Searching the catalog…', { exact: true }).waitFor()
    await snapshot('loading-dark')
    release()
    const banner = discover.getByRole('status').filter({ hasText: 'Search coverage incomplete.' })
    await banner.getByText('The catalog index is still preparing.', { exact: false }).waitFor()
    if (width < 640) {
      const message = await banner.getByText('The catalog index is still preparing.', { exact: false }).boundingBox()
      const retry = await banner.getByRole('button', { name: 'Retry search', exact: true }).boundingBox()
      // Measure against the sheet's scroll container: a classic scrollbar (as on CI runners) narrows it below the window width.
      const layoutWidth = await banner.evaluate((el) => (el.closest('.orbit-sheet-body') ?? document.documentElement).clientWidth)
      assert.ok(message && retry && message.width >= layoutWidth - 90 && retry.y >= message.y + message.height, `mobile failure explanation must remain readable above actions: layout width ${layoutWidth}, message ${JSON.stringify(message)}, retry ${JSON.stringify(retry)}`)
    }
    await snapshot('failed-dark')
    // A failed search is not reported as an empty catalog.
    await discover.getByText('Search results are not complete yet.', { exact: false }).waitFor()
    assert.equal(await discover.getByText('Nothing matches. Clear the filter to see everything.', { exact: true }).count(), 0)
    mode = 'complete'
    await banner.getByRole('button', { name: 'Retry search', exact: true }).click()
    await loadout.waitFor()
    assert.equal(reads, 2, 'real production discovery adapter must retry')
    assert.equal(await tiles.count(), artifacts.length)
    assert.equal(await discover.getByRole('button', { name: 'Retry search', exact: true }).count(), 0)
    assert.match(await tiles.filter({ hasText: 'Review changes' }).textContent() ?? '', /catalog-a/, 'reported source provenance remains visible on the card')
    assert.doesNotMatch(await discover.innerText(), /Popular This Week|New From Your Team|Pairs With Your Loadouts|Recommendation evidence/)
    // Every card, including the last, stays keyboard reachable without page overflow.
    await tiles.last().focus()
    assert.equal(await tiles.last().evaluate(element => document.activeElement === element), true)
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width)
    await loadout.focus()
    assert.equal(await loadout.evaluate(element => document.activeElement === element), true)
    await snapshot('success-dark')
    await page.evaluate(() => { document.documentElement.classList.remove('dark'); document.documentElement.classList.add('light') })
    await snapshot('success-light')
    // Exercise the production detail adapter rather than the mock Depot shortcut.
    const detailResponse = page.waitForResponse(response => new URL(response.url()).pathname === '/v1/depot/artifacts/detail')
    await loadout.click()
    assert.equal((await detailResponse).status(), 200)
    const selected = new URL(page.url())
    assert.equal(selected.searchParams.get('artifactProvider'), 'catalog-b')
    assert.equal(selected.searchParams.get('artifact'), 'loadout')
    assert.equal(await loadout.getAttribute('aria-pressed'), 'true')
    const inspection = page.getByRole('dialog')
    await inspection.getByRole('heading', { name: 'Operations loadout', exact: true }).waitFor()
    await inspection.getByText('Source and revision', { exact: true }).click()
    await inspection.getByText('revision-loadout', { exact: false }).first().waitFor()
    await page.keyboard.press('Escape')
    await inspection.waitFor({ state: 'hidden' })
    assert.equal(new URL(page.url()).searchParams.has('artifact'), false)
    assert.equal(await loadout.evaluate(element => document.activeElement === element), true, 'closing details restores focus to the inspected artifact card')
    mode = 'partial'
    await page.reload({ waitUntil: 'networkidle' })
    await openDiscover()
    await loadout.waitFor()
    assert.equal(await discover.getByRole('button', { name: 'Retry search', exact: true }).count(), 1)
    assert.match(await discover.innerText(), /Operations loadout/)
    await snapshot('partial-dark')
    mode = 'empty'
    await page.reload({ waitUntil: 'networkidle' })
    await openDiscover()
    await discover.getByText('Nothing matches. Clear the filter to see everything.', { exact: true }).waitFor()
    assert.equal(await discover.getByRole('button', { name: 'Retry search', exact: true }).count(), 0)
    await snapshot('empty-dark')
    assert.deepEqual(errors, [])
    await page.close()
  }
})
