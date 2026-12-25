import assert from 'node:assert/strict'
import { readdirSync } from 'node:fs'
import test from 'node:test'

import { installTestDom } from '../../lib/testing/dom-install'

const window = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
;(window as unknown as { SyntaxError: typeof SyntaxError }).SyntaxError = SyntaxError
process.env.NEXT_PUBLIC_PROTECTED_MCP_HOST = 'mcp.example.test'

let React: typeof import('react')
let act: typeof import('react').act
let SWRConfig: typeof import('swr').SWRConfig
let SearchParamsContext: typeof import('next/dist/shared/lib/hooks-client-context.shared-runtime').SearchParamsContext
let renderToString: typeof import('react-dom/server').renderToString
let renderClient: typeof import('../../lib/testing/dom-test-utils').renderClient
let setSession: typeof import('../../lib/auth/session-store').__setBrowserSessionStateForTests
let ShellRoute: typeof import('./orbit-shell.test-helpers').ShellRoute
let AdminLayout: typeof import('../../app/(admin)/layout').default
let ServerDetailPage: typeof import('../orbit/pages/gateway/server-detail-page').ServerDetailPage
let DocsPageContent: typeof import('../docs/docs-page-content').DocsPageContent

// React decides at load whether a DOM exists, so nothing of it loads before the DOM above.
test.before(async () => {
  React = await import('react')
  ;({ act } = React)
  ;({ SWRConfig } = await import('swr'))
  ;({ SearchParamsContext } = await import('next/dist/shared/lib/hooks-client-context.shared-runtime'))
  ;({ renderToString } = await import('react-dom/server'))
  ;({ renderClient } = await import('../../lib/testing/dom-test-utils'))
  ;({ __setBrowserSessionStateForTests: setSession } = await import('../../lib/auth/session-store'))
  ;({ ShellRoute } = await import('./orbit-shell.test-helpers'))
  ;({ default: AdminLayout } = await import('../../app/(admin)/layout'))
  ;({ ServerDetailPage } = await import('../orbit/pages/gateway/server-detail-page'))
  ;({ DocsPageContent } = await import('../docs/docs-page-content'))
})

const ADMIN_APP_ROOT = new URL('../../app/(admin)/', import.meta.url).pathname

/** Every page under `app/(admin)`, as the static export serves it: with a trailing slash. */
const SHIPPED_ROUTES = readdirSync(ADMIN_APP_ROOT, { recursive: true, encoding: 'utf8' })
  .filter((path) => path === 'page.tsx' || path.endsWith('/page.tsx'))
  .map((path) => `/${path.slice(0, -'page.tsx'.length)}`)
  .sort()

const DOCUMENTS = [
  { path: 'README.md', title: 'Labby handbook', section: 'Overview', bytes: 4, status: null },
  { path: 'DESIGN.md', title: 'Labby Aurora', section: 'Overview', bytes: 4, status: null },
]

/** Server display names by id; `null` is a server the API cannot find. */
const servers: Record<string, string | null> = { alpha: 'Alpha server', my_mcp_box: '', gone: null }

globalThis.fetch = (async (input, init) => {
  const url = String(input)
  if (url.endsWith('/_docs/manifest.json')) return Response.json({ version: 1, documents: DOCUMENTS })
  if (url.includes('/_docs/')) return new Response('text')
  const { action, params } = JSON.parse(String(init?.body ?? '{}')) as { action?: string; params?: { id?: string; name?: string } }
  const id = params?.id ?? params?.name ?? ''
  if (action === 'gateway.server.get' || action === 'gateway.get') {
    if (servers[id] == null) return Response.json({ kind: 'not_found', message: 'No such server' }, { status: 404 })
    if (action === 'gateway.server.get') return Response.json({ id, name: id, source: 'custom_gateway', configured: true, enabled: true })
    return Response.json({ config: { name: id, display_name: servers[id], url: 'https://example.test/mcp', args: [] }, runtime: { name: id, connected: true, tool_count: 0, resource_count: 0, prompt_count: 0 } })
  }
  return Response.json({ kind: 'unavailable', message: 'Not part of this test' }, { status: 503 })
}) as typeof fetch

/** The admin layout at `url`, holding the page that names what its query selects. */
function consoleAt(url: string): React.ReactElement {
  const { pathname, searchParams } = new URL(url, 'http://labby.test')
  const page = pathname === '/gateway/' ? <ServerDetailPage gatewayId={searchParams.get('id')} /> : pathname === '/docs/' ? <DocsPageContent /> : null
  return (
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <ShellRoute pathname={pathname}>
        <SearchParamsContext.Provider value={searchParams}><AdminLayout>{page}</AdminLayout></SearchParamsContext.Provider>
      </ShellRoute>
    </SWRConfig>
  )
}

async function titleBecomes(expected: string) {
  for (let attempt = 0; attempt < 100 && document.title !== expected; attempt++) {
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
  }
  assert.equal(document.title, expected)
}

async function withConsole(url: string, run: (go: (url: string) => Promise<void>) => Promise<void>) {
  const mock = process.env.NEXT_PUBLIC_MOCK_DATA
  process.env.NEXT_PUBLIC_MOCK_DATA = 'true'
  const view = await renderClient(consoleAt(url))
  try {
    await run((next) => view.rerender(consoleAt(next)))
  } finally {
    await view.unmount()
    if (mock === undefined) delete process.env.NEXT_PUBLIC_MOCK_DATA
    else process.env.NEXT_PUBLIC_MOCK_DATA = mock
  }
}

test('every admin page has its own title, in the exported HTML too', () => {
  setSession({ status: 'loading' })
  const titles = SHIPPED_ROUTES.map((route) => {
    const found = [...renderToString(consoleAt(route)).matchAll(/<title>(.*?)<\/title>/g)]
    assert.equal(found.length, 1, `${route} must have one title, saw ${found.length}`)
    return found[0][1]
  })
  assert.deepEqual(titles.filter((title) => !/^\S.* - Labby$/.test(title)), [])
  assert.deepEqual(titles.filter((title, index) => titles.indexOf(title) !== index), [], 'no two pages share a title')
})

test('the title follows client navigation, in the words the navigation uses', async () => {
  await withConsole('/', async (go) => {
    assert.equal(document.title, 'Map - Home - Labby')
    for (const [url, title] of [
      ['/gateways/', 'Servers - Gateway - Labby'],
      ['/skill-sources/', 'Skills - Gateway - Labby'],
      ['/skills/', 'Skills - Catalog - Labby'],
      ['/create', 'Create - Catalog - Labby'],
      ['/logs/', 'Logs - Observe - Labby'],
      ['/settings/', 'Overview - Settings - Labby'],
      ['/settings/core/', 'Core - Settings - Labby'],
      ['/settings/authentication/', 'People and admins - Settings - Labby'],
      ['/design-system/', 'Design system - Labby'],
      ['/not-a-page/', 'Labby'],
    ]) {
      await go(url)
      assert.equal(document.title, title, url)
    }
  })
})

test('a server page is titled with the server it shows', async () => {
  await withConsole('/gateways/', async (go) => {
    await go('/gateway/?id=alpha')
    await titleBecomes('Alpha server - Gateway - Labby')
    await go('/gateway/?id=my_mcp_box')
    await titleBecomes('My MCP Box - Gateway - Labby')
    await go('/gateway/?id=gone')
    await titleBecomes('Gateway - Labby')
    await go('/gateway/?id=alpha')
    await titleBecomes('Alpha server - Gateway - Labby')
    await go('/gateways/')
    assert.equal(document.title, 'Servers - Gateway - Labby', 'the server name leaves with its page')
  })
})

test('Docs is titled with the open document', async () => {
  await withConsole('/docs/?doc=DESIGN.md', async (go) => {
    await titleBecomes('Labby Aurora - Docs - Labby')
    await go('/docs/?doc=README.md')
    await titleBecomes('Labby handbook - Docs - Labby')
    await go('/docs/?doc=missing.md')
    await titleBecomes('Labby handbook - Docs - Labby')
    await go('/settings/doctor/')
    assert.equal(document.title, 'Doctor - Settings - Labby')
  })
})

test('the sign-in and access screens are titled for themselves, not for the page behind them', async () => {
  setSession({ status: 'unauthenticated' })
  const view = await renderClient(consoleAt('/gateways/'))
  try {
    assert.equal(document.title, 'Sign in - Labby')
    await act(async () => setSession({
      status: 'authenticated', user: { sub: 'u1', email: 'u1@example.test' }, isAdmin: false, isConfiguredAdmin: false,
      authorityState: 'transport', loginAvailable: true,
    } as never))
    assert.equal(document.title, `${document.querySelector('h1')?.textContent} - Labby`)
  } finally {
    await view.unmount()
  }
})
