import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'
import { readFile } from 'node:fs/promises'
import { installTestDom, renderClient } from '@/lib/testing/dom-test-utils.tsx'
import { __setBrowserSessionStateForTests } from '@/lib/auth/session-store.ts'
import type { AuthoritySnapshot } from '@/lib/auth/authority.ts'
let StashPage: typeof import('./stash-page.tsx').StashPage
test.before(async () => { ({ StashPage } = await import('./stash-page.tsx')) })

installTestDom()
const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})
const teamAuthority: AuthoritySnapshot = { schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1', activeOwner: { kind: 'team', id: 'team-1' }, activeTeamId: 'team-1', teams: [{ id: 'team-1', role: 'member', membershipEpoch: 1, policyEpoch: 1 }], projects: [{ id: 'project-1', role: 'manager' }], capabilities: ['scope.read'], generation: 1 }
Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })
Object.defineProperty(globalThis, 'InputEvent', { configurable: true, value: window.InputEvent })
Object.defineProperty(globalThis, 'NodeFilter', { configurable: true, value: window.NodeFilter })
const file = (id: string) => ({ file_id: id, uri: `stash://me/files/${id}`, display_name: `${id}.txt`, size_bytes: 1, created_at: 1, updated_at: 1, owned: true })

async function waitFor(assertion: () => void, timeoutMs = 2_000) {
  const deadline = Date.now() + timeoutMs
  let lastError: unknown
  while (Date.now() < deadline) {
    try { assertion(); return } catch (error) { lastError = error }
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 5)) })
  }
  throw lastError
}

test('folder pagination accepts one request at a time and clears a recovered page error', async () => {
  document.body.replaceChildren()
  const pending: Array<(response: Response) => void> = []
  const cursors: string[] = []
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) {
      if (!url.searchParams.has('cursor')) return Response.json({ folders: [{ folder: 'a', file_count: 1 }], next_cursor: 'a' })
      cursors.push(url.searchParams.get('cursor')!)
      return new Promise<Response>(resolve => pending.push(resolve))
    }
    return Response.json({ files: [], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  try {
    const more = () => [...view.container.querySelectorAll('button')].find(button => /More folders/.test(button.textContent || ''))
    await waitFor(() => assert.ok(more()))
    await act(async () => { more()!.click(); more()!.click() })
    assert.deepEqual(cursors, ['a'], 'a synchronous guard rejects repeated pagination clicks')
    await act(async () => pending[0]!(Response.json({ kind: 'busy', message: 'retry' }, { status: 429 })))
    await waitFor(() => assert.match(view.container.textContent || '', /Folder catalog unavailable/))
    await act(async () => more()!.click())
    await act(async () => pending[1]!(Response.json({ folders: [{ folder: 'b', file_count: 1 }], next_cursor: null })))
    await waitFor(() => assert.match(view.container.textContent || '', /b \(1\)/))
    assert.doesNotMatch(view.container.textContent || '', /Folder catalog unavailable/)
    assert.ok(more() === undefined)
  } finally { await view.unmount() }
})

test('folder pagination is canceled on catalog refresh and unmount, and stale pages cannot republish', async () => {
  document.body.replaceChildren()
  const pending: Array<{ signal: AbortSignal; resolve: (response: Response) => void }> = []
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/uploads')) return Response.json(file('uploaded'))
    if (url.pathname.endsWith('/folders')) {
      if (!url.searchParams.has('cursor')) return Response.json({ folders: [{ folder: 'a', file_count: 1 }], next_cursor: 'a' })
      return new Promise<Response>(resolve => pending.push({ signal: init!.signal as AbortSignal, resolve }))
    }
    return Response.json({ files: [], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  const more = () => [...view.container.querySelectorAll('button')].find(button => /More folders/.test(button.textContent || ''))!
  try {
    await waitFor(() => assert.ok(more()))
    await act(async () => more().click())
    const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))!
    const drop = new window.Event('drop', { bubbles: true, cancelable: true })
    Object.defineProperty(drop, 'dataTransfer', { value: { files: [new File(['x'], 'uploaded.txt')] } })
    await act(async () => dropTarget.dispatchEvent(drop))
    await waitFor(() => assert.equal(pending[0]!.signal.aborted, true))
    await waitFor(() => assert.equal(more().disabled, false))
    await act(async () => pending[0]!.resolve(Response.json({ folders: [{ folder: 'stale', file_count: 1 }], next_cursor: null })))
    assert.doesNotMatch(view.container.textContent || '', /stale \(1\)/)
    await act(async () => more().click())
  } finally { await view.unmount() }
  assert.equal(pending[1]!.signal.aborted, true)
  await act(async () => pending[1]!.resolve(Response.json({ folders: [], next_cursor: null })))
})

test('folder selection immediately clears old files, cursors and dialogs when the next folder fails', async () => {
  document.body.replaceChildren()
  let failed = false
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [{ folder: 'repo-A', file_count: 1 }, { folder: 'repo-B', file_count: 1 }], next_cursor: null })
    if (url.pathname.endsWith('/grants')) return Response.json({ grants: [], next_cursor: null })
    if (url.searchParams.get('folder') === 'repo-B') { failed = true; return Response.json({ kind: 'busy', message: 'B unavailable' }, { status: 429 }) }
    return Response.json({ files: [{ ...file('a'), folder: 'repo-A' }], next_cursor: 'old-A-cursor' })
  }
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.ok(view.container.querySelector('article')))
    await act(async () => view.container.querySelector<HTMLButtonElement>('[aria-label="Actions for a.txt"]')!.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' })))
    const manage = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => /Manage file/.test(item.textContent || ''))
    assert.ok(manage, 'the menu exposes all management operations')
    await act(async () => manage.click())
    await waitFor(() => assert.ok(document.querySelector('[role="dialog"]')))
    await act(async () => {
      const select = view.container.querySelector<HTMLSelectElement>('select[aria-label="Document folder"]')!
      select.value = 'folder:repo-B'
      select.dispatchEvent(new window.Event('change', { bubbles: true }))
    })
    assert.ok(view.container.querySelector('article') === null, 'folder selection must clear prior rows immediately')
    assert.ok(document.querySelector('[role="dialog"]') === null)
    assert.match(view.container.textContent || '', /Loading your files/)
    assert.doesNotMatch(view.container.textContent || '', /Load more/)
    await waitFor(() => assert.equal(failed, true))
    await waitFor(() => assert.match(view.container.querySelector('[role="alert"]')?.textContent || '', /Stash is busy/))
    assert.ok(view.container.querySelector('article') === null, 'a failed folder fetch cannot restore earlier files')
    assert.doesNotMatch(view.container.textContent || '', /Load more/)
  } finally { await view.unmount() }
})

test('selecting a repo folder filters files and sends new uploads into that folder', async () => {
  document.body.replaceChildren()
  const queriedFolders: Array<string | null> = []
  let uploadedFolder: string | undefined
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [{ folder: 'org/repo', file_count: 1 }], next_cursor: null })
    if (url.pathname.endsWith('/uploads')) {
      uploadedFolder = decodeURIComponent(new Headers(init?.headers).get('x-labby-stash-folder') || '')
      return Response.json(file('new'))
    }
    queriedFolders.push(url.searchParams.get('folder'))
    return Response.json({ files: [{ ...file('context'), folder: 'org/repo' }], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /org\/repo \(1\)/))
  const select = view.container.querySelector('select[aria-label="Document folder"]') as HTMLSelectElement
  await act(async () => { select.value = 'folder:org/repo'; select.dispatchEvent(new window.Event('change', { bubbles: true })) })
  await waitFor(() => assert.equal(queriedFolders.at(-1), 'org/repo'))
  assert.match(view.container.textContent || '', /Uploads go to org\/repo/)
  const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))!
  const event = new window.Event('drop', { bubbles: true, cancelable: true })
  Object.defineProperty(event, 'dataTransfer', { value: { files: [new File(['x'], 'new.txt')] } })
  await act(async () => { dropTarget.dispatchEvent(event) })
  await waitFor(() => assert.equal(uploadedFolder, 'org/repo'))
  await act(async () => { select.value = 'folder:'; select.dispatchEvent(new window.Event('change', { bubbles: true })) })
  await waitFor(() => assert.equal(queriedFolders.at(-1), ''))
  await act(async () => { select.value = 'all'; select.dispatchEvent(new window.Event('change', { bubbles: true })) })
  await waitFor(() => assert.equal(queriedFolders.at(-1), null))
  await view.unmount()
})

test('Stash renders live data and appends the next cursor page', async () => {
  document.body.replaceChildren()
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 2, owned_shared_file_count: 0, owned_committed_bytes: 2, owned_reserved_bytes: 0 })
    return Response.json(url.searchParams.has('cursor') ? { files: [file('second')], next_cursor: null } : { files: [file('first')], next_cursor: 'next' })
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /first\.txt/))
  const loadMore = [...view.container.querySelectorAll('button')].find(button => button.textContent?.includes('Load more'))
  assert.ok(loadMore)
  await act(async () => { loadMore.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => assert.match(view.container.textContent || '', /first\.txt.*second\.txt/))
  await view.unmount()
})

test('Stash can continue an empty page to a later result', async () => {
  document.body.replaceChildren()
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 2, owned_shared_file_count: 0, owned_committed_bytes: 2, owned_reserved_bytes: 0 })
    return Response.json(url.searchParams.has('cursor')
      ? { files: [file('needle')], next_cursor: null }
      : { files: [], next_cursor: 'next' })
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))
  const loadMore = [...view.container.querySelectorAll('button')].find(button => button.textContent?.includes('Load more'))
  assert.ok(loadMore)
  await act(async () => { loadMore.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => assert.match(view.container.textContent || '', /needle\.txt/))
  await view.unmount()
})

test('Stash accessibility gate covers names, status, upload equivalence, and reduced motion', async () => {
  document.body.replaceChildren()
  globalThis.fetch = async input => String(input).includes('/stats')
    ? Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    : Response.json({ files: [], next_cursor: null })
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))

  const status = view.container.querySelector('[role="status"][aria-live="polite"]')
  assert.ok(status, 'mutation results require a polite live region')
  const uploadButtons = [...view.container.querySelectorAll('button')].filter(button => /upload|drop files here/i.test(button.textContent || '') || /upload/i.test(button.getAttribute('aria-label') || ''))
  assert.equal(uploadButtons.length >= 2, true, 'button and drop-zone upload paths must both be operable controls')
  const dropTarget = uploadButtons.find(button => /drop files here/i.test(button.textContent || ''))
  assert.ok(dropTarget)
  dropTarget.focus()
  assert.ok(document.activeElement === dropTarget, 'drop-zone browse equivalent must receive keyboard focus')
  assert.ok(view.container.querySelector('input[type="file"]'), 'keyboard browse and drag/drop must share one file input')
  assert.ok(view.container.querySelector('label input[aria-label="Search the stash"]'), 'file search requires an accessible wrapping label')

  const css = await readFile(new URL('../../../../app/globals.css', import.meta.url), 'utf8')
  assert.match(css, /@media \(prefers-reduced-motion: reduce\)/)
  assert.match(css, /animation:\s*none !important/)
  assert.match(css, /transition-duration:\s*1ms !important/)
  await view.unmount()
})

test('Stash preserves mixed upload outcomes and retries only the failed file', async () => {
  document.body.replaceChildren()
  let failedOnce = false
  const uploaded: string[] = []
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/uploads')) {
      const name = decodeURIComponent(new Headers(init?.headers).get('x-labby-stash-filename') || '')
      uploaded.push(name)
      if (name === 'retry.txt' && !failedOnce) {
        failedOnce = true
        return Response.json({ kind: 'conflict', message: 'try again' }, { status: 409 })
      }
      return Response.json({ file_id: name, uri: `stash://me/files/${name}` }, { status: 201 })
    }
    return Response.json({ files: [], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))
  const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))
  assert.ok(dropTarget)
  const event = new window.Event('drop', { bubbles: true, cancelable: true })
  Object.defineProperty(event, 'dataTransfer', { value: { files: [new File(['ok'], 'ok.txt'), new File(['retry'], 'retry.txt')] } })
  await act(async () => { dropTarget.dispatchEvent(event) })
  await waitFor(() => { assert.match(view.container.textContent || '', /ok\.txt — complete/); assert.match(view.container.textContent || '', /retry\.txt — failed/) })
  const retry = [...view.container.querySelectorAll('button')].find(button => /retry upload/i.test(button.textContent || ''))
  assert.ok(retry)
  await act(async () => { retry.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => { assert.deepEqual(uploaded, ['ok.txt', 'retry.txt', 'retry.txt']); assert.match(view.container.textContent || '', /retry\.txt — complete/) })
  await view.unmount()
})

test('Stash cancellation is scoped to one queued file and remains retryable', async () => {
  document.body.replaceChildren()
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    if (!url.pathname.endsWith('/uploads')) return Response.json({ files: [], next_cursor: null })
    return new Promise<Response>((_resolve, reject) => init?.signal?.addEventListener('abort', () => reject(new DOMException('canceled', 'AbortError')), { once: true }))
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))
  const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))
  assert.ok(dropTarget)
  const event = new window.Event('drop', { bubbles: true, cancelable: true })
  Object.defineProperty(event, 'dataTransfer', { value: { files: [new File(['wait'], 'cancel.txt')] } })
  await act(async () => { dropTarget.dispatchEvent(event) })
  await waitFor(() => assert.ok([...view.container.querySelectorAll('button')].some(button => /^Cancel$/.test(button.textContent || ''))))
  const cancel = [...view.container.querySelectorAll('button')].find(button => /^Cancel$/.test(button.textContent || ''))
  assert.ok(cancel)
  await act(async () => { cancel.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => assert.match(view.container.textContent || '', /cancel\.txt — canceled/))
  assert.ok([...view.container.querySelectorAll('button')].some(button => /retry upload/i.test(button.textContent || '')))
  await view.unmount()
})

test('Stash bounds overlapping upload batches to two workers and rejects overflow without eviction', async () => {
  document.body.replaceChildren()
  let active = 0
  let maxActive = 0
  const started: string[] = []
  const completions: Array<() => void> = []
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    if (!url.pathname.endsWith('/uploads')) return Response.json({ files: [], next_cursor: null })
    const name = decodeURIComponent(new Headers(init?.headers).get('x-labby-stash-filename') || '')
    started.push(name)
    active += 1
    maxActive = Math.max(maxActive, active)
    await new Promise<void>(resolve => completions.push(resolve))
    active -= 1
    return Response.json({ file_id: name, uri: `stash://me/files/${name}` }, { status: 201 })
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))
  const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))
  assert.ok(dropTarget)
  const drop = async (names: string[]) => {
    const event = new window.Event('drop', { bubbles: true, cancelable: true })
    Object.defineProperty(event, 'dataTransfer', { value: { files: names.map(name => new File([name], name)) } })
    await act(async () => { dropTarget.dispatchEvent(event) })
  }

  const accepted = Array.from({ length: 8 }, (_, index) => `accepted-${index}.txt`)
  await drop(accepted)
  await waitFor(() => assert.deepEqual(started, accepted.slice(0, 2)))
  assert.deepEqual(started, accepted.slice(0, 2))
  assert.equal(maxActive, 2)

  await drop(['overflow-a.txt', 'overflow-b.txt'])
  assert.match(view.container.textContent || '', /2 files not queued; the upload queue holds 8/)
  for (const name of accepted) assert.match(view.container.textContent || '', new RegExp(name))
  assert.doesNotMatch(view.container.textContent || '', /overflow-a\.txt|overflow-b\.txt/)

  while (started.length < accepted.length) {
    const ready = completions.splice(0, completions.length)
    await act(async () => { ready.forEach(resolve => resolve()) })
    await waitFor(() => assert.ok(active <= 2))
    assert.ok(active <= 2)
  }
  const ready = completions.splice(0, completions.length)
  await act(async () => { ready.forEach(resolve => resolve()) })
  await waitFor(() => assert.deepEqual(started, accepted))
  assert.equal(maxActive, 2)
  assert.deepEqual(started, accepted)
  await view.unmount()
})

test('Stash prunes terminal history so sequential upload batches remain bounded', async () => {
  document.body.replaceChildren()
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    if (!url.pathname.endsWith('/uploads')) return Response.json({ files: [], next_cursor: null })
    const name = decodeURIComponent(new Headers(init?.headers).get('x-labby-stash-filename') || '')
    return Response.json({ file_id: name, uri: `stash://me/files/${name}` }, { status: 201 })
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))
  const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))
  assert.ok(dropTarget)
  const drop = async (prefix: string) => {
    const event = new window.Event('drop', { bubbles: true, cancelable: true })
    Object.defineProperty(event, 'dataTransfer', { value: { files: Array.from({ length: 8 }, (_, index) => new File([prefix], `${prefix}-${index}.txt`)) } })
    await act(async () => { dropTarget.dispatchEvent(event) })
    await waitFor(() => assert.match(view.container.textContent || '', new RegExp(`${prefix}-7\\.txt — complete`)))
  }

  await drop('first')
  assert.equal(view.container.querySelector('[aria-label="Upload queue"]')?.children.length, 8)
  assert.match(view.container.textContent || '', /first-0\.txt — complete/)

  await drop('second')
  const queue = view.container.querySelector('[aria-label="Upload queue"]')
  assert.equal(queue?.children.length, 8)
  assert.doesNotMatch(queue?.textContent || '', /first-/)
  assert.match(queue?.textContent || '', /second-0\.txt — complete/)
  assert.match(queue?.textContent || '', /second-7\.txt — complete/)
  await view.unmount()
})

test('same-name uploads from rapid batches keep independent queue identities', async () => {
  document.body.replaceChildren()
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    if (!url.pathname.endsWith('/uploads')) return Response.json({ files: [], next_cursor: null })
    return new Promise<Response>((_resolve, reject) => init?.signal?.addEventListener('abort', () => reject(new DOMException('canceled', 'AbortError')), { once: true }))
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))
  const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))!
  const drop = () => {
    const event = new window.Event('drop', { bubbles: true, cancelable: true })
    Object.defineProperty(event, 'dataTransfer', { value: { files: [new File(['same'], 'same.txt')] } })
    dropTarget.dispatchEvent(event)
  }
  await act(async () => { drop(); drop() })
  await waitFor(() => assert.equal(view.container.querySelector('[aria-label="Upload queue"]')?.children.length, 2))
  const cancel = [...view.container.querySelectorAll('button')].find(button => /^Cancel$/.test(button.textContent || ''))!
  await act(async () => { cancel.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await waitFor(() => assert.equal((view.container.textContent || '').match(/same\.txt — canceled/g)?.length, 1))
  assert.equal((view.container.textContent || '').match(/same\.txt — uploading/g)?.length, 1)
  await view.unmount()
})

test('unmount aborts every active upload', async () => {
  document.body.replaceChildren()
  const signals: AbortSignal[] = []
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 0, owned_shared_file_count: 0, owned_committed_bytes: 0, owned_reserved_bytes: 0 })
    if (!url.pathname.endsWith('/uploads')) return Response.json({ files: [], next_cursor: null })
    signals.push(init?.signal as AbortSignal)
    return new Promise<Response>(() => {})
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))
  const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))!
  const event = new window.Event('drop', { bubbles: true, cancelable: true })
  Object.defineProperty(event, 'dataTransfer', { value: { files: [new File(['a'], 'a.txt'), new File(['b'], 'b.txt')] } })
  await act(async () => { dropTarget.dispatchEvent(event) })
  await waitFor(() => assert.equal(signals.length, 2))
  await view.unmount()
  assert.equal(signals.every(signal => signal.aborted), true)
})

test('upload refresh waits for the entire active queue to become idle', async () => {
  document.body.replaceChildren()
  let statsCalls = 0
  const completions: Array<() => void> = []
  globalThis.fetch = async (input) => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/stats')) {
      statsCalls += 1
      return Response.json({ owned_file_count: statsCalls - 1, owned_shared_file_count: 0, owned_committed_bytes: statsCalls - 1, owned_reserved_bytes: 0 })
    }
    if (!url.pathname.endsWith('/uploads')) return Response.json({ files: [], next_cursor: null })
    await new Promise<void>(resolve => completions.push(resolve))
    return Response.json({ file_id: `uploaded-${completions.length}`, uri: `stash://me/files/uploaded-${completions.length}` }, { status: 201 })
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /Your Stash is empty/))
  assert.equal(statsCalls, 1)

  const dropTarget = [...view.container.querySelectorAll('button')].find(button => /drop files here/i.test(button.textContent || ''))!
  const event = new window.Event('drop', { bubbles: true, cancelable: true })
  Object.defineProperty(event, 'dataTransfer', { value: { files: [new File(['a'], 'a.txt'), new File(['b'], 'b.txt')] } })
  await act(async () => { dropTarget.dispatchEvent(event) })
  await waitFor(() => assert.equal(completions.length, 2))

  await act(async () => { completions[0]() })
  await waitFor(() => assert.match(view.container.textContent || '', /a\.txt — complete/))
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 75)) })
  assert.equal(statsCalls, 1, 'a slow remaining upload must keep the batch refresh deferred')

  await act(async () => { completions[1]() })
  await waitFor(() => assert.equal(statsCalls, 2))
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 75)) })
  assert.equal(statsCalls, 2, 'an idle batch refreshes stats exactly once')
  await view.unmount()
})

test('download intercepts the link, fetches with owner headers, and never puts an owner id in a URL', async () => {
  document.body.replaceChildren()
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', authority: { ...teamAuthority } })
  const requests: Request[] = []
  globalThis.fetch = async (input, init) => {
    const request = new Request(new URL(String(input), 'http://labby.test'), init)
    requests.push(request)
    if (request.url.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 5, owned_reserved_bytes: 0 })
    if (request.url.endsWith('/content')) return new Response('hello', { status: 200, headers: { 'content-type': 'text/plain' } })
    return Response.json({ files: [file('report')], next_cursor: null })
  }
  const objectUrls: Blob[] = []
  const clicked: HTMLAnchorElement[] = []
  const previousCreate = URL.createObjectURL
  const previousRevoke = URL.revokeObjectURL
  URL.createObjectURL = (blob: Blob) => { objectUrls.push(blob); return 'blob:labby/download' }
  URL.revokeObjectURL = () => {}
  const previousClick = window.HTMLAnchorElement.prototype.click
  window.HTMLAnchorElement.prototype.click = function (this: HTMLAnchorElement) { clicked.push(this) }
  try {
    const view = await renderClient(<StashPage />)
    await waitFor(() => assert.match(view.container.textContent || '', /report\.txt/))
    await act(async () => { view.container.querySelector<HTMLButtonElement>('[aria-label="Actions for report.txt"]')!.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' })) })
    const link = document.querySelector<HTMLAnchorElement>('a[aria-label="Download report.txt"]')
    assert.ok(link)
    assert.equal(link.getAttribute('href'), '/v1/stash/files/report/content')
    assert.equal(link.getAttribute('download'), 'report.txt')
    await act(async () => { link.dispatchEvent(new window.MouseEvent('click', { bubbles: true, cancelable: true })) })
    await waitFor(() => assert.equal(objectUrls.length, 1))
    assert.equal(await objectUrls[0]!.text(), 'hello')
    const download = requests.find(request => request.url.endsWith('/content'))
    assert.ok(download)
    assert.equal(download.headers.get('x-labby-owner-kind'), 'team')
    assert.equal(download.headers.get('x-labby-owner-id'), 'team-1')
    for (const request of requests) {
      assert.equal(new URL(request.url).search, '')
      assert.doesNotMatch(request.url, /team-1|principal-1/)
    }
    assert.equal(clicked.length, 1, 'the blob anchor is clicked exactly once')
    assert.equal(clicked[0]!.getAttribute('download'), 'report.txt')
    assert.equal(clicked[0]!.getAttribute('href'), 'blob:labby/download')
    await waitFor(() => assert.match(view.container.querySelector('[role="status"]')?.textContent || '', /report\.txt download started/))
    await view.unmount()
  } finally {
    URL.createObjectURL = previousCreate
    URL.revokeObjectURL = previousRevoke
    window.HTMLAnchorElement.prototype.click = previousClick
  }
})

test('a failed download is surfaced through the structured error banner', async () => {
  document.body.replaceChildren()
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', authority: { ...teamAuthority } })
  globalThis.fetch = async (input) => {
    const url = String(input)
    if (url.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 5, owned_reserved_bytes: 0 })
    if (url.endsWith('/content')) return Response.json({ kind: 'busy', message: 'try later' }, { status: 429 })
    return Response.json({ files: [file('report')], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  await waitFor(() => assert.match(view.container.textContent || '', /report\.txt/))
  await act(async () => { view.container.querySelector<HTMLButtonElement>('[aria-label="Actions for report.txt"]')!.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' })) })
  const link = document.querySelector<HTMLAnchorElement>('a[aria-label="Download report.txt"]')
  assert.ok(link)
  await act(async () => { link.dispatchEvent(new window.MouseEvent('click', { bubbles: true, cancelable: true })) })
  await waitFor(() => assert.match(view.container.querySelector('[role="alert"]')?.textContent || '', /Stash is busy/))
  await view.unmount()
})

test('installation and unbound project workspaces render an explicit unsupported state instead of the personal stash', async () => {
  for (const activeOwner of [{ kind: 'installation' as const, id: 'installation' }, { kind: 'project' as const, id: 'project-1' }]) {
    document.body.replaceChildren()
    __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', authority: { ...teamAuthority, activeOwner, activeTeamId: undefined, activeProjectId: activeOwner.kind === 'project' ? activeOwner.id : undefined } })
    let fetched = 0
    globalThis.fetch = async () => { fetched += 1; return Response.json({ files: [file('leak')], next_cursor: null }) }
    const view = await renderClient(<StashPage />)
    await waitFor(() => assert.match(view.container.querySelector('[role="alert"]')?.textContent || '', /Stash is not available in this workspace/))
    assert.match(view.container.textContent || '', /Switch to a Personal or Team workspace/)
    assert.doesNotMatch(view.container.textContent || '', /leak\.txt/)
    assert.equal(fetched, 0, `no stash request may be sent for the ${activeOwner.kind} workspace`)
    await view.unmount()
  }
})

test('a picture has a thumbnail and opens in a preview, and who saved it and the quota are shown', async () => {
  document.body.replaceChildren()
  const reads: string[] = []
  const revoked: string[] = []
  const previousCreate = URL.createObjectURL
  const previousRevoke = URL.revokeObjectURL
  let made = 0
  const types: string[] = []
  URL.createObjectURL = (blob: Blob) => { types.push(blob.type); return `blob:labby/${++made}` }
  URL.revokeObjectURL = url => { revoked.push(url) }
  const picture = { ...file('shot'), display_name: 'shot.png', content_type: 'image/png', folder: 'triage-temp', saved_by: 'triage (codex)' }
  const huge = { ...file('huge'), display_name: 'huge.png', content_type: 'image/png', size_bytes: 9 * 1024 * 1024 }
  const drawing = { ...file('drawing'), display_name: 'drawing.svg', content_type: 'image/svg+xml' }
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/content')) { reads.push(url.pathname.split('/').at(-2)!); return new Response('png', { headers: { 'content-type': 'application/octet-stream' } }) }
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 3, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0, quota_used_bytes: 85 * 1024, quota_bytes: 100 * 1024 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [], next_cursor: null })
    return Response.json({ files: [picture, huge, drawing], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  try {
    const row = (name: string) => view.container.querySelector(`article[aria-label="${name}"]`)!
    await waitFor(() => assert.ok(row('shot.png')?.querySelector('.ws-thumb img')))
    assert.deepEqual(reads, ['shot'], 'a very large picture and a drawing keep their icon')
    assert.deepEqual(types, ['image/png'], 'the stored type decides, not the download header')
    assert.match(row('shot.png').textContent || '', /triage-temp · Saved by triage \(codex\)/)
    assert.doesNotMatch(row('huge.png').textContent || '', /Saved by/)
    assert.equal(row('drawing.svg').querySelector('[aria-label^="Preview"]'), null)
    await waitFor(() => assert.match(view.container.querySelector('[data-stash-stat="quota"]')?.textContent || '', /85% of 100 KB used/))
    assert.ok(view.container.querySelector('[data-stash-stat="quota"] .orbit-tone-warn'))
    await act(async () => view.container.querySelector<HTMLElement>('[aria-label="Preview huge.png"]')!.click())
    await waitFor(() => assert.ok(document.querySelector('[role="dialog"] img[alt="huge.png"]')))
    assert.deepEqual(reads, ['shot', 'huge'])
  } finally {
    await view.unmount()
    URL.createObjectURL = previousCreate
    URL.revokeObjectURL = previousRevoke
  }
  assert.deepEqual(revoked.sort(), ['blob:labby/1', 'blob:labby/2'], 'every picture is let go')
})

test('a whole folder is deleted after one confirmation, under the selected owner', async () => {
  document.body.replaceChildren()
  __setBrowserSessionStateForTests({ status: 'authenticated', csrfToken: 'csrf', authority: teamAuthority } as never)
  const deletes: unknown[] = []
  let left = [{ folder: 'triage-temp', file_count: 2 }]
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (init?.method === 'POST') { deletes.push(JSON.parse(String(init.body))); left = []; return Response.json({ deleted: true, deleted_count: 2 }) }
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 2, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: left, next_cursor: null })
    return Response.json({ files: left.length ? [{ ...file('a'), folder: 'triage-temp' }] : [], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  try {
    const button = (label: RegExp, root: ParentNode = view.container) => [...root.querySelectorAll('button')].find(item => label.test(item.textContent || ''))
    await waitFor(() => assert.match(view.container.textContent || '', /triage-temp \(2\)/))
    assert.equal(button(/Delete folder/), undefined, 'nothing to delete until a folder is chosen')
    const select = view.container.querySelector('select')!
    await act(async () => { select.value = 'folder:triage-temp'; select.dispatchEvent(new window.Event('change', { bubbles: true })) })
    await waitFor(() => assert.ok(button(/Delete folder/)))
    await act(async () => button(/Delete folder/)!.click())
    const dialog = document.querySelector('[role="alertdialog"]')!
    assert.match(dialog.textContent || '', /Delete everything in triage-temp\?/)
    assert.match(dialog.textContent || '', /holds 2 files/)
    assert.deepEqual(deletes, [])
    await act(async () => button(/Delete folder/, dialog)!.click())
    await waitFor(() => assert.match(view.container.textContent || '', /2 files deleted from triage-temp\./))
    assert.deepEqual(deletes, [{ action: 'stash.delete', params: { folder: 'triage-temp', owner_kind: 'team', owner_id: 'team-1' } }])
    await waitFor(() => assert.equal(button(/Delete folder/), undefined))
  } finally { await view.unmount() }
})

/** Opens the menu of a row and picks one of its items. */
async function pick(container: HTMLElement, name: string, item: RegExp) {
  await act(async () => { container.querySelector(`[aria-label="Actions for ${name}"]`)!.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event) })
  const found = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(entry => item.test(entry.textContent || ''))
  assert.ok(found, `no menu item ${item}`)
  await act(async () => found.click())
}
const inDialog = (label: RegExp) => [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(item => label.test(item.textContent || ''))

test('a search in contents asks for them and shows the text around the match', async () => {
  document.body.replaceChildren()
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
  } finally { await view.unmount() }
})

test('older copies are listed for an owned file, and one is restored with the dialog left open', async () => {
  document.body.replaceChildren()
  __setBrowserSessionStateForTests({ status: 'authenticated', csrfToken: 'csrf', authority: teamAuthority } as never)
  const actions: Array<{ action: string; params: Record<string, unknown> }> = []
  const newest = { version: 3, size_bytes: 1, content_type: 'text/plain', created_at: 300 }
  let versions = [newest, { version: 2, size_bytes: 2048, content_type: 'text/plain', created_at: 200, saved_by: 'triage' }, { version: 1, size_bytes: 10, content_type: 'text/markdown', created_at: 100 }]
  let current = { ...file('plan'), content_type: 'text/plain', version_count: 2 }
  let failing = true
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://labby.test')
    if (init?.method === 'POST') {
      const body = JSON.parse(String(init.body))
      actions.push(body)
      if (body.action === 'stash.versions') {
        if (failing) { failing = false; return Response.json({ kind: 'busy', message: 'later' }, { status: 429 }) }
        return Response.json(versions)
      }
      versions = [{ version: 4, size_bytes: 10, content_type: 'text/markdown', created_at: 400 }, newest, versions[1]!]
      current = { ...current, size_bytes: 10, content_type: 'text/markdown', updated_at: 400 }
      return Response.json(current)
    }
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 1, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [], next_cursor: null })
    return Response.json({ files: [current, file('plain')], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.match(view.container.querySelector('article[aria-label="plan.txt"]')?.textContent || '', /2 older copies/))
    assert.doesNotMatch(view.container.querySelector('article[aria-label="plain.txt"]')?.textContent || '', /older/)
    await pick(view.container, 'plan.txt', /Older copies \(2\)/)
    const dialog = () => document.querySelector('[role="dialog"]')?.textContent || ''
    await waitFor(() => assert.match(dialog(), /Stash is busy/))
    await act(async () => inDialog(/Try again/)!.click())
    const rows = () => [...document.querySelectorAll('[role="dialog"] li')].map(row => row.textContent || '')
    await waitFor(() => assert.equal(rows().length, 2))
    assert.match(rows()[0]!, /2\.0 KB · Saved by triage/)
    assert.doesNotMatch(rows()[0]!, /text\/plain/)
    assert.match(rows()[1]!, /10 B · text\/markdown/)
    await act(async () => [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] li button')][1]!.click())
    await waitFor(() => assert.match(rows()[0] || '', /1 B · text\/plain/))
    assert.match(document.querySelector('[role="dialog"] [role="status"]')?.textContent || '', /plan\.txt is back to the copy from/)
    assert.match(view.container.querySelector('[role="status"]')?.textContent || '', /plan\.txt is back to the copy from/)
    assert.deepEqual(actions.find(({ action }) => action === 'stash.restore_version'), { action: 'stash.restore_version', params: { file_id: 'plan', version: 1, owner_kind: 'team', owner_id: 'team-1' } })
    await waitFor(() => assert.match(view.container.querySelector('article[aria-label="plan.txt"]')?.textContent || '', /10 B/))
  } finally { await view.unmount() }
})

test('two pictures are compared side by side, can be swapped, and are both let go', async () => {
  document.body.replaceChildren()
  const live = new Set<string>()
  const { createObjectURL, revokeObjectURL } = URL
  let made = 0
  URL.createObjectURL = () => { const url = `blob:labby/${++made}`; live.add(url); return url }
  URL.revokeObjectURL = url => { live.delete(url) }
  // Over what a thumbnail reads, so that only the comparison loads them.
  const picture = (id: string) => ({ ...file(id), display_name: `${id}.png`, content_type: 'image/png', size_bytes: 9 * 1024 * 1024 })
  globalThis.fetch = async input => {
    const url = new URL(String(input), 'http://labby.test')
    if (url.pathname.endsWith('/content')) return new Response('png')
    if (url.pathname.endsWith('/stats')) return Response.json({ owned_file_count: 3, owned_shared_file_count: 0, owned_committed_bytes: 1, owned_reserved_bytes: 0 })
    if (url.pathname.endsWith('/folders')) return Response.json({ folders: [], next_cursor: null })
    return Response.json({ files: [picture('old'), picture('new'), file('notes')], next_cursor: null })
  }
  const view = await renderClient(<StashPage />)
  try {
    await waitFor(() => assert.ok(view.container.querySelector('article[aria-label="old.png"]')))
    await pick(view.container, 'old.png', /Compare with/)
    const choices = () => [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Pictures to compare with"] button')]
    await waitFor(() => assert.equal(choices().length, 1, 'only the other picture'))
    await act(async () => choices()[0]!.click())
    const sides = () => [...document.querySelectorAll('[role="dialog"] figure')].map(side => [side.getAttribute('aria-label'), side.querySelector('img')?.getAttribute('alt')])
    await waitFor(() => assert.deepEqual(sides(), [['Before', 'old.png'], ['After', 'new.png']]))
    assert.equal(live.size, 2)
    const shown = document.querySelector('[role="dialog"] figure img') as HTMLImageElement
    Object.defineProperty(shown, 'naturalWidth', { configurable: true, value: 640 })
    Object.defineProperty(shown, 'naturalHeight', { configurable: true, value: 480 })
    await act(async () => { shown.dispatchEvent(new window.Event('load') as unknown as Event) })
    assert.match(document.querySelector('[role="dialog"] figure')?.textContent || '', /old\.png · 9\.0 MB · 640 × 480 px/)
    await act(async () => inDialog(/Swap/)!.click())
    assert.deepEqual(sides(), [['Before', 'new.png'], ['After', 'old.png']])
    assert.equal(made, 2, 'a swap loads nothing again')
    await act(async () => inDialog(/^Close$/)!.click())
    await waitFor(() => assert.equal(document.querySelector('[role="dialog"]'), null))
    assert.equal(live.size, 0)
  } finally {
    await view.unmount()
    Object.assign(URL, { createObjectURL, revokeObjectURL })
  }
})
