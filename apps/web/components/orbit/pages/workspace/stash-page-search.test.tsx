import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'
import { Window } from 'happy-dom'

const file = (id: string) => ({ file_id: id, uri: `stash://me/files/${id}`, display_name: `${id}.txt`, size_bytes: 1, created_at: 1, updated_at: 1, owned: true })

function installDomBeforeReactDom() {
  const browser = new Window()
  for (const [key, value] of Object.entries({ window: browser, document: browser.document, navigator: browser.navigator, DOMException: browser.DOMException, Node: browser.Node, Element: browser.Element, HTMLElement: browser.HTMLElement, HTMLInputElement: browser.HTMLInputElement, InputEvent: browser.InputEvent, MouseEvent: browser.MouseEvent, PointerEvent: browser.PointerEvent, KeyboardEvent: browser.KeyboardEvent, CustomEvent: browser.CustomEvent, MutationObserver: browser.MutationObserver })) {
    Object.defineProperty(globalThis, key, { configurable: true, value })
  }
  Object.defineProperty(globalThis, 'getComputedStyle', { configurable: true, value: browser.getComputedStyle.bind(browser) })
  Object.defineProperty(globalThis, 'requestAnimationFrame', { configurable: true, value: (callback: FrameRequestCallback) => browser.setTimeout(() => callback(Date.now()), 0) })
  Object.defineProperty(globalThis, 'cancelAnimationFrame', { configurable: true, value: (handle: number) => browser.clearTimeout(handle as unknown as Parameters<typeof browser.clearTimeout>[0]) })
  Object.defineProperty(globalThis, 'IS_REACT_ACT_ENVIRONMENT', { configurable: true, value: true })
}

async function waitFor(assertion: () => void) {
  const deadline = Date.now() + 2_000
  let lastError: unknown
  while (Date.now() < deadline) {
    try { assertion(); return } catch (error) { lastError = error }
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 5)) })
  }
  throw lastError
}

test('search rejects stale responses and does not refresh stats', async () => {
  installDomBeforeReactDom()
  const [{ StashPage }, { renderClient }] = await Promise.all([
    import('./stash-page.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  let statsCalls = 0
  const pending = new Map<string, (response: Response) => void>()
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) { statsCalls += 1; return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 }) }
    const query = url.searchParams.get('query') || ''
    if (!query) return Response.json({ files: [file('initial')], next_cursor: null })
    return new Promise<Response>(resolve => pending.set(query, resolve))
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /initial\.txt/))
  const search = view.container.querySelector('input[aria-label="Search the stash"]') as HTMLInputElement
  const setSearch = async (value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(search, value)
    search.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
  })
  await setSearch('old')
  await waitFor(() => assert.ok(pending.has('old')))
  await setSearch('new')
  await waitFor(() => assert.ok(pending.has('new')))
  await act(async () => { pending.get('new')!(Response.json({ files: [file('new')], next_cursor: null })) })
  await waitFor(() => assert.match(view.container.textContent || '', /new\.txt/))
  await act(async () => { pending.get('old')!(Response.json({ files: [file('old')], next_cursor: null })) })
  assert.doesNotMatch(view.container.textContent || '', /old\.txt/)
  assert.equal(statsCalls, 1)
  await view.unmount()
})

test('manage mutation errors remain visible inside the active dialog', async () => {
  document.body.replaceChildren()
  const [{ ManageDialog }, { renderClient }] = await Promise.all([
    import('./stash-page.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  globalThis.fetch = async (input) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/grants')) return Response.json({ grants: [], next_cursor: null })
    return Response.json({ kind: 'conflict', message: 'Rename conflict' }, { status: 409 })
  }
  const target = file('managed')
  const view = await renderClient(<ManageDialog file={target} onClose={() => {}} onChanged={async () => {}} onError={() => {}} />)
  await waitFor(() => assert.ok(document.body.querySelector('[role="dialog"]')))
  const input = document.body.querySelector('[role="dialog"] input') as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(input, 'renamed.txt')
    input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'renamed.txt' }) as unknown as Event)
  })
  const rename = [...document.body.querySelectorAll('button')].find(button => /^Rename$/.test(button.textContent || ''))!
  await act(async () => { rename.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => assert.match(document.body.querySelector('[role="dialog"]')?.textContent || '', /That name is already used/))
  await view.unmount()
})

test('a search that could not be read never shows the files of the search before it', async () => {
  document.body.replaceChildren()
  const [{ StashPage }, { renderClient }] = await Promise.all([
    import('./stash-page.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  let failing = true
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [], next_cursor: null })
    if (url.searchParams.get('query') && failing) return Response.json({ message: 'search is failing' }, { status: 500 })
    return Response.json({ files: url.searchParams.get('query') ? [] : [file('initial')], next_cursor: url.searchParams.get('query') ? null : 'next' })
  }
  const view = await renderClient(<StashPage />)
  const text = () => view.container.textContent || ''
  await waitFor(() => assert.match(text(), /initial\.txt/))
  const search = view.container.querySelector('input[aria-label="Search the stash"]') as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(search, 'report')
    search.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'report' }) as unknown as Event)
  })
  await waitFor(() => assert.match(text(), /search is failing/))
  assert.doesNotMatch(text(), /initial\.txt|No matches|Load more/)
  assert.match(text(), /files could not be read/i)

  failing = false
  const retry = [...view.container.querySelectorAll('button')].find(button => button.textContent === 'Retry')!
  await act(async () => { retry.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => assert.match(text(), /No matches on this page/))
  await view.unmount()
})

test('a search in contents asks for them and shows the text around the match', async () => {
  document.body.replaceChildren()
  const previousFetch = globalThis.fetch
  const [{ StashPage }, { renderClient }] = await Promise.all([
    import('./stash-page.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  const asked: string[] = []
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [], next_cursor: null })
    asked.push(url.search)
    const query = url.searchParams.get('query')
    if (url.searchParams.get('in') === 'content') return Response.json({ files: query === 'quota' ? [{ ...file('notes'), snippet: 'raise the <b>quota</b> first' }] : [], next_cursor: null })
    return Response.json({ files: query ? [] : [file('initial')], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  try {
    const text = () => view.container.textContent || ''
    const choice = (label: string) => [...view.container.querySelectorAll<HTMLButtonElement>('[aria-label="Search in"] button')].find(item => item.textContent === label)!
    const search = async (value: string) => act(async () => {
      const field = view.container.querySelector('input[aria-label="Search the stash"]') as HTMLInputElement
      Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(field, value)
      field.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
    })
    await waitFor(() => assert.match(text(), /initial\.txt/))
    await act(async () => choice('Contents').click())
    assert.equal(choice('Contents').getAttribute('aria-pressed'), 'true')
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 300)) })
    assert.deepEqual(asked, [''], 'without words the choice reads nothing again')
    await search('quota')
    await waitFor(() => assert.equal(view.container.querySelector('.ws-snippet')?.textContent, 'raise the <b>quota</b> first'))
    assert.equal(asked.at(-1), '?query=quota&in=content')
    await act(async () => choice('Names').click())
    await waitFor(() => assert.match(text(), /No matches on this page/))
    assert.equal(asked.at(-1), '?query=quota')
    await act(async () => choice('Contents').click())
    await waitFor(() => assert.match(text(), /notes\.txt/))
    await search('nothing')
    await waitFor(() => assert.match(text(), /No file contains these words/))
  } finally { await view.unmount(); globalThis.fetch = previousFetch }
})

test('a failed refresh keeps the files already listed', async () => {
  document.body.replaceChildren()
  const [{ StashPage }, { renderClient }] = await Promise.all([
    import('./stash-page.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  let pages = 0
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [], next_cursor: null })
    return pages++ ? Response.json({ message: 'page is failing' }, { status: 500 }) : Response.json({ files: [file('kept')], next_cursor: 'next' })
  }
  const view = await renderClient(<StashPage />)
  const text = () => view.container.textContent || ''
  await waitFor(() => assert.match(text(), /kept\.txt/))
  const more = [...view.container.querySelectorAll('button')].find(button => button.textContent === 'Load more')!
  await act(async () => { more.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => assert.match(text(), /page is failing/))
  assert.match(text(), /kept\.txt/)
  assert.doesNotMatch(text(), /could not be read/)
  const retry = [...view.container.querySelectorAll('button')].find(button => button.textContent === 'Retry')!
  await act(async () => { retry.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => { assert.equal(pages, 3); assert.match(text(), /page is failing/) })
  assert.match(text(), /kept\.txt/)
  await view.unmount()
})

test('the manage dialog says there are no grants only after reading them', async () => {
  const [{ ManageDialog }, { renderClient }] = await Promise.all([
    import('./stash-page.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  const open = async (grants: () => Promise<Response>) => {
    document.body.replaceChildren()
    globalThis.fetch = async () => grants()
    const view = await renderClient(<ManageDialog file={file('managed')} onClose={() => {}} onChanged={async () => {}} onError={() => {}} />)
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)) })
    const text = document.body.querySelector('[role="dialog"]')?.textContent || ''
    await view.unmount()
    return text
  }
  assert.match(await open(async () => Response.json({ grants: [], next_cursor: null })), /Not shared with anyone/)
  const failed = await open(async () => Response.json({ message: 'grants are failing' }, { status: 500 }))
  assert.match(failed, /could not check who has access/)
  assert.doesNotMatch(failed, /Not shared with anyone/)
  assert.doesNotMatch(await open(() => new Promise(() => {})), /Not shared with anyone/)
})

test('long manage-file details have a keyboard-reachable bounded scroll region', async () => {
  installDomBeforeReactDom()
  const [{ ManageDialog }, { renderClient }] = await Promise.all([
    import('./stash-page.tsx'), import('@/lib/testing/dom-test-utils.tsx'),
  ])
  document.body.replaceChildren()
  const previousFetch = globalThis.fetch
  const rows = Array.from({ length: 80 }, (_, i) => ({ grant_id: 'made-up-'+i, grantee_principal_id: 'reader-'+i }))
  globalThis.fetch = async (input, init) => {
    assert.equal(init?.method ?? 'GET', 'GET')
    assert.match(String(input), /\/grants/)
    return Response.json({ grants: rows, next_cursor: 'made-up-next' })
  }
  const view = await renderClient(<ManageDialog file={file('managed')} onClose={() => {}} onChanged={async () => { throw new Error('unexpected change') }} onError={() => {}} />)
  try {
    await waitFor(() => assert.match(document.body.querySelector('[role="dialog"]')?.textContent ?? '', /reader-79/))
    const body = document.querySelector<HTMLElement>('[role="region"][aria-label="File details"]')
    assert.ok(body)
    assert.equal(body.tabIndex, 0)
    assert.match(body.className, /min-h-0/)
    assert.match(body.className, /overflow-y-auto/)
    assert.match(body.textContent ?? '', /reader-0.*reader-79.*Show more/)
    assert.ok(!body.querySelector('[data-slot="dialog-close"]'))
  } finally { await view.unmount(); globalThis.fetch = previousFetch }
})
