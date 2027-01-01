import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'
import { installTestDom, renderClient } from '@/lib/testing/dom-test-utils.tsx'
import { __setBrowserSessionStateForTests, getSessionAuthority } from '@/lib/auth/session-store.ts'
import type { AuthoritySnapshot } from '@/lib/auth/authority.ts'
let StashPage: typeof import('./stash-page.tsx').StashPage
test.before(async () => { ({ StashPage } = await import('./stash-page.tsx')) })

installTestDom()
// This DOM does not move its address with its history.
const moveTo = (address: string): void => (window as unknown as { happyDOM: { setURL: (url: string) => void } }).happyDOM.setURL(new URL(address, 'http://localhost').toString())
window.history.replaceState = (_state, _title, address) => moveTo(String(address))
const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
  window.history.replaceState(null, '', '/')
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})
const personal: AuthoritySnapshot = { schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1', activeOwner: { kind: 'personal', id: 'principal-1' }, teams: [{ id: 'team-1', role: 'member', membershipEpoch: 1, policyEpoch: 1 }], projects: [], capabilities: ['scope.read'], generation: 1 } as never
Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })
Object.defineProperty(globalThis, 'NodeFilter', { configurable: true, value: window.NodeFilter })
const file = (id: string, more: Record<string, unknown> = {}) => ({ file_id: id, uri: `stash://me/files/${id}`, open_url: `https://labby.test/stash/?file=${id}`, display_name: `${id}.txt`, size_bytes: 1, created_at: 1, updated_at: 1, owned: true, agent_access: true, ...more })

async function waitFor(assertion: () => void, timeoutMs = 2_000) {
  const deadline = Date.now() + timeoutMs
  let lastError: unknown
  while (Date.now() < deadline) {
    try { assertion(); return } catch (error) { lastError = error }
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 5)) })
  }
  throw lastError
}

/** A Stash with these files, and every request that reached it. */
function serve(files: Array<Record<string, unknown>>, answer: (url: URL, body: Record<string, unknown>) => Response | undefined = () => undefined) {
  const asked: URL[] = []
  const actions: Array<Record<string, unknown>> = []
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    asked.push(url)
    const body = init?.method === 'POST' ? JSON.parse(String(init.body)) as Record<string, unknown> : {}
    if (body.action) actions.push(body)
    const given = answer(url, body)
    if (given) return given
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [], next_cursor: null })
    return Response.json({ files, next_cursor: null })
  }
  return { asked, actions }
}

const button = (name: RegExp, root: ParentNode = document) => [...root.querySelectorAll<HTMLElement>('button')].find(item => name.test(item.getAttribute('aria-label') ?? item.textContent ?? ''))!

/** React loads before this DOM is there, so it does not listen for what is typed. */
async function type(field: HTMLInputElement, value: string) {
  const key = Object.keys(field).find(name => name.startsWith('__reactProps$'))!
  const props = (field as unknown as Record<string, { onChange: (event: unknown) => void }>)[key]!
  await act(async () => props.onChange({ target: { value } }))
}

async function choose(name: string, item: RegExp) {
  await act(async () => document.querySelector(`[aria-label="Actions for ${name}"]`)!.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' })))
  const found = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(entry => item.test(entry.textContent || ''))
  assert.ok(found, `${name} has ${item}`)
  await act(async () => found.click())
}

test('an address that names a file opens it, in a frame of its own when it is a page', async () => {
  document.body.replaceChildren()
  window.history.replaceState(null, '', '/stash/?file=page')
  const { asked } = serve([], url => {
    if (url.pathname.endsWith('/files/page/content')) return new Response('<h1 title="a &amp; b">Report</h1>')
    if (url.pathname.endsWith('/files/page')) return Response.json(file('page', { display_name: 'report.html', content_type: 'text/html', folder: 'agents/claude' }))
  })
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.ok(document.querySelector('[role="dialog"] iframe')))
    const frame = document.querySelector('[role="dialog"] iframe')!
    assert.doesNotMatch(frame.getAttribute('sandbox')!, /allow-same-origin|allow-top-navigation|allow-forms/)
    // The document around the page holds the policy that its frame is under.
    assert.match(frame.getAttribute('srcdoc')!, /^<!doctype html><meta [^>]*default-src 'none'[^>]*connect-src 'none'/)
    const around = new window.DOMParser().parseFromString(frame.getAttribute('srcdoc')!, 'text/html')
    const inner = around.querySelector('iframe')!
    assert.equal(inner.getAttribute('sandbox'), frame.getAttribute('sandbox'))
    assert.match(inner.getAttribute('srcdoc')!, /connect-src 'none'.*<h1 title="a &amp; b">Report<\/h1>$/)
    assert.equal(asked.filter(url => url.pathname.endsWith('/files/page')).length, 1)
    await act(async () => button(/^Close$/).click())
    assert.equal(window.location.search, '', 'a reload does not open a closed file again')
  } finally { await view.unmount() }
})

test('a linked file that is gone is said to be, and one in another workspace opens after a switch', async () => {
  document.body.replaceChildren()
  window.history.replaceState(null, '', '/stash/?file=gone')
  serve([], url => url.pathname.endsWith('/files/gone') ? Response.json({ kind: 'not_found', message: 'no' }, { status: 404 }) : undefined)
  let view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /linked file could not be opened/))
  await view.unmount()

  __setBrowserSessionStateForTests({ status: 'authenticated', csrfToken: 'csrf', user: { sub: 'me' }, authority: personal } as never)
  window.history.replaceState(null, '', '/stash/?file=plan&team=team-1')
  const { asked } = serve([])
  view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.match(view.container.textContent || '', /in the Stash of the Team team-1/))
    assert.ok(!asked.some(url => url.pathname.endsWith('/files/plan')), 'it is not looked for in the wrong Stash')
    await act(async () => button(/Open it there/).click())
    assert.equal(getSessionAuthority()?.activeTeamId, 'team-1')
  } finally { await view.unmount() }
})

test('a personal file link opened in a workspace without a Stash offers the switch', async () => {
  document.body.replaceChildren()
  __setBrowserSessionStateForTests({ status: 'authenticated', csrfToken: 'csrf', user: { sub: 'me' }, authority: { ...personal, activeOwner: { kind: 'installation', id: 'installation' } } } as never)
  window.history.replaceState(null, '', '/stash/?file=plan')
  serve([])
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.match(view.container.textContent || '', /in your personal Stash/))
    assert.ok(button(/Open it there/))
  } finally { await view.unmount() }
})

test('what agents made is listed apart, and a search tells it apart too', async () => {
  document.body.replaceChildren()
  const made = file('made', { folder: 'agents/claude' })
  const { asked } = serve([made, file('mine'), file('theirs', { folder: 'agents', owned: false }), file('near', { folder: 'agents-plan' })])
  const view = await renderClient(<StashPage />)
  const rows = () => [...view.container.querySelectorAll('article')].map(row => row.getAttribute('aria-label')).sort()
  try {
    await waitFor(() => assert.equal(rows().length, 4))
    await act(async () => button(/^Agents$/).click())
    await waitFor(() => assert.equal(asked.at(-1)?.searchParams.get('space'), 'agents'))
    await waitFor(() => assert.deepEqual(rows(), ['made.txt']))
    await act(async () => button(/^Yours$/).click())
    await waitFor(() => assert.equal(asked.at(-1)?.searchParams.get('space'), 'yours'))
    await waitFor(() => assert.deepEqual(rows(), ['mine.txt', 'near.txt']))
    const search = view.container.querySelector<HTMLInputElement>('input[placeholder="Search the stash"]')!
    await type(search, 'm')
    await waitFor(() => assert.equal(asked.at(-1)?.searchParams.get('query'), 'm'))
    assert.equal(asked.at(-1)?.searchParams.get('space'), null)
    assert.deepEqual(rows(), ['mine.txt', 'near.txt'])
  } finally { await view.unmount() }
})

test('a file is hidden from agents and given back, and only its owner has the choice', async () => {
  document.body.replaceChildren()
  const { actions } = serve([file('plan'), file('theirs', { owned: false })], (_, body) => body.action === 'stash.set_agent_access'
    ? Response.json(file('plan', { agent_access: (body.params as { allowed: boolean }).allowed })) : undefined)
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.ok(view.container.querySelector('article')))
    await choose('plan.txt', /Hide from agents/)
    await waitFor(() => assert.match(view.container.querySelector('article[aria-label="plan.txt"]')!.textContent || '', /Hidden from agents/))
    await choose('plan.txt', /Let agents use it/)
    await waitFor(() => assert.doesNotMatch(view.container.querySelector('article[aria-label="plan.txt"]')!.textContent || '', /Hidden from agents/))
    assert.deepEqual(actions.map(({ params }) => (params as { allowed: boolean }).allowed), [false, true])
    await assert.rejects(choose('theirs.txt', /agents|Public links/))
  } finally { await view.unmount() }
})

test('a file opened beside a link to another workspace leaves that link usable', async () => {
  document.body.replaceChildren()
  __setBrowserSessionStateForTests({ status: 'authenticated', csrfToken: 'csrf', user: { sub: 'me' }, authority: personal } as never)
  window.history.replaceState(null, '', '/stash/?file=plan&team=team-1')
  serve([file('mine', { content_type: 'text/plain' })], url => url.pathname.endsWith('/content') ? new Response('hello') : undefined)
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.ok(view.container.querySelector('article')))
    await choose('mine.txt', /^(Open|Preview|View)/)
    await waitFor(() => assert.ok(document.querySelector('[role="dialog"]')))
    await act(async () => button(/^Close$/).click())
    assert.equal(window.location.search, '?file=plan&team=team-1')
  } finally { await view.unmount() }
})

test('a public link made while the list loads stays in it, unless it was turned off again', async () => {
  document.body.replaceChildren()
  const link = (id: string) => ({ link_id: id, url: `https://labby.test/p/${id}`, file_id: 'plan', display_name: 'plan.txt', created_at: 1, has_password: false, email_domains: [] })
  let answer!: (response: Response) => void
  let made = 0
  serve([file('plan')], (_, body) => {
    if (body.action === 'stash.public_links.list') return new Promise<Response>(resolve => { answer = resolve }) as never
    if (body.action === 'stash.public_links.create') return Response.json(link(made++ ? 'new' : 'brief'))
    if (body.action === 'stash.public_links.revoke') return Response.json({ revoked: true })
  })
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.ok(view.container.querySelector('article')))
    await choose('plan.txt', /Public links/)
    await waitFor(() => assert.ok(answer))
    const create = () => act(async () => { document.querySelector('[role="dialog"] form')!.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true })) })
    await create()
    await waitFor(() => assert.ok(button(/^Turn off .*brief$/)))
    await act(async () => button(/^Turn off .*brief$/).click())
    await waitFor(() => assert.match(document.querySelector('[role="dialog"]')!.textContent || '', /Link turned off/))
    await create()
    await waitFor(() => assert.match(document.querySelector('[aria-label="Public links"]')?.textContent || '', /p\/new/))
    await act(async () => answer(Response.json({ links: [link('new'), link('brief'), link('old')] })))
    await waitFor(() => assert.match(document.querySelector('[aria-label="Public links"]')!.textContent || '', /p\/new.*p\/old/))
    assert.doesNotMatch(document.querySelector('[aria-label="Public links"]')!.textContent || '', /brief/)
  } finally { await view.unmount() }
})

test('a public link is made with its limits, copied, and turned off', async () => {
  document.body.replaceChildren()
  const copied: string[] = []
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async (value: string) => { copied.push(value) } } })
  const link = (id: string, more = {}) => ({ link_id: id, url: `https://labby.test/p/${id}`, file_id: 'plan', display_name: 'plan.txt', created_at: 1, has_password: false, email_domains: [], ...more })
  let refuse = true
  const { actions } = serve([file('plan')], (_, body) => {
    if (body.action === 'stash.public_links.list') return Response.json({ links: [link('old')] })
    if (body.action === 'stash.public_links.create') {
      if (refuse) { refuse = false; return Response.json({ kind: 'invalid_param', message: 'not a domain' }, { status: 400 }) }
      return Response.json(link('new', { expires_at: 4_000_000_000, email_domains: ['example.com'] }))
    }
    if (body.action === 'stash.public_links.revoke') return Response.json({ revoked: true })
  })
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.ok(view.container.querySelector('article')))
    await choose('plan.txt', /Public links/)
    await waitFor(() => assert.match(document.querySelector('[aria-label="Public links"]')?.textContent || '', /p\/old.*Anyone with the link · stays on/))
    const domains = document.querySelector<HTMLInputElement>('[role="dialog"] input[placeholder="example.com"]')!
    await type(domains, 'example.com, example.org')
    const create = () => act(async () => { document.querySelector('[role="dialog"] form')!.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true })) })
    await create()
    await waitFor(() => assert.match(document.querySelector('[role="dialog"] [role="alert"]')?.textContent || '', /not a domain/))
    await create()
    await waitFor(() => assert.match(document.querySelector('[role="dialog"]')!.textContent || '', /Link created and copied/))
    assert.deepEqual(copied, ['https://labby.test/p/new'])
    assert.deepEqual(actions.at(-1), { action: 'stash.public_links.create', params: { file_id: 'plan', expires_in_seconds: 604_800, email_domains: ['example.com', 'example.org'], owner_kind: 'personal' } })
    await act(async () => button(/^Turn off .*old$/).click())
    await waitFor(() => assert.doesNotMatch(document.querySelector('[aria-label="Public links"]')!.textContent || '', /p\/old/))
    assert.deepEqual(actions.at(-1)?.params, { file_id: 'plan', link_id: 'old', owner_kind: 'personal' })
  } finally { await view.unmount() }
})
