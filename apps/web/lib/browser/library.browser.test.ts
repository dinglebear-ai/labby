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

test('production Library recovers, searches, inspects and imports on desktop/mobile', { timeout: 240000 }, async t => {
  // Mock builds never bind a project. Use the production adapter with
  // intercepted artifact responses to verify the live rendering path.
  const built = process.env.LIBRARY_BROWSER_SKIP_BUILD === 'true' ? { stdout: '', stderr: '' } : await promisify(execFile)('pnpm', ['run', 'build'], {
    cwd: APP, env: { ...process.env, NEXT_PUBLIC_MOCK_DATA: 'false', NEXT_PUBLIC_API_TOKEN: '' },
    timeout: 180000, maxBuffer: 4 * 1024 * 1024,
  }).catch(error => {
    console.error(error.stdout ?? '', error.stderr ?? '')
    throw error
  })
  if (process.env.LIBRARY_SCREENSHOTS) {
    await mkdir(process.env.LIBRARY_SCREENSHOTS, { recursive: true })
    await writeFile(path.join(process.env.LIBRARY_SCREENSHOTS, 'production-build.log'), built.stdout + built.stderr)
  }
  const root = await mkdtemp(path.join(os.tmpdir(), 'labby-library-contract-'))
  await publishPreviewExport(new URL('out/', APP).pathname, exportPath(root))
  t.after(() => rm(root, { recursive: true, force: true }))
  const server = http.createServer(async (request, response) => {
    const pathname = new URL(request.url!, 'http://localhost').pathname
    try {
      const bytes = await readFile(path.join(exportPath(root), pathname, path.extname(pathname) ? '' : 'index.html'))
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
  const item = (id: string, name: string) => ({
    artifact_id: id, name, archived: false, active_revision_id: null, latest_revision_id: `rev-${id}`,
    visibility: 'private', access_label: 'Personal', can_mutate: true, owner: { relationship: 'self' }, provenance: { source: 'local' },
    materialized: true, canonical_uri: null, current_generation: 1, published_library_version: 3,
    allowed_actions: ['artifacts.save', 'artifacts.activate', 'artifacts.archive'],
    latest_revision_files: [{ path: 'SKILL.md', digest: 'sha256:fixture', size: 32 }],
  })
  const items = [item('alpha', 'alpha-skill'), item('beta', 'beta-skill')]
  for (const width of [1440, 390, 320]) {
    const page = await browser.newPage({ viewport: { width, height: 1000 } })
    page.setDefaultTimeout(10000)
    const errors: string[] = []
    page.on('pageerror', error => errors.push(error.message))
    let failed = true
    const calls: Array<{ action: string; params: Record<string, unknown>; project?: string }> = []
    await page.route('**/auth/session', route => route.fulfill({ json: {
      authenticated: true, user: { sub: 'fixture-reader' }, expires_at: Date.now() + 3600000,
      csrf_token: 'fixture-csrf', authority_state: 'ready', principal_id: 'fixture-reader',
      organization_id: 'fixture-installation', authority_generation: 1, active_owner: { kind: 'project', id: 'project-a' },
      active_project_id: 'project-a', teams: [], projects: [{ id: 'project-a', role: 'manager' }],
      capabilities: ['scope.read', 'scope.create', 'scope.manage', 'platform.manage'],
    } }))
    await page.route('**/v1/**', async route => {
      if (new URL(route.request().url()).pathname !== '/v1/artifacts') return route.fulfill({ status: 503, json: { kind: 'fixture_unavailable', message: 'Unavailable in isolated fixture' } })
      const request = route.request().postDataJSON() as { action: string; params: Record<string, unknown> }
      calls.push({ ...request, project: route.request().headers()['x-labby-project-id'] })
      if (failed) return route.fulfill({ status: 503, json: { kind: 'source_unavailable', message: 'Fixture library offline' } })
      if (request.action === 'artifacts.read') return route.fulfill({ json: { library_version: 3, artifact_id: 'alpha', revision_id: 'rev-alpha', path: 'SKILL.md', text: '# VERIFIED_DOCUMENT_MARKER' } })
      const query = String(request.params.query ?? '')
      return route.fulfill({ json: { library_version: 3, published_library_version: 3, can_create: true, create_visibilities: ['private'], allowed_actions: [], items: items.filter(entry => entry.name.includes(query)) } })
    })
    await page.goto(`http://127.0.0.1:${address.port}/library/`, { waitUntil: 'domcontentloaded' })
    await page.getByText('Fixture library offline', { exact: true }).first().waitFor()
    assert.equal(await page.getByText('No managed Skills yet.', { exact: true }).count(), 0)
    failed = false
    await page.getByRole('button', { name: 'Refresh', exact: true }).click()
    await page.getByRole('button', { name: /^alpha-skill/ }).waitFor()
    await page.getByRole('button', { name: 'Edit latest', exact: true }).click()
    await page.getByLabel('Contents', { exact: true }).waitFor()
    assert.equal(await page.getByLabel('Contents', { exact: true }).inputValue(), '# VERIFIED_DOCUMENT_MARKER')
    await page.getByRole('button', { name: 'Cancel', exact: true }).click()
    await page.getByRole('textbox', { name: 'Search artifacts' }).fill('beta')
    await page.getByRole('textbox', { name: 'Search artifacts' }).press('Enter')
    await page.getByRole('button', { name: /^alpha-skill/ }).waitFor({ state: 'detached' })
    assert.equal(await page.getByRole('button', { name: /^beta-skill/ }).count(), 1)
    await page.getByRole('button', { name: 'Import', exact: true }).click()
    await page.getByLabel('Import connection', { exact: true }).waitFor()
    assert.equal(await page.getByRole('radio').count(), 0, 'a repository is the only import source')
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth), false, `Library overflow at ${width}px`)
    if (process.env.LIBRARY_SCREENSHOTS) await page.screenshot({ path: path.join(process.env.LIBRARY_SCREENSHOTS, `library-${width}.png`), animations: 'disabled' })
    assert.ok(calls.some(call => call.action === 'artifacts.search' && call.params.query === 'beta'))
    assert.ok(calls.every(call => call.project === 'project-a'))
    assert.deepEqual(errors, [])
    await page.close()
  }
})
