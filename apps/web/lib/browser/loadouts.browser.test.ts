import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import path from 'node:path'
import test from 'node:test'
import { chromium } from 'playwright'
import type { GatewayLoadout, LoadoutApp } from '../types/gateway.ts'

// Run after pnpm build. Chromium reads the actual static export. All requests,
// including those from the disposable sign-in popup, terminate in this fixture.
const example = readFile(new URL('../../../../docs/design/LOADOUT_FILES.md', import.meta.url), 'utf8')
const session = {
  authenticated: true, user: { sub: 'reader' }, expires_at: 4102444800000, csrf_token: crypto.randomUUID(),
  authority_state: 'ready', principal_id: 'reader', organization_id: 'fixture', authority_generation: 1,
  active_owner: { kind: 'team', id: 'books' }, active_team_id: 'books',
  teams: [{ id: 'books', role: 'owner', membership_epoch: 1, policy_epoch: 1 }], projects: [],
  capabilities: ['platform.manage', 'scope.read', 'scope.manage', 'scope.operate'], is_configured_admin: true,
}

for (const connect of ['oauth', 'bearer'] as const) {
  test('open a fresh static app with recipient ' + connect + ' and preserve workspace state', async t => {
    const file: { name: string; app: LoadoutApp } = JSON.parse((await example).split('```json')[1].split('```')[0])
    file.app.servers = [{ id: 'library', connect }]
    const browser = await chromium.launch()
    t.after(() => browser.close())
    const context = await browser.newContext({ permissions: ['clipboard-read', 'clipboard-write'], viewport: { width: 1440, height: 990 } })
    const page = await context.newPage()
    page.setDefaultTimeout(8000)
    const errors: string[] = []
    page.on('pageerror', error => errors.push(error.name))
    const changes: string[] = []
    const rows: GatewayLoadout[] = []
    const servers = new Set<string>()
    const endpoint = 'https://recipient.invalid/mcp'
    let reader = false
    let signIn: Promise<unknown> | undefined
    await context.route('**/*', async route => {
      const request = route.request()
      const url = new URL(request.url())
      const p = url.pathname
      if (url.origin !== 'http://127.0.0.1') return route.abort()
      if (p.endsWith('/auth/session')) return route.fulfill({ json: reader ? { ...session, capabilities: ['scope.read'], is_configured_admin: false } : session })
      if (p === '/fixture-login') return route.fulfill({ body: 'Approved' })
      if (p === '/v1/gateway/loadouts/preview') {
        assert.equal(reader, false)
        const draft = request.postDataJSON()
        const ids = draft.app.servers.map((s: { id: string }) => s.id)
        assert.deepEqual(Object.keys(draft).sort(), ['app', 'name'])
        if (draft.name === 'Future') return route.fulfill({ status: 400, json: { message: 'Unsupported page' } })
        return route.fulfill({ json: { file: draft, local: ids.filter((id: string) => servers.has(id)),
          missing: ids.filter((id: string) => !servers.has(id) && id !== 'index'), linked: ids.includes('index') ? { index: 'fixture-link' } : {} } })
      }
      if (p === '/v1/gateway/oauth/status') return route.fulfill({ json: { authenticated: url.searchParams.get('upstream') === 'library' } })
      if (p === '/v1/gateway/oauth/probe') {
        changes.push('probe')
        assert.ok(request.postDataJSON().url === endpoint)
        return route.fulfill({ json: { upstream: 'library', oauth_discovered: true } })
      }
      if (p === '/v1/gateway/oauth/start') {
        changes.push('sign-in')
        signIn = context.waitForEvent('request', { predicate: r => r.url() === url.origin + '/fixture-login', timeout: 5000 })
        return route.fulfill({ json: { authorization_url: url.origin + '/fixture-login' } })
      }
      if (p === '/v1/gateway') {
        const { action, params } = request.postDataJSON()
        if (action.startsWith('gateway.loadout.')) assert.equal(request.headers()['x-labby-team-id'], 'books')
        if (action === 'gateway.loadout.list_state') return route.fulfill({ json: rows })
        if (action === 'gateway.clients.list') return route.fulfill({ json: [{
          client_name: 'Reading chat', transport: 'http', subject: 'reader',
          connected_at: new Date().toISOString(), last_seen_at: new Date().toISOString(), observation_count: 1,
        }] })
        if (action === 'gateway.list') return route.fulfill({ json: [...servers].map(name => ({
          name, id: name, source: 'custom_gateway', enabled: true, config_summary: { transport: 'http', target: endpoint },
        })) })
        if (action === 'gateway.oauth.wait') {
          assert.ok(signIn)
          await signIn
          changes.push('wait')
          return route.fulfill({ json: { authenticated: true } })
        }
        if (action === 'gateway.add') {
          changes.push(action)
          assert.ok(params.confirm && params.spec.url === endpoint && params.spec.name === 'library')
          assert.ok(connect === 'oauth' ? params.spec.oauth : params.bearer_token_value)
          servers.add('library')
          return route.fulfill({ json: {} })
        }
        if (action === 'gateway.loadout.add') {
          changes.push(action)
          assert.ok(params.confirm && !JSON.stringify(params.loadout).includes(endpoint))
          assert.deepEqual(params.loadout.upstreams, [])
          assert.deepEqual(params.loadout.services, [])
          rows.push(params.loadout)
          return route.fulfill({ json: params.loadout })
        }
        // Only the destination Servers screen refreshes the runtime catalog.
        if (action === 'gateway.status') {
          assert.match(new URL(request.frame().url()).pathname, /^\/gateways\/?$/)
          return route.fulfill({ json: [] })
        }
        const reads = [
          'gateway.supported_services', 'gateway.protected_route.list_state', 'gateway.import_pending.list',
          'gateway.mcp.list', 'gateway.server.get', 'gateway.get', 'gateway.usage.metrics', 'gateway.usage.calls',
        ]
        if (!reads.includes(action)) changes.push(action)
        return route.fulfill({ json: [] })
      }
      if (p.startsWith('/v1/') || request.method() !== 'GET') return route.fulfill({ status: 404, json: {} })
      const asset = new URL('../../out' + p + (p.endsWith('/') ? 'index.html' : ''), import.meta.url)
      return route.fulfill({ path: asset.pathname }).catch(() => route.fulfill({ status: 404 }))
    })
    const shot = async (name: string) => {
      const dir = process.env.LABBY_UI_SCREENSHOT_DIR
      if (dir) await page.screenshot({ path: path.join(dir, name + '.png'), animations: 'disabled' })
    }
    const button = (name: string) => page.getByRole('button', { name, exact: true })
    await page.goto('http://127.0.0.1/loadouts/', { waitUntil: 'networkidle' })
    await page.locator('input[type=file]').setInputFiles({ name: 'desk.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(file)) })
    await page.getByRole('dialog').getByText('Open Reading Desk?').waitFor()
    assert.equal(await page.getByRole('dialog').count(), 1)
    assert.equal(await page.getByLabel('HTTPS MCP endpoint').inputValue(), '')
    await shot('review-' + connect)
    await page.getByLabel('HTTPS MCP endpoint').fill(endpoint)
    if (connect === 'bearer') await page.getByLabel('API key').evaluate((el: HTMLInputElement) => { el.value = crypto.randomUUID() })
    assert.deepEqual(changes, [])
    await button('Open loadout').click()
    await page.getByText('Reading list', { exact: true }).waitFor()
    await page.getByText('library · Configured').waitFor()
    const expected = [...(connect === 'oauth' ? ['probe', 'sign-in', 'wait'] : []), 'gateway.add', 'gateway.loadout.add']
    assert.deepEqual(changes, expected)
    assert.deepEqual(errors, [])
    await shot('opened-' + connect)
    if (connect === 'oauth') return

    // Simulate the next list refresh including a different app, a future page
    // type and a local-only policy. None belongs in a shared file.
    const clients = await context.newPage()
    await clients.goto('http://127.0.0.1/clients/')
    const chat = clients.getByRole('article', { name: 'Reading chat' })
    await chat.getByText('Live').waitFor({ timeout: 8000 })
    servers.add('calendar')
    rows[0].description = endpoint
    rows[0].upstreams = ['existing']
    const other = structuredClone(rows[0])
    other.name = 'Planning'
    const app = other.app!
    app.theme = 'dark'
    app.servers = [{ id: 'calendar', connect: 'oauth' }, { id: 'notes', connect: 'bearer' }, { id: 'index', connect: 'bearer' }]
    app.skills = ['scheduling']
    app.agents = ['planner']
    app.pages[0].tools = ['calendar::list', 'notes::list', 'index::list']
    const surface = app.pages[0].a2ui[0].createSurface
    surface.surfaceId = 'agenda'
    surface.components = [{ id: 'root', component: 'Row', children: ['a', 'b'] },
      { id: 'b', component: 'Text', text: 'Two books left.' }, { id: 'a', component: 'Text', text: 'Hello, reader!' }]
    const future = structuredClone(other)
    future.name = 'Future'
    future.app!.pages.push({ tools: [], a2ui: [{ version: '1.0', createSurface: { ...surface, surfaceId: 'new',
      components: [JSON.parse('{"component":"Button","id":"root","text":"Never run"}')] } }] })
    rows.push(other, future)
    await button('Refresh loadouts').click()
    await button('Open Planning').click()
    await page.getByText('calendar · Signed out').waitFor()
    await page.getByText('notes · Missing').waitFor()
    await page.getByText('index · Linked').waitFor()
    const active = page.locator('.orbit-card').filter({ has: button('Back to Reading Desk') })
    assert.match(await active.textContent() ?? '', /scheduling.*planner/)
    assert.match(await active.textContent() ?? '', /Hello, reader!.*Two books left\./)
    assert.match(await active.getAttribute('class') ?? '', /dark/)
    assert.equal(await page.getByText('Reading list', { exact: true }).count(), 0)
    await button('Copy to share').click()
    const portable = await page.evaluate(() => navigator.clipboard.readText())
    assert.ok(portable === JSON.stringify({ name: other.name, app }, null, 2))
    await shot('planning')
    await button('Back to Reading Desk').click()
    await page.getByText('library · Configured').waitFor()
    const restored = page.locator('.orbit-card.light')
    assert.match(await restored.textContent() ?? '', /Skills · reading.*organizer.*Reading list/)
    await shot('restored')
    assert.ok(await chat.getByText('Live').isVisible())
    assert.deepEqual(changes, expected)
    await button('Copy to share').click()
    const shared = await page.evaluate(() => navigator.clipboard.readText())
    assert.ok(shared === JSON.stringify(file, null, 2))
    const download = page.waitForEvent('download')
    await button('Export app').click()
    const saved = await download
    assert.equal(saved.suggestedFilename(), 'reading-desk.loadout.json')
    assert.ok(await readFile(await saved.path(), 'utf8') === shared)
    await page.getByLabel('New public name').fill('New Desk')
    await button('Save a copy').click()
    await button('Open New Desk').waitFor()
    assert.deepEqual(rows.at(-1)?.app, file.app)
    assert.ok(!rows.at(-1)?.description)
    await shot('shared')
    await button('Open Future').click()
    await page.getByText(/Unsupported page 2/).waitFor()
    await page.getByText('Hello, reader!').waitFor()
    assert.equal(await page.getByText('Never run').count(), 0)
    assert.equal(await button('Export app').count(), 0)
    await shot('unsupported')
    await button('Back to Reading Desk').click()
    await button('Back to Labby').click()
    await button('Open Planning').click()
    await page.getByRole('link', { name: 'Review sign-in for calendar' }).click()
    await page.waitForURL(/\/gateway\/?\?id=calendar/)
    await page.goBack()
    await page.getByRole('link', { name: 'Open servers' }).click()
    await page.waitForURL(/\/gateways\/?$/)
    await page.getByRole('heading', { name: 'Servers', exact: true }).waitFor()
    assert.deepEqual(changes, [...expected, 'gateway.loadout.add'])
    assert.deepEqual([...servers], ['library', 'calendar'])
    reader = true
    await page.goto('http://127.0.0.1/loadouts/')
    await button('Open Planning').click()
    await page.getByText('Hello, reader!').waitFor()
    assert.equal(await button('Open file').count(), 0)
    assert.equal(await button('Save a copy').count(), 0)
    assert.equal(await page.getByRole('link', { name: 'Open servers' }).count(), 0)
    assert.equal(await button('Copy to share').count(), 0)
    await shot('read-only')
    assert.deepEqual(changes, [...expected, 'gateway.loadout.add'])
    assert.deepEqual(errors, [])
  })
}
