import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import React from 'react'
import { act } from 'react'

import { installTestDom, renderClient } from '@/lib/testing/dom-test-utils'

// `SidebarProvider` and `SnippetsPageContent` are imported dynamically inside
// each test, after `installTestDom()` — not statically here. Both transitively
// pull in @radix-ui/react-use-layout-effect, which decides once at *module
// evaluation time* (`globalThis?.document ? React.useLayoutEffect : () => {}`)
// whether Radix's Portal-based components (Dialog, AlertDialog, ...) can ever
// mount. ES module imports are hoisted and evaluated before any code in this
// file's body runs, so a static top-level import here would permanently wire
// every Radix layout effect to a no-op in this test file's process — Portal's
// own `mounted` state would never flip, so it would render `null` forever and
// no dialog would ever appear in the DOM, regardless of `open` state. A
// dynamic `await import(...)` after `installTestDom()` makes `document` exist
// before Radix's module graph is ever evaluated. See bead lab-l9gpj.

async function waitFor(assertion: () => void) {
  const deadline = Date.now() + 2_000
  let lastError: unknown
  while (Date.now() < deadline) {
    try {
      assertion()
      return
    } catch (error) {
      lastError = error
      await new Promise((resolve) => setTimeout(resolve, 20))
    }
  }
  throw lastError
}

test('snippets page renders fetched snippets and typed inputs', async () => {
  installTestDom()
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  // Removal reports through a sonner toast, which portals to document.body —
  // the same place these tests already look for the confirmation dialog.
  const { Toaster } = await import('@/components/ui/sonner')
  const requests: Array<{ action?: string; params?: Record<string, unknown> }> = []
  globalThis.fetch = (async (_input, init) => {
    const payload = JSON.parse(String(init?.body ?? '{}')) as { action?: string; params?: Record<string, unknown> }
    requests.push(payload)
    if (payload.action === 'snippets.list') {
      return new Response(JSON.stringify({
        snippets: [
          {
            name: 'homelab-readonly-pulse',
            description: 'Read-only homelab pulse',
            tags: ['homelab'],
            inputs: {
              host: {
                ty: 'string',
                required: false,
                default: 'node-a',
                description: 'Host alias',
              },
            },
            source: 'builtin',
            path: '/docs/snippets/homelab-readonly-pulse.md',
            shadowed: false,
          },
        ],
      }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    if (payload.action === 'snippets.get') {
      return new Response(JSON.stringify({
        name: 'homelab-readonly-pulse',
        description: 'Read-only homelab pulse',
        tags: ['homelab'],
        inputs: {
          host: {
            ty: 'string',
            required: false,
            default: 'node-a',
            description: 'Host alias',
          },
        },
        source: 'builtin',
        path: '/docs/snippets/homelab-readonly-pulse.md',
        shadowed: false,
        body: [
          '---',
          'name: homelab-readonly-pulse',
          'description: Read-only homelab pulse',
          '---',
          '',
          '# Homelab Pulse',
          '',
          'Use **read-only** checks before changing anything.',
          '',
          '<script>alert("nope")</script>',
          '![tracking pixel](https://example.com/pixel.png)',
          '[bad link](javascript:alert("nope"))',
          '[data link](data:text/html,unsafe)',
          '[vbscript link](vbscript:msgbox("unsafe"))',
          '',
          '```js',
          'async () => ({ ok: true })',
          '```',
        ].join('\n'),
      }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    if (payload.action === 'snippets.test') {
      return new Response(JSON.stringify({ name: 'homelab-readonly-pulse', passed: false }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    return new Response(JSON.stringify({ valid: true, name: 'homelab-readonly-pulse', mode: 'existing' }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }) as typeof fetch

  const view = await renderClient(
    <SidebarProvider>
      <SnippetsPageContent />
      <Toaster />
    </SidebarProvider>,
  )

  await waitFor(() => assert.match(view.container.textContent ?? '', /homelab-readonly-pulse/))
  assert.match(view.container.textContent ?? '', /Host alias/)

  // The mock renders the declared default as the input's placeholder, and the
  // typed value feeds test/exec params.
  const hostInput = view.container.querySelector<HTMLInputElement>('input[aria-label="host"]')
  assert.ok(hostInput, 'expected an input for the `host` snippet input')
  assert.equal(hostInput.getAttribute('placeholder'), 'node-a')

  // Orbit table: the prototype's five columns. Run columns come from recent
  // receipts; a snippet with no receipt in the window is dashed out.
  const bodyText = view.container.textContent ?? ''
  for (const column of ['Snippet', 'Calls', 'Runs', 'Last run', 'Status']) {
    assert.match(bodyText, new RegExp(column), `expected a ${column} column header`)
  }
  assert.match(bodyText, /1 of 1 snippets/)
  assert.equal(
    view.container.querySelectorAll('[title^="Runs — "]').length,
    1,
    'expected the runs column to render a missing-value cell',
  )

  await waitFor(() => {
    const headings = Array.from(view.container.querySelectorAll('h1')).map((node) => node.textContent)
    assert.ok(headings.includes('Homelab Pulse'))
  })
  assert.deepEqual(requests.filter((request) => request.action !== 'snippets.history').slice(0, 2).map((request) => request.action), ['snippets.list', 'snippets.get'])
  assert.deepEqual(requests.find((request) => request.action === 'snippets.get')?.params, { name: 'homelab-readonly-pulse' })
  assert.ok(view.container.querySelector('script') === null)
  assert.ok(view.container.querySelector('img') === null)
  for (const link of view.container.querySelectorAll('a')) {
    const href = link.getAttribute('href') ?? ''
    const scheme = href.match(/^([a-z][a-z0-9+.-]*):/i)?.[1]?.toLowerCase()
    assert.ok(!scheme || ['http', 'https', 'mailto'].includes(scheme), `unsafe link: ${href}`)
  }

  const testButton = Array.from(view.container.querySelectorAll('button')).find(
    (button) => button.textContent?.trim() === 'Test live',
  )
  assert.ok(testButton, 'expected explicitly labeled live-test button')
  await act(async () => {
    testButton.dispatchEvent(new MouseEvent('click', { bubbles: true }))
  })
  await waitFor(() => assert.match(view.container.textContent ?? '', /Test failed/))
  assert.equal(requests.find((request) => request.action === 'snippets.test')?.params?.live, true)
  const offline = Array.from(view.container.querySelectorAll('button')).find((button) => button.textContent?.trim() === 'Test offline')
  assert.ok(offline)
  await act(async () => offline.dispatchEvent(new MouseEvent('click', { bubbles: true })))
  await waitFor(() => assert.equal(requests.filter((request) => request.action === 'snippets.test').length, 2))
  const offlineParams = requests.filter((request) => request.action === 'snippets.test')[1].params
  assert.equal(offlineParams?.live, undefined)
  assert.equal(offlineParams?.fixture, undefined)


  await view.unmount()
})

test('snippets table filters by tag pill and search, and dashes out absent metrics', async () => {
  installTestDom()
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  // Removal reports through a sonner toast, which portals to document.body —
  // the same place these tests already look for the confirmation dialog.
  const { Toaster } = await import('@/components/ui/sonner')
  globalThis.fetch = (async (_input, init) => {
    const payload = JSON.parse(String(init?.body ?? '{}')) as { action?: string }
    if (payload.action === 'snippets.list') {
      return new Response(JSON.stringify({
        snippets: [
          {
            name: 'alpha-pulse',
            description: 'Alpha check',
            tags: ['homelab'],
            source: 'builtin',
            path: '/docs/snippets/alpha-pulse.md',
            shadowed: false,
          },
          {
            name: 'beta-sweep',
            description: 'Beta sweep',
            tags: ['research'],
            source: 'user',
            path: '/home/u/.labby/snippets/beta-sweep.md',
            shadowed: false,
          },
        ],
      }), { status: 200, headers: { 'content-type': 'application/json' } })
    }
    return new Response(JSON.stringify({
      name: 'alpha-pulse',
      description: 'Alpha check',
      tags: ['homelab'],
      source: 'builtin',
      path: '/docs/snippets/alpha-pulse.md',
      shadowed: false,
      body: '---\nname: alpha-pulse\n---\n\n```js\nasync () => await callTool("dozzle::list_containers", {})\n```',
    }), { status: 200, headers: { 'content-type': 'application/json' } })
  }) as typeof fetch

  const view = await renderClient(
    <SidebarProvider>
      <SnippetsPageContent />
      <Toaster />
    </SidebarProvider>,
  )

  await waitFor(() => assert.match(view.container.textContent ?? '', /2 of 2 snippets/))
  assert.match(view.container.textContent ?? '', /beta-sweep/)

  // The selected snippet's resolved body is the only place upstream tools are
  // recoverable — the list payload has no servers field.
  await waitFor(() => assert.match(view.container.textContent ?? '', /dozzle::list_containers/))

  const researchPill = Array.from(view.container.querySelectorAll('button')).find(
    (button) => button.textContent?.trim() === 'research',
  )
  assert.ok(researchPill, 'expected a research tag pill')
  await act(async () => {
    researchPill.dispatchEvent(new MouseEvent('click', { bubbles: true }))
  })
  await waitFor(() => assert.match(view.container.textContent ?? '', /1 of 2 snippets/))
  assert.doesNotMatch(view.container.textContent ?? '', /alpha-pulse/)

  await act(async () => {
    researchPill.dispatchEvent(new MouseEvent('click', { bubbles: true }))
  })
  await waitFor(() => assert.match(view.container.textContent ?? '', /2 of 2 snippets/))

  const search = view.container.querySelector<HTMLInputElement>('input[aria-label="Filter snippets"]')
  assert.ok(search, 'expected a search input')
  assert.equal(search.getAttribute('placeholder'), 'Filter snippets')

  await view.unmount()
})

test('new snippet opens a guided intent-first builder with progressive disclosure', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'NodeFilter', { value: window.NodeFilter, configurable: true })
  Object.defineProperty(globalThis, 'HTMLInputElement', { value: window.HTMLInputElement, configurable: true })
  Object.defineProperty(globalThis, 'HTMLTextAreaElement', { value: window.HTMLTextAreaElement, configurable: true })
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  globalThis.fetch = (async (_input, init) => {
    const payload = JSON.parse(String(init?.body ?? '{}')) as { action?: string }
    return new Response(JSON.stringify(payload.action === 'snippets.list' ? { snippets: [] } : {}), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }) as typeof fetch

  const view = await renderClient(<SidebarProvider><SnippetsPageContent /></SidebarProvider>)
  try {
    const newSnippet = Array.from(view.container.querySelectorAll('button')).find(
      (candidate) => candidate.getAttribute('aria-label') === 'New snippet',
    )
    assert.ok(newSnippet)
    await act(async () => newSnippet.dispatchEvent(new MouseEvent('click', { bubbles: true })))
    await waitFor(() => assert.match(document.body.textContent ?? '', /Build a snippet/))
    assert.match(document.body.textContent ?? '', /Inspect one system/)
    assert.match(document.body.textContent ?? '', /Gather in parallel/)
    assert.doesNotMatch(document.body.textContent ?? '', /Selected tools/)

    const next = Array.from(document.body.querySelectorAll('button')).find(
      (candidate) => candidate.textContent?.includes('Use this pattern'),
    )
    assert.ok(next)
    await act(async () => next.dispatchEvent(new MouseEvent('click', { bubbles: true })))
    await waitFor(() => assert.match(document.body.textContent ?? '', /Selected tools/))
    assert.match(document.body.textContent ?? '', /Search the current authorized catalog/)
  } finally {
    await view.unmount()
  }
})

test('user snippets can be validated and overwritten from the editor', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'NodeFilter', { value: window.NodeFilter, configurable: true })
  Object.defineProperty(globalThis, 'HTMLInputElement', { value: window.HTMLInputElement, configurable: true })
  Object.defineProperty(globalThis, 'HTMLTextAreaElement', { value: window.HTMLTextAreaElement, configurable: true })
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  const requests: Array<{ action?: string; params?: Record<string, unknown> }> = []
  const snippet = {
    name: 'beta-sweep',
    description: 'Beta sweep',
    tags: ['research'],
    source: 'user',
    path: '/home/u/.labby/snippets/beta-sweep.md',
    shadowed: false,
    content_digest: 'snapshot-digest',
  }
  globalThis.fetch = (async (_input, init) => {
    const payload = JSON.parse(String(init?.body ?? '{}')) as { action?: string; params?: Record<string, unknown> }
    requests.push(payload)
    if (payload.action === 'snippets.list') {
      return new Response(JSON.stringify({ snippets: [snippet] }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    if (payload.action === 'snippets.get') {
      return new Response(JSON.stringify({
        ...snippet,
        body: 'async () => ({ ok: true })',
      }), { status: 200, headers: { 'content-type': 'application/json' } })
    }
    if (payload.action === 'snippets.validate') {
      return new Response(JSON.stringify({ valid: true, name: snippet.name, mode: 'body' }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    return new Response(JSON.stringify(snippet), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }) as typeof fetch

  const view = await renderClient(
    <SidebarProvider>
      <SnippetsPageContent />
    </SidebarProvider>,
  )
  try {
    await waitFor(() =>
      assert.ok(
        Array.from(view.container.querySelectorAll('button')).some(
          (candidate) => candidate.textContent?.trim() === 'Edit',
        ),
      ),
    )
    const editButton = Array.from(view.container.querySelectorAll('button')).find(
      (candidate) => candidate.textContent?.trim() === 'Edit',
    )
    assert.ok(editButton)
    await act(async () => {
      editButton.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await waitFor(() => assert.match(document.body.textContent ?? '', /Edit beta-sweep/))

    const body = document.body.querySelector<HTMLTextAreaElement>('#snippet-edit-body')
    assert.ok(body)
    assert.equal(body.value, 'async () => ({ ok: true })')
    const save = Array.from(document.body.querySelectorAll('button')).find(
      (candidate) => candidate.textContent?.trim() === 'Validate and save',
    )
    assert.ok(save)
    await act(async () => {
      save.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })

    await waitFor(() =>
      assert.ok(requests.some((request) => request.action === 'snippets.create')),
    )
    const validateIndex = requests.findIndex((request) => request.action === 'snippets.validate')
    const createIndex = requests.findIndex((request) => request.action === 'snippets.create')
    assert.ok(validateIndex >= 0 && createIndex > validateIndex, 'draft must validate before overwrite')
    assert.deepEqual(requests[createIndex]?.params, {
      name: 'beta-sweep',
      body: 'async () => ({ ok: true })',
      description: 'Beta sweep',
      force: true,
      expected_digest: 'snapshot-digest',
    })
  } finally {
    await view.unmount()
  }
})

// bead lab-l9gpj
test('user snippets can be removed after confirmation; built-ins offer no Remove button', async () => {
  installTestDom()
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  // Removal reports through a sonner toast, which portals to document.body —
  // the same place these tests already look for the confirmation dialog.
  const { Toaster } = await import('@/components/ui/sonner')
  const requests: Array<{ action?: string; params?: Record<string, unknown> }> = []
  globalThis.fetch = (async (_input, init) => {
    const payload = JSON.parse(String(init?.body ?? '{}')) as { action?: string; params?: Record<string, unknown> }
    requests.push(payload)
    if (payload.action === 'snippets.list') {
      return new Response(JSON.stringify({
        snippets: [
          {
            name: 'alpha-pulse',
            description: 'Alpha check',
            tags: ['homelab'],
            source: 'builtin',
            path: '/docs/snippets/alpha-pulse.md',
            shadowed: false,
          },
          {
            name: 'beta-sweep',
            description: 'Beta sweep',
            tags: ['research'],
            source: 'user',
            path: '/home/u/.labby/snippets/beta-sweep.md',
            shadowed: false,
          },
        ],
      }), { status: 200, headers: { 'content-type': 'application/json' } })
    }
    if (payload.action === 'snippets.remove') {
      return new Response(JSON.stringify({ name: payload.params?.name, removed: true }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    return new Response(JSON.stringify({
      name: 'alpha-pulse',
      description: 'Alpha check',
      tags: ['homelab'],
      source: 'builtin',
      path: '/docs/snippets/alpha-pulse.md',
      shadowed: false,
      body: '---\nname: alpha-pulse\n---\n\n```js\nasync () => ({ ok: true })\n```',
    }), { status: 200, headers: { 'content-type': 'application/json' } })
  }) as typeof fetch

  const view = await renderClient(
    <SidebarProvider>
      <SnippetsPageContent />
      <Toaster />
    </SidebarProvider>,
  )

  await waitFor(() => assert.match(view.container.textContent ?? '', /2 of 2 snippets/))

  // alpha-pulse (builtin) is selected by default and offers no Remove button.
  assert.equal(
    Array.from(view.container.querySelectorAll('button')).some((button) => button.textContent?.trim() === 'Remove'),
    false,
    'built-in snippets must not offer a Remove button',
  )

  const betaRow = Array.from(view.container.querySelectorAll('.orbit-tr button[aria-pressed]')).find((row) =>
    row.textContent?.includes('beta-sweep'),
  )
  assert.ok(betaRow, 'expected a beta-sweep row to select it')
  await act(async () => {
    betaRow.dispatchEvent(new MouseEvent('click', { bubbles: true }))
  })

  await waitFor(() =>
    assert.ok(
      Array.from(view.container.querySelectorAll('button')).some(
        (candidate) => candidate.textContent?.trim() === 'Remove',
      ),
      'expected a Remove button for the user-sourced snippet',
    ),
  )
  const removeButton = Array.from(view.container.querySelectorAll('button')).find(
    (candidate) => candidate.textContent?.trim() === 'Remove',
  )
  assert.ok(removeButton)
  await act(async () => {
    removeButton.dispatchEvent(new MouseEvent('click', { bubbles: true }))
  })

  await waitFor(() => assert.match(document.body.textContent ?? '', /Remove snippet\?/))
  assert.match(document.body.textContent ?? '', /beta-sweep/)

  const confirmButton = Array.from(document.body.querySelectorAll('button')).find(
    (button) => button.textContent?.trim() === 'Remove snippet',
  )
  assert.ok(confirmButton, 'expected a confirm button in the dialog')
  await act(async () => {
    confirmButton.dispatchEvent(new MouseEvent('click', { bubbles: true }))
  })

  await waitFor(() =>
    assert.ok(
      requests.some((request) => request.action === 'snippets.remove' && request.params?.name === 'beta-sweep'),
      'expected a snippets.remove request for beta-sweep',
    ),
  )
  await waitFor(() => assert.doesNotMatch(document.body.textContent ?? '', /Remove snippet\?/))

  await view.unmount()
})

test('a failed snippet removal closes the dialog so the error is actually visible', async () => {
  // The error panel renders inside the snippet detail row, underneath this
  // dialog's modal overlay. Leaving the dialog open on failure hid the error
  // completely — the operator saw the button settle and nothing else change.
  installTestDom()
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  // Removal reports through a sonner toast, which portals to document.body —
  // the same place these tests already look for the confirmation dialog.
  const { Toaster } = await import('@/components/ui/sonner')
  globalThis.fetch = (async (_input, init) => {
    const payload = JSON.parse(String(init?.body ?? '{}')) as { action?: string }
    if (payload.action === 'snippets.list') {
      return new Response(JSON.stringify({
        snippets: [
          {
            name: 'beta-sweep',
            description: 'Beta sweep',
            tags: ['research'],
            source: 'user',
            path: '/home/u/.labby/snippets/beta-sweep.md',
            shadowed: false,
          },
        ],
      }), { status: 200, headers: { 'content-type': 'application/json' } })
    }
    if (payload.action === 'snippets.remove') {
      return new Response(
        JSON.stringify({ kind: 'invalid_param', message: 'snippet `beta-sweep` is built in' }),
        { status: 400, headers: { 'content-type': 'application/json' } },
      )
    }
    return new Response(JSON.stringify({
      name: 'beta-sweep',
      description: 'Beta sweep',
      tags: ['research'],
      source: 'user',
      path: '/home/u/.labby/snippets/beta-sweep.md',
      shadowed: false,
      body: '---\nname: beta-sweep\n---\n\n```js\nasync () => ({ ok: true })\n```',
    }), { status: 200, headers: { 'content-type': 'application/json' } })
  }) as typeof fetch

  const view = await renderClient(
    <SidebarProvider>
      <SnippetsPageContent />
      <Toaster />
    </SidebarProvider>,
  )
  try {
    await waitFor(() => assert.match(view.container.textContent ?? '', /beta-sweep/))

    const removeButton = await (async () => {
      await waitFor(() =>
        assert.ok(
          Array.from(view.container.querySelectorAll('button')).some(
            (candidate) => candidate.textContent?.trim() === 'Remove',
          ),
        ),
      )
      return Array.from(view.container.querySelectorAll('button')).find(
        (candidate) => candidate.textContent?.trim() === 'Remove',
      )
    })()
    assert.ok(removeButton)
    await act(async () => {
      removeButton.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })

    await waitFor(() => assert.match(document.body.textContent ?? '', /Remove snippet\?/))
    const confirmButton = Array.from(document.body.querySelectorAll('button')).find(
      (button) => button.textContent?.trim() === 'Remove snippet',
    )
    assert.ok(confirmButton)
    await act(async () => {
      confirmButton.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })

    // The dialog must close, and the failure must be reported rather than
    // silently swallowed or shown as a success.
    await waitFor(() => assert.doesNotMatch(document.body.textContent ?? '', /Remove snippet\?/))
    await waitFor(() => assert.match(document.body.textContent ?? '', /Remove failed/))
    assert.doesNotMatch(document.body.textContent ?? '', /Removed beta-sweep/)
  } finally {
    await view.unmount()
  }
})

test('removing the last snippet still reports the success somewhere visible', async () => {
  installTestDom()
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  // Removal reports through a sonner toast, which portals to document.body —
  // the same place these tests already look for the confirmation dialog.
  const { Toaster } = await import('@/components/ui/sonner')

  // Removal destroys its own subject. Reporting through `actionState` — which
  // renders inside the *selected* snippet's detail row — meant the confirmation
  // landed under an unrelated snippet, or, when the removed one was the last,
  // nowhere at all: `reload` sets `selectedKey` to null, so no row exists to
  // host it and the operator saw the row vanish with no confirmation.
  let listed = false
  globalThis.fetch = (async (_input, init) => {
    const payload = JSON.parse(String(init?.body ?? '{}')) as { action?: string }
    if (payload.action === 'snippets.list') {
      const snippets = listed
        ? []
        : [{
            name: 'only-one',
            description: 'The only snippet',
            tags: [],
            source: 'user',
            path: '/home/u/.labby/snippets/only-one.md',
            shadowed: false,
          }]
      listed = true
      return new Response(JSON.stringify({ snippets }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    if (payload.action === 'snippets.remove') {
      return new Response(JSON.stringify({ removed: true }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    return new Response(JSON.stringify({
      name: 'only-one',
      description: 'The only snippet',
      tags: [],
      source: 'user',
      path: '/home/u/.labby/snippets/only-one.md',
      shadowed: false,
      body: '---\nname: only-one\n---\n\n```js\nasync () => ({ ok: true })\n```',
    }), { status: 200, headers: { 'content-type': 'application/json' } })
  }) as typeof fetch

  const view = await renderClient(
    <SidebarProvider>
      <SnippetsPageContent />
      <Toaster />
    </SidebarProvider>,
  )
  try {
    await waitFor(() => assert.match(view.container.textContent ?? '', /only-one/))
    await waitFor(() =>
      assert.ok(
        Array.from(view.container.querySelectorAll('button')).some(
          (candidate) => candidate.textContent?.trim() === 'Remove',
        ),
      ),
    )
    const removeButton = Array.from(view.container.querySelectorAll('button')).find(
      (candidate) => candidate.textContent?.trim() === 'Remove',
    )
    assert.ok(removeButton)
    await act(async () => {
      removeButton.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })

    await waitFor(() => assert.match(document.body.textContent ?? '', /Remove snippet\?/))
    const confirmButton = Array.from(document.body.querySelectorAll('button')).find(
      (button) => button.textContent?.trim() === 'Remove snippet',
    )
    assert.ok(confirmButton)
    await act(async () => {
      confirmButton.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })

    await waitFor(() => assert.doesNotMatch(document.body.textContent ?? '', /Remove snippet\?/))
    // The list is now empty — there is no detail row left to host a message,
    // so this can only pass because the toast lives outside the page content.
    await waitFor(() => assert.match(document.body.textContent ?? '', /Removed only-one/))
  } finally {
    await view.unmount()
  }
})

test('effective snippet rows hide shadowed builtins and surface invalid-file diagnostics', async () => {
  installTestDom()
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  const user = { name: 'shared', description: 'Effective user override', source: 'user', path: '/user/shared.md', shadowed: false, tags: [] }
  globalThis.fetch = (async (_input, init) => {
    const payload = JSON.parse(String(init?.body ?? '{}'))
    return new Response(JSON.stringify(payload.action === 'snippets.list' ? {
      snippets: [{ ...user, source: 'builtin', path: '/builtin/shared.md', shadowed: true }, user, { ...user, name: 'invalid', source: 'builtin', path: '/builtin/invalid.md', shadowed: true }],
      diagnostics_omitted: 7,
      diagnostics: [{ name: 'invalid', path: '/user/invalid.md', source: 'user', message: 'Invalid syntax' }],
    } : { ...user, body: 'async () => ({ ok: true })' }), { headers: { 'content-type': 'application/json' } })
  }) as typeof fetch
  const view = await renderClient(<SidebarProvider><SnippetsPageContent /></SidebarProvider>)
  try {
    await waitFor(() => assert.match(view.container.textContent ?? '', /1 of 1 snippets/))
    assert.match(view.container.textContent ?? '', /overrides built-in/)
    assert.match(view.container.textContent ?? '', /7 additional diagnostics omitted/)
    assert.match(view.container.textContent ?? '', /\/user\/invalid.md: Invalid syntax/)
    assert.doesNotMatch(view.container.textContent ?? '', /\/builtin\/shared.md/)
  } finally { await view.unmount() }
})

test('fanout builder maps each tool independently and preserves batch statuses', async () => {
  const window = installTestDom()
  for (const name of ['NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement'] as const) Object.defineProperty(globalThis, name, { value: window[name], configurable: true })
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  globalThis.fetch = (async (url, init) => { const body=JSON.parse(String(init?.body??'{}'));const tool=String(body.query??'first::search');return new Response(JSON.stringify(String(url).includes('/tools/search')?{results:[{path:tool.replace('::','.'),id:tool,kind:'tool',namespace:tool.split('::')[0],name:tool.split('::')[1],description:'A tool',signature:'()',tags:[],score:1}],total:1,truncated:false}:String(url).includes('/tools/describe')?{path:body.target.replace('::','.'),id:body.target,namespace:'tool',name:'run',description:'Tool',helper:'tool.run',signature:'()',tags:[]}:{snippets:[]}),{headers:{'content-type':'application/json'}}) }) as typeof fetch
  const view = await renderClient(<SidebarProvider><SnippetsPageContent /></SidebarProvider>)
  const click = async (text: string) => {
    const button = Array.from(document.body.querySelectorAll('button')).find((entry) => entry.textContent?.includes(text))
    assert.ok(button, text)
    await act(async () => button.dispatchEvent(new MouseEvent('click', { bubbles: true })))
  }
  const type = async (selector: string, value: string) => {
    const field = document.body.querySelector<HTMLInputElement | HTMLTextAreaElement>(selector)
    assert.ok(field, selector)
    const prototype = field.tagName === 'INPUT' ? window.HTMLInputElement.prototype : window.HTMLTextAreaElement.prototype
    await act(async () => {
      Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(field, value)
      // React's event module retains the first test window; invoke the current
      // controlled-field handler to avoid cross-window constructor mismatches.
      const propsKey = Object.keys(field).find((key) => key.startsWith('__reactProps$'))!
      const props = (field as unknown as Record<string, { onChange: (event: { target: { value: string } }) => void }>)[propsKey]
      props.onChange({ target: { value } })
    })
  }
  try {
    const add = view.container.querySelector('button[aria-label="New snippet"]')!
    await act(async () => add.dispatchEvent(new MouseEvent('click', { bubbles: true })))
    await click('Gather in parallel')
    await click('Use this pattern')
    await type('#snippet-name', 'fanout-check')
    await type('#workflow-tool-search','first::search')
    await waitFor(()=>assert.match(document.body.textContent??'',/Add first::search/))
    await click('Add first::search')
    await type('#workflow-tool-search','second::status')
    await waitFor(()=>assert.match(document.body.textContent??'',/Add second::status/))
    await click('Add second::status')
    await type('#snippet-inputs', '{"bad key":"hello"}')
    await click('Build draft')
    assert.match(document.body.textContent ?? '', /Input name "bad key" must contain/)
    await type('#snippet-inputs', '{"query":"hello"}')
    await type('#tool-mapping-0', '{')
    await click('Build draft')
    assert.match(document.body.textContent ?? '', /JSON/)
    await type('#tool-mapping-0', '{"q":"$input.missing"}')
    await click('Build draft')
    assert.match(document.body.textContent ?? '', /Unknown snippet input missing/)
    await type('#tool-mapping-0', '{"q":"$input.toString"}')
    await click('Build draft')
    assert.match(document.body.textContent ?? '', /Unknown snippet input toString/)
    await type('#tool-mapping-0', '{"q":"$input.query"}')
    await type('#tool-mapping-1', '{"verbose":true,"__proto__":{"polluted":true}}')
    await click('Build draft')
    assert.match(document.body.textContent??'',/Unsafe mapping key/)
    await type('#tool-mapping-1','{"verbose":true}')
    await click('Build draft')
    const draft = document.body.textContent ?? ''
    assert.match(draft, /inputs:\s+query:/)
    assert.doesNotMatch(draft, /"query":\s+type:/)
    assert.match(draft, /await codemode.batch/)
    assert.match(draft, /first::search/)
    assert.match(draft, /second::status/)
    assert.doesNotMatch(draft, /Promise.all/)
    const body = Array.from(document.body.querySelectorAll('pre')).find(item=>item.textContent?.includes('```js'))!.textContent!
    const code = body.match(/```js\n([\s\S]*?)\n```/)![1]
    const calls: Array<{ tool: string; params: Record<string, unknown> }> = []
    const execute = new Function('input', 'callTool', 'codemode', `return (${code})`)(
      {query:'hello'},
      async (tool: string, params: Record<string, unknown>) => { calls.push({ tool, params }); return { ok: true } },
      { batch: async (jobs: Array<() => Promise<unknown>>) => { const ok=[];for(let i=0;i<jobs.length;i++)ok.push({i,value:await jobs[i]()});return {all_ok:true,ok,failed:[]} } },
    )
    await execute({ query: 'hello' })
    const statusParams = calls[1].params
    assert.equal(Object.getPrototypeOf(statusParams), Object.prototype)
    assert.deepEqual(statusParams,{verbose:true})
  } finally { await view.unmount() }
})

test('guided edits preserve required nullable typed contracts and optimistic digest without sample secrets',async()=>{
 const window=installTestDom();for(const name of ['NodeFilter','HTMLInputElement','HTMLTextAreaElement'] as const)Object.defineProperty(globalThis,name,{value:window[name],configurable:true})
 const {SidebarProvider}=await import('@/components/ui/sidebar');const {SnippetsPageContent}=await import('./snippets-page-content');const {generateWorkflowCode}=await import('./workflow-model')
 const inputs={ratio:{ty:'number',required:true,nullable:false,description:'Current ratio'},flag:{ty:'boolean',required:false,default:false},token:{ty:'string',required:true}}
 const snippet={name:'editable',source:'user',path:'/user/editable.md',description:'Editable workflow',tags:[],shadowed:false,content_digest:'source-digest',inputs,body:generateWorkflowCode({version:1,steps:[{id:'run',tool:'host::status',dependsOn:[],mapping:{ratio:'$input.ratio',token:'$input.token'}}]})}
 let created:Record<string,unknown>|undefined
 globalThis.fetch=(async(url,init)=>{const payload=JSON.parse(String(init?.body??'{}'));if(payload.action==='snippets.create')created=payload.params;return new Response(JSON.stringify(String(url).includes('/tools/describe')?{path:'host.status',id:'host::status',namespace:'host',name:'status',description:'Status',helper:'host.status',signature:'()',tags:[],input_schema:{type:'object',required:['ratio','token'],properties:{ratio:{type:'number'},token:{type:'string',writeOnly:true}}}}:payload.action==='snippets.list'?{snippets:[snippet]}:payload.action==='snippets.history'?{receipts:[],receipt_status:'persisted',next_cursor:null}:payload.action==='snippets.validate'?{valid:true}:snippet),{headers:{'content-type':'application/json'}})}) as typeof fetch
 const view=await renderClient(<SidebarProvider><SnippetsPageContent/></SidebarProvider>);const click=async(text:string)=>{const button=Array.from(document.body.querySelectorAll('button')).find(button=>button.textContent?.trim()===text);assert.ok(button,text);await act(async()=>button.click())}
 try{await waitFor(()=>assert.ok(Array.from(document.body.querySelectorAll('button')).some(button=>button.textContent==='Edit workflow')));await click('Edit workflow');await waitFor(()=>assert.ok(document.body.querySelector('[aria-label="Value source for host::status ratio"]')));await click('Build draft');await waitFor(()=>assert.match(document.body.textContent??'',/Runnable draft/));const body=Array.from(document.body.querySelectorAll('pre')).find(pre=>pre.textContent?.includes('```js'))!.textContent!;assert.match(body,/ratio:\n {4}type: number\n {4}required: true\n {4}nullable: false\n {4}description: Current ratio/);assert.match(body,/flag:\n {4}type: boolean\n {4}required: false\n {4}default: false/);assert.match(body,/token:\n {4}type: string\n {4}required: true/);await click('Validate and save');await waitFor(()=>assert.ok(created));assert.equal(created!.expected_digest,'source-digest');assert.equal(created!.force,true)}finally{await view.unmount()}
})

function reactChange(element: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const key = Object.keys(element).find(key => key.startsWith('__reactProps$'))!
  ;(element as unknown as Record<string, { onChange: (event: { target: { value: string } }) => void }>)[key].onChange({ target: { value } })
}
function buttonNamed(name: string) {
  const button = Array.from(document.body.querySelectorAll('button')).find(button => button.textContent?.trim() === name || button.getAttribute('aria-label') === name)
  assert.ok(button, `Missing button ${name}`)
  return button
}
async function remediationPage(fetcher: typeof fetch) {
  const window = installTestDom()
  for (const name of ['NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement'] as const) Object.defineProperty(globalThis, name, { value: window[name], configurable: true })
  globalThis.fetch = fetcher
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  return renderClient(<SidebarProvider><SnippetsPageContent /></SidebarProvider>)
}
const jsonResponse = (value: unknown) => new Response(JSON.stringify(value), { headers: { 'content-type': 'application/json' } })

test('guided edit waits for the newly selected workflow body', async () => {
  const { generateWorkflowCode } = await import('./workflow-model')
  const make = (name: string) => ({ name, source: 'user', path: `/${name}.md`, shadowed: false, tags: [], description: name, content_digest: name, body: `---\nname: ${name}\ndescription: ${name}\n---\n\n\`\`\`js\n${generateWorkflowCode({ version: 1, steps: [{ id: 'read', tool: 'host::read', mapping: {}, dependsOn: [] }] })}\n\`\`\`` })
  const a = make('alpha'), b = make('beta')
  let resolveB: (value: Response) => void = () => {}
  const view = await remediationPage((async (_input, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [a, b] })
    if (action === 'snippets.get') return params.name === 'alpha' ? jsonResponse(a) : new Promise<Response>(resolve => { resolveB = resolve })
    return jsonResponse({ receipts: [] })
  }) as typeof fetch)
  try {
    await waitFor(() => assert.ok(buttonNamed('Edit workflow')))
    const row = Array.from(view.container.querySelectorAll('.orbit-tr button[aria-pressed]')).find(row => row.textContent?.includes('beta'))!
    await act(async () => row.dispatchEvent(new MouseEvent('click', { bubbles: true })))
    const edit = Array.from(document.body.querySelectorAll('button')).find(button => button.textContent?.trim() === 'Edit workflow')
    assert.ok(!edit || edit.disabled, 'old workflow must not remain editable under beta selection')
    await act(async () => resolveB(jsonResponse(b)))
    await waitFor(() => assert.equal(buttonNamed('Edit workflow').disabled, false))
    await act(async () => buttonNamed('Edit workflow').click())
    assert.equal(document.body.querySelector<HTMLInputElement>('#snippet-name')?.value, 'beta')
  } finally { await view.unmount() }
})

test('start from code saves a zero-tool custom snippet without guided generation', async () => {
  let saved: Record<string, unknown> | undefined
  const view = await remediationPage((async (_input, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [{ name: 'existing', source: 'user', path: '/existing.md', tags: [], shadowed: false }] })
    if (action === 'snippets.create') { saved = params; return jsonResponse({ name: params.name, source: 'user' }) }
    return jsonResponse({ valid: true })
  }) as typeof fetch)
  try {
    await waitFor(() => assert.ok(buttonNamed('New snippet')))
    await act(async () => buttonNamed('New snippet').click())
    const custom = Array.from(document.body.querySelectorAll('button')).find(button => button.textContent?.includes('Start from code'))!
    await act(async () => custom.click())
    const next = Array.from(document.body.querySelectorAll('button')).find(button => button.textContent?.includes('Use this pattern'))!
    await act(async () => next.click())
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-name')!, 'custom-workflow'))
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-description')!, 'Custom workflow'))
    const continueButton = Array.from(document.body.querySelectorAll('button')).find(button => /Build draft|Review code/.test(button.textContent ?? ''))!
    await act(async () => continueButton.click())
    const body = document.body.querySelector<HTMLTextAreaElement>('#snippet-body')
    assert.ok(body, 'custom branch must expose source editor without requiring a tool')
    await act(async () => reactChange(body, 'async () => ({ ok: true, custom: 42 })'))
    await act(async () => buttonNamed('Validate and save').click())
    await waitFor(() => assert.ok(saved))
    assert.equal(saved?.body, 'async () => ({ ok: true, custom: 42 })')
    assert.equal(saved?.name, 'custom-workflow')
  } finally { await view.unmount() }
})

test('every field in the snippet builder has an accessible name', async () => {
  const view = await remediationPage((async (_input, init) => {
    const { action } = JSON.parse(String(init?.body))
    return jsonResponse(action === 'snippets.list' ? { snippets: [] } : { receipts: [] })
  }) as typeof fetch)
  const click = async (name: string) => act(async () => { buttonNamed(name).click() })
  const fieldNames = () => Array.from(document.body.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('[role="dialog"] input, [role="dialog"] textarea'))
    .map((field) => [field.id, field.getAttribute('aria-label') ?? document.body.querySelector(`label[for="${field.id}"]`)?.textContent])
  try {
    await waitFor(() => assert.ok(buttonNamed('New snippet')))
    await click('New snippet')
    const custom = Array.from(document.body.querySelectorAll('button')).find((button) => button.textContent?.includes('Start from code'))!
    await act(async () => custom.click())
    await click('Use this pattern')
    assert.deepEqual(fieldNames(), [['snippet-name', 'Workflow name'], ['snippet-description', 'What should it accomplish?'], ['snippet-inputs', 'Example inputs']])
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-name')!, 'named-fields'))
    await click('Review code')
    assert.deepEqual(fieldNames(), [['snippet-body', 'Snippet source']])
    await click('Guided view')
    assert.deepEqual(fieldNames(), [])
    await click('Edit code')
    assert.deepEqual(fieldNames(), [['snippet-body', 'Snippet source']])
  } finally { await view.unmount() }
})

test('starting from code ignores parameter JSON left broken in the guided steps', async () => {
  const view = await remediationPage((async (url, init) => {
    const { action } = JSON.parse(String(init?.body))
    if (String(url).includes('/tools/search')) return jsonResponse({ results: [{ path: 'host.read', id: 'host::read', kind: 'tool', namespace: 'host', name: 'read', description: 'Read', signature: '()', tags: [], score: 1 }], total: 1, truncated: false })
    if (String(url).includes('/tools/describe')) return jsonResponse({ path: 'host.read', id: 'host::read', namespace: 'host', name: 'read', description: 'Read', helper: 'host.read', signature: '()', tags: [], input_schema: { type: 'object', oneOf: [] } })
    return jsonResponse(action === 'snippets.list' ? { snippets: [] } : { receipts: [] })
  }) as typeof fetch)
  const click = async (name: string) => act(async () => { buttonNamed(name).click() })
  const clickText = async (text: string) => act(async () => { Array.from(document.body.querySelectorAll('button')).find((button) => button.textContent?.includes(text))!.click() })
  try {
    await waitFor(() => assert.ok(buttonNamed('New snippet')))
    await click('New snippet')
    await click('Use this pattern')
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-name')!, 'from-code'))
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#workflow-tool-search')!, 'host::read'))
    await waitFor(() => assert.match(document.body.textContent ?? '', /Add host::read/))
    await clickText('Add host::read')
    await waitFor(() => assert.ok(document.body.querySelector('#tool-mapping-0')))
    await act(async () => reactChange(document.body.querySelector<HTMLTextAreaElement>('#tool-mapping-0')!, '{'))
    await click('Build draft')
    assert.match(document.body.querySelector('[role="dialog"]')?.textContent ?? '', /step-1: repair parameter JSON before building/)
    await click('Back')
    await clickText('Start from code')
    await click('Use this pattern')
    await click('Review code')
    assert.ok(document.body.querySelector('#snippet-body'), 'the source editor opens')
    assert.doesNotMatch(document.body.querySelector('[role="dialog"]')?.textContent ?? '', /repair parameter JSON/)
  } finally { await view.unmount() }
})

test('the snippet dialogs expose the current step, real labels and their errors', async () => {
  const snippet = { name: 'mine', description: 'Mine', tags: [], inputs: {}, source: 'user', path: '/mine.md', shadowed: false }
  const view = await remediationPage((async (_input, init) => {
    const { action } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [snippet] })
    if (action === 'snippets.get') return jsonResponse({ ...snippet, body: 'async () => 1', content_digest: 'digest' })
    return jsonResponse({ receipts: [] })
  }) as typeof fetch)
  const click = async (name: string) => act(async () => { buttonNamed(name).click() })
  const currentStep = () => Array.from(document.body.querySelectorAll('ol[aria-label="Builder progress"] > li[aria-current="step"]')).map((step) => step.textContent)
  const danglingLabels = () => Array.from(document.body.querySelectorAll<HTMLLabelElement>('[role="dialog"] label[for]')).filter((label) => !document.getElementById(label.htmlFor)).map((label) => label.textContent)
  const alerts = () => Array.from(document.body.querySelectorAll('[role="dialog"] [role="alert"]')).map((alert) => alert.textContent)
  try {
    await waitFor(() => assert.equal(buttonNamed('Edit').disabled, false))
    await click('New snippet')
    assert.deepEqual(currentStep(), ['1Choose a pattern'])
    await act(async () => { Array.from(document.body.querySelectorAll('button')).find((button) => button.textContent?.includes('Start from code'))!.click() })
    await click('Use this pattern')
    assert.deepEqual(currentStep(), ['2Name and tools'])
    assert.deepEqual(danglingLabels(), [])
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-name')!, 'Not A Name'))
    await click('Review code')
    assert.deepEqual(alerts(), ['Workflow name must contain lowercase letters, digits, underscores, or hyphens and start with a letter or digit.'])
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-name')!, 'a-name'))
    await click('Review code')
    assert.deepEqual(currentStep(), ['3Review and run'])
    assert.deepEqual(alerts(), [])
    await click('Back')
    await click('Back')
    await click('Cancel')

    await click('Edit')
    assert.deepEqual(danglingLabels(), [])
    await act(async () => reactChange(document.body.querySelector<HTMLTextAreaElement>('#snippet-edit-body')!, ' '))
    await click('Validate and save')
    assert.deepEqual(alerts(), ['Snippet body is required.'])
  } finally { await view.unmount() }
})

test('description edits round-trip authoritative frontmatter and preserve other metadata', async () => {
  const original = '---\nname: description-edit\ndescription: Original description\ntags: [kept]\ninputs:\n  count:\n    type: integer\n    default: 2\ntools: []\n---\n\n```js\nasync () => ({ok:true})\n```'
  let stored = original
  const info = () => ({ name: 'description-edit', description: stored.match(/^description: (.*)$/m)?.[1], source: 'user', path: '/description-edit.md', shadowed: false, tags: ['kept'], content_digest: 'snapshot', body: stored })
  const view = await remediationPage((async (_input, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [info()] })
    if (action === 'snippets.get') return jsonResponse(info())
    if (action === 'snippets.create') { stored = params.body; return jsonResponse(info()) }
    if (action === 'snippets.history') return jsonResponse({ receipts: [] })
    return jsonResponse({ valid: true })
  }) as typeof fetch)
  try {
    await waitFor(() => assert.equal(buttonNamed('Edit').disabled, false))
    await act(async () => buttonNamed('Edit').click())
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-edit-description')!, 'Updated description'))
    await act(async () => buttonNamed('Validate and save').click())
    await waitFor(() => assert.match(stored, /^description: Updated description$/m))
    assert.equal(stored.replace('Updated description', 'Original description'), original)
    await act(async () => buttonNamed('Edit').click())
    assert.equal(document.body.querySelector<HTMLInputElement>('#snippet-edit-description')!.value, 'Updated description')
    // Source stays authoritative when the separate description control is untouched.
    await act(async () => reactChange(document.body.querySelector<HTMLTextAreaElement>('#snippet-edit-body')!, stored.replace('Updated description', 'Source description')))
    await act(async () => buttonNamed('Validate and save').click())
    await waitFor(() => assert.match(stored, /^description: Source description$/m))
  } finally { await view.unmount() }
})

for (const declaration of [' description : Original description', 'description: Earlier description\ndescription: Original description']) {
  test(`description edits reopen the effective value for ${JSON.stringify(declaration)}`, async () => {
    let stored = `---\nname: description-edit\n${declaration}\ntags: [kept]\n---\n\n\`\`\`js\nasync () => ({ok:true})\n\`\`\``
    // Match the native parser's top-level, last-field-wins contract.
    const description = () => stored.split('\n')
      .filter(line => !line.startsWith('  ') && line.split(':')[0].trim() === 'description')
      .at(-1)?.split(':').slice(1).join(':').trim()
    const info = () => ({ name: 'description-edit', description: description(), source: 'user', path: '/description-edit.md', shadowed: false, tags: ['kept'], content_digest: 'snapshot', body: stored })
    const view = await remediationPage((async (_input, init) => {
      const { action, params } = JSON.parse(String(init?.body))
      if (action === 'snippets.list') return jsonResponse({ snippets: [info()] })
      if (action === 'snippets.get') return jsonResponse(info())
      if (action === 'snippets.create') { stored = params.body; return jsonResponse(info()) }
      if (action === 'snippets.history') return jsonResponse({ receipts: [] })
      return jsonResponse({ valid: true })
    }) as typeof fetch)
    try {
      await waitFor(() => assert.equal(buttonNamed('Edit').disabled, false))
      await act(async () => buttonNamed('Edit').click())
      await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-edit-description')!, 'Updated description'))
      await act(async () => buttonNamed('Validate and save').click())
      await waitFor(() => assert.equal(description(), 'Updated description'))
      await act(async () => buttonNamed('Edit').click())
      assert.equal(document.body.querySelector<HTMLInputElement>('#snippet-edit-description')!.value, 'Updated description')
      assert.match(stored, /tags: \[kept\]/)
    } finally { await view.unmount() }
  })
}

test('guided save drops schema-sensitive aliased defaults while preserving ephemeral example values', async () => {
  const { generateWorkflowCode } = await import('./workflow-model')
  const plan = { version: 1 as const, steps: [{ id: 'connect', tool: 'host::connect', mapping: { config: '$input.settings' }, dependsOn: [] }] }
  const snippet = { name: 'sensitive-workflow', source: 'user', path: '/sensitive-workflow.md', shadowed: false, tags: [], description: 'Connect', content_digest: 'saved-digest', inputs: { settings: { ty: 'json', default: { value: 'private-fixture-value', host: 'node' }, required: false } }, body: `---\nname: sensitive-workflow\ndescription: Connect\n---\n\n\`\`\`js\n${generateWorkflowCode(plan)}\n\`\`\`` }
  let saved: Record<string, unknown> | undefined
  const view = await remediationPage((async (input, init) => {
    if (String(input).includes('/tools/describe')) return jsonResponse({ path: 'host.connect', id: 'host::connect', namespace: 'host', name: 'connect', description: 'Connect', helper: 'host.connect', signature: '()', tags: [], input_schema: { type: 'object', properties: { config: { type: 'object', properties: { value: { type: 'string', writeOnly: true }, host: { type: 'string' } } } } } })
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [snippet] })
    if (action === 'snippets.get') return jsonResponse(snippet)
    if (action === 'snippets.create') { saved = params; return jsonResponse(snippet) }
    if (action === 'snippets.history') return jsonResponse({ receipts: [] })
    return jsonResponse({ valid: true })
  }) as typeof fetch)
  try {
    await waitFor(() => assert.ok(buttonNamed('Edit workflow')))
    await act(async () => buttonNamed('Edit workflow').click())
    await waitFor(() => assert.match(document.body.textContent ?? '', /Parameters from the current tool schema/))
    assert.match(document.body.querySelector<HTMLTextAreaElement>('#snippet-inputs')!.value, /private-fixture-value/)
    await act(async () => buttonNamed('Build draft').click())
    await act(async () => buttonNamed('Validate and save').click())
    await waitFor(() => assert.ok(saved))
    assert.doesNotMatch(String(saved?.body), /private-fixture-value/)
    assert.match(String(saved?.body), /settings:\n {4}type: json\n {4}required: true/)
    assert.equal(saved?.expected_digest, 'saved-digest')
  } finally { await view.unmount() }
})

test('snippet run stats summarize the latest receipt per snippet', async () => {
  const { snippetRunStats } = await import('./snippets-page-content.tsx')
  const receipt = (name: string, at: number, status: string, calls: number, errorKind: string | null = null) => ({
    execution_id: `${name}-${at}`, snippet_name: name, snippet_digest: 'd', input_digest: 'i', effective_scope_fingerprint: 'f', runtime_version: '1',
    surface: 'api', created_at_ms: at, elapsed_ms: 5, status, error_kind: errorKind, result_digest: null, result_bytes: null, calls: [], tool_calls: calls, omitted_calls: 0, artifacts: [],
  })
  const stats = snippetRunStats([receipt('alpha', 10, 'ok', 2), receipt('alpha', 30, 'failed', 4, 'tool_error'), receipt('beta', 20, 'ok', 1)])
  assert.deepEqual(stats.get('alpha'), { runs: 2, calls: 4, lastRunMs: 30, status: 'failed' })
  assert.deepEqual(stats.get('beta'), { runs: 1, calls: 1, lastRunMs: 20, status: 'ok' })
  assert.equal(stats.get('gamma'), undefined)
  // `started` means completion was not recorded, so it is neither a success nor a failure.
  assert.equal(snippetRunStats([receipt('alpha', 40, 'started', 0), receipt('alpha', 30, 'succeeded', 1)]).get('alpha')?.status, 'unfinished')
})

/** A history endpoint with the server's contract: `limit` 1-50, newest first, an opaque cursor. */
function historyServer(receipts: Array<Record<string, unknown>>, overrides: Record<string, unknown> = {}) {
  const requests: Array<Record<string, unknown>> = []
  const fetcher = (async (_input, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: ['hello-snip', 'broken-snip', 'old-snip'].map((name) => ({ name, description: name, source: 'user', path: `/${name}.md`, shadowed: false, tags: [], inputs: {} })) })
    if (action === 'snippets.history' && !params.name) {
      requests.push(params)
      const limit = params.limit ?? 20
      if (limit < 1 || limit > 50) return new Response(JSON.stringify({ kind: 'invalid_param', message: 'limit must be between 1 and 50' }), { status: 422, headers: { 'content-type': 'application/json' } })
      const from = Number(params.cursor ?? 0)
      const next = from + limit
      return jsonResponse({ receipts: receipts.slice(from, next), next_cursor: next < receipts.length ? String(next) : null, receipt_status: 'persisted', ...overrides })
    }
    return jsonResponse({ name: 'hello-snip', body: 'async () => ({ok:true})', receipts: [] })
  }) as typeof fetch
  return { fetcher, requests }
}

const receiptOf = (snippet_name: string, at: number, failed = false) => ({
  execution_id: `run-${snippet_name}-${at}`, snippet_name, status: failed ? 'failed' : 'succeeded', error_kind: failed ? 'runtime_error' : null,
  tool_calls: 2, created_at_ms: at, elapsed_ms: 62, artifacts: [], surface: 'api',
})

const snippetRow = (name: string) => [...document.body.querySelectorAll<HTMLElement>('.orbit-tr')].find((row) => row.textContent?.includes(name))!
const snippetToggle = (name: string) => snippetRow(name).querySelector<HTMLButtonElement>('button[aria-pressed]')!
const filterChip = (label: string) => [...document.body.querySelectorAll<HTMLElement>('[aria-label="Filter"] button')].find((button) => button.textContent?.startsWith(label))!

test('the run columns come from recent receipts read in pages the server allows', async () => {
  const now = Date.now()
  const receipts = [receiptOf('broken-snip', now, true), ...Array.from({ length: 119 }, (_, index) => receiptOf('hello-snip', now - 1_000 - index))]
  const server = historyServer(receipts)
  const view = await remediationPage(server.fetcher)
  try {
    await waitFor(() => assert.match(snippetRow('hello-snip').textContent ?? '', /119.*OK/))
    assert.match(snippetRow('broken-snip').textContent ?? '', /Failed/)
    assert.match(snippetRow('old-snip').textContent ?? '', /Not run/)
    assert.equal(filterChip('OK').textContent, 'OK1')
    assert.equal(filterChip('Failed').textContent, 'Failed1')
    assert.ok(server.requests.every((request) => Number(request.limit) <= 50))
    assert.equal(server.requests.length, 3)
  } finally { await view.unmount() }
})

test('the run columns read a bounded number of receipts', async () => {
  const server = historyServer(Array.from({ length: 900 }, (_, index) => receiptOf('hello-snip', 10_000 - index)))
  const view = await remediationPage(server.fetcher)
  try {
    await waitFor(() => assert.match(snippetRow('hello-snip').textContent ?? '', /200.*OK/))
    assert.equal(server.requests.length, 4)
  } finally { await view.unmount() }
})

test('unreadable run history is reported instead of shown as never run', async () => {
  const server = historyServer([])
  const fetcher = server.fetcher
  let failing = true
  const view = await remediationPage((async (input, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    if (failing && action === 'snippets.history' && !params.name) return new Response(JSON.stringify({ kind: 'internal_error', message: 'journal is locked' }), { status: 500, headers: { 'content-type': 'application/json' } })
    return fetcher(input, init)
  }) as typeof fetch)
  try {
    await waitFor(() => assert.match(document.body.textContent ?? '', /Run history could not be read.*journal is locked/))
    assert.doesNotMatch(snippetRow('hello-snip').textContent ?? '', /Not run/)
    assert.equal(filterChip('OK').textContent, 'OK')
    await act(async () => filterChip('Failed').click())
    assert.match(document.body.textContent ?? '', /Run history could not be read, so snippets cannot be filtered by status/)
    await act(async () => filterChip('All').click())
    failing = false
    await act(async () => buttonNamed('Retry').click())
    await waitFor(() => assert.match(snippetRow('hello-snip').textContent ?? '', /Not run/))
    assert.doesNotMatch(document.body.textContent ?? '', /could not be read/)
  } finally { await view.unmount() }
})

test('disabled receipts leave the run status unknown', async () => {
  const view = await remediationPage(historyServer([], { receipt_status: 'disabled' }).fetcher)
  try {
    await waitFor(() => assert.match(document.body.textContent ?? '', /Run receipts are disabled on this gateway/))
    assert.doesNotMatch(snippetRow('hello-snip').textContent ?? '', /Not run/)
  } finally { await view.unmount() }
})

test('a run without a recorded completion is not counted as failed', async () => {
  const now = Date.now()
  const server = historyServer([{ ...receiptOf('hello-snip', now), status: 'started', tool_calls: 0 }, receiptOf('hello-snip', now - 1_000)])
  const view = await remediationPage(server.fetcher)
  try {
    await waitFor(() => assert.match(snippetRow('hello-snip').textContent ?? '', /—2just nowUnfinished/))
    assert.equal(filterChip('OK').textContent, 'OK0')
    assert.equal(filterChip('Failed').textContent, 'Failed0')
  } finally { await view.unmount() }
})

test('a finished run refreshes the run columns', async () => {
  const receipts: Array<Record<string, unknown>> = []
  const server = historyServer(receipts)
  const view = await remediationPage(server.fetcher)
  try {
    await waitFor(() => assert.match(snippetRow('hello-snip').textContent ?? '', /Not run/))
    receipts.push(receiptOf('hello-snip', Date.now(), true))
    await act(async () => buttonNamed('Test live').click())
    await waitFor(() => assert.match(snippetRow('hello-snip').textContent ?? '', /21just nowFailed/))
  } finally { await view.unmount() }
})

test('run columns of the previous authority are dropped when the browser authority changes', async () => {
  const { __setBrowserSessionStateForTests, loadBrowserSession } = await import('@/lib/auth/session-store')
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'first' }, expiresAt: 9999, csrfToken: 'csrf' })
  const server = historyServer([receiptOf('hello-snip', Date.now())])
  let answer: (() => void) | undefined
  let hold = false
  const view = await remediationPage((async (input, init) => {
    if (String(input) === '/auth/session') return jsonResponse({ authenticated: false })
    const { action, params } = JSON.parse(String(init?.body))
    if (hold && action === 'snippets.history' && !params.name) {
      await new Promise<void>((resolve) => { answer = resolve })
      return jsonResponse({ receipts: [], next_cursor: null, receipt_status: 'persisted' })
    }
    return server.fetcher(input, init)
  }) as typeof fetch)
  try {
    await waitFor(() => assert.match(snippetRow('hello-snip').textContent ?? '', /21just nowOK/))
    hold = true
    await act(async () => { await loadBrowserSession() })
    assert.match(snippetRow('hello-snip').textContent ?? '', /————$/)
    assert.equal(filterChip('OK').textContent, 'OK')
    await waitFor(() => assert.ok(answer))
    await act(async () => answer!())
    await waitFor(() => assert.match(snippetRow('hello-snip').textContent ?? '', /Not run/))
  } finally {
    await view.unmount()
    __setBrowserSessionStateForTests({ status: 'loading' })
  }
})

test('a changed snippet draft asks before it is discarded, in the builder and in the editor', async () => {
  const snippet = { name: 'mine', description: 'Mine', tags: [], inputs: {}, source: 'user', path: '/snippets/mine.md', shadowed: false }
  const body = '---\nname: mine\n---\n\nasync () => ({ ok: true })'
  const { unmount } = await remediationPage((async (_input, init) => {
    const { action } = JSON.parse(String(init?.body ?? '{}')) as { action?: string }
    if (action === 'snippets.list') return Response.json({ snippets: [snippet] })
    if (action === 'snippets.get') return Response.json({ ...snippet, body, content_digest: 'sha256:1' })
    return Response.json([])
  }) as typeof fetch)
  const click = async (name: string) => act(async () => { buttonNamed(name).click(); await new Promise((resolve) => setTimeout(resolve, 10)) })
  const dialogs = () => document.querySelectorAll('[role="dialog"]').length
  const confirmation = () => document.querySelector('[role="alertdialog"]')
  const field = <T extends HTMLInputElement | HTMLTextAreaElement>(id: string) => document.querySelector<T>(`#${id}`)!
  const escape = async () => act(async () => {
    (document.activeElement ?? document.body).dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await new Promise((resolve) => setTimeout(resolve, 10))
  })
  try {
    await waitFor(() => assert.match(document.body.textContent ?? '', /mine/))
    await click('New snippet')
    await escape()
    assert.equal(dialogs(), 0, 'an untouched builder closes at once')

    await click('New snippet')
    await click('Use this pattern')
    await act(async () => { reactChange(field<HTMLInputElement>('snippet-name'), 'draft-one') })
    await escape()
    assert.ok(confirmation())
    await click('Keep editing')
    assert.equal(field<HTMLInputElement>('snippet-name').value, 'draft-one')
    await click('Back')
    await click('Cancel')
    assert.ok(confirmation())
    await click('Discard changes')
    assert.equal(dialogs(), 0)
    await click('New snippet')
    await click('Use this pattern')
    assert.equal(field<HTMLInputElement>('snippet-name').value, '', 'a discarded draft does not come back')
    await escape()
    assert.equal(dialogs(), 0)

    await waitFor(() => assert.equal(buttonNamed('Edit').disabled, false))
    await click('Edit')
    await click('Cancel')
    assert.equal(dialogs(), 0)
    await click('Edit')
    await act(async () => { reactChange(field<HTMLTextAreaElement>('snippet-edit-body'), 'async () => 1') })
    await escape()
    assert.ok(confirmation())
    await click('Discard changes')
    assert.equal(dialogs(), 0)
  } finally { await unmount() }
})

const draftSnippet = async () => {
  const { generateWorkflowCode } = await import('./workflow-model')
  const steps = [{ id: 'read', tool: 'host::read', mapping: {}, dependsOn: [] }]
  return {
    name: 'flow', description: 'Flow', tags: [], inputs: {}, source: 'user', path: '/flow.md', shadowed: false, content_digest: 'flow',
    body: `---\nname: flow\ndescription: Flow\n---\n\n\`\`\`js\n${generateWorkflowCode({ version: 1, steps })}\n\`\`\``,
  }
}
const pressEscape = async () => act(async () => {
  (document.activeElement ?? document.body).dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
  await new Promise((resolve) => setTimeout(resolve, 10))
})
const press = async (name: string) => act(async () => { buttonNamed(name).click(); await new Promise((resolve) => setTimeout(resolve, 10)) })
const draftDialogs = () => document.querySelectorAll('[role="dialog"]').length
const discardQuestion = () => document.querySelector('[role="alertdialog"]')

test('unfinished text in a workflow step asks before it is discarded, and an opened workflow does not', async () => {
  const snippet = await draftSnippet()
  const view = await remediationPage((async (url, init) => {
    const { action } = JSON.parse(String(init?.body))
    if (String(url).includes('/tools/describe')) return jsonResponse({ path: 'host.read', id: 'host::read', namespace: 'host', name: 'read', description: 'Read', helper: 'host.read', signature: '()', tags: [], input_schema: { type: 'object', oneOf: [] } })
    if (action === 'snippets.list') return jsonResponse({ snippets: [snippet] })
    if (action === 'snippets.get') return jsonResponse(snippet)
    return jsonResponse({ receipts: [] })
  }) as typeof fetch)
  const field = (id: string) => document.body.querySelector<HTMLInputElement>(`#${id}`)!
  try {
    await waitFor(() => assert.equal(buttonNamed('Edit workflow').disabled, false))
    await press('Edit workflow')
    await waitFor(() => assert.ok(field('tool-mapping-0')))
    await pressEscape()
    assert.equal(discardQuestion() === null, true)
    assert.equal(draftDialogs(), 0, 'loading the tool schema is not a change')

    for (const [id, value] of [['tool-mapping-0', '{'], ['step-name-0', 'renamed'], ['dependencies-read', 'other']] as const) {
      await press('Edit workflow')
      await waitFor(() => assert.ok(field('tool-mapping-0')))
      await act(async () => reactChange(field(id), value))
      await pressEscape()
      assert.ok(discardQuestion(), id)
      await press('Keep editing')
      assert.equal(field(id).value, value)
      await pressEscape()
      await press('Discard changes')
      assert.equal(draftDialogs(), 0)
      await press('New snippet')
      await pressEscape()
      assert.equal(draftDialogs(), 0, 'the discarded text does not count in the next draft')
    }
  } finally { await view.unmount() }
})

for (const kind of ['new', 'edited'] as const) test(`the save of a ${kind} snippet is waited for and takes no more typing`, async () => {
  const snippet = await draftSnippet()
  let finish: () => void = () => {}
  const commit = new Promise<void>((resolve) => { finish = resolve })
  let writes = 0
  const view = await remediationPage((async (_url, init) => {
    const { action } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [snippet] })
    if (action === 'snippets.get') return jsonResponse(snippet)
    if (action === 'snippets.create') { writes += 1; await commit; return jsonResponse(snippet) }
    return jsonResponse({ valid: true, receipts: [] })
  }) as typeof fetch)
  try {
    await waitFor(() => assert.equal(buttonNamed('Edit').disabled, false))
    if (kind === 'new') {
      await press('New snippet')
      const custom = Array.from(document.body.querySelectorAll('button')).find((button) => button.textContent?.includes('Start from code'))!
      await act(async () => custom.click())
      await press('Use this pattern')
      await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-name')!, 'flow'))
      await press('Review code')
      await press('Validate and save')
    } else {
      await press('Edit')
      await act(async () => reactChange(document.body.querySelector<HTMLTextAreaElement>('#snippet-edit-body')!, 'async () => 1'))
      await press('Validate and save')
    }
    await waitFor(() => assert.equal(writes, 1))
    await pressEscape()
    assert.equal(draftDialogs(), 1)
    assert.equal(discardQuestion() === null, true)
    const dialog = document.body.querySelector('[role="dialog"]')!
    assert.equal([...dialog.querySelectorAll('button')].some((button) => button.textContent === 'Close'), false)
    assert.deepEqual([...dialog.querySelectorAll<HTMLInputElement>('input, textarea')].map((control) => control.disabled).filter((disabled) => !disabled), [])
    await act(async () => { finish() })
    await waitFor(() => assert.equal(draftDialogs(), 0))
  } finally { finish(); await view.unmount() }
})

async function editedWorkflow(body: (code: string) => string, change: () => Promise<void>) {
  const { generateWorkflowCode } = await import('./workflow-model')
  const code = generateWorkflowCode({ version: 1, steps: [{ id: 'read', tool: 'host::read', mapping: {}, dependsOn: [] }] })
  const snippet = { ...await draftSnippet(), tags: ['builder', 'fanout', 'prod'], body: body(code) }
  let saved: string | undefined
  const view = await remediationPage((async (_url, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [snippet] })
    if (action === 'snippets.get') return jsonResponse(snippet)
    if (action === 'snippets.create') { saved = params.body; return jsonResponse(snippet) }
    return jsonResponse({ valid: true, receipts: [] })
  }) as typeof fetch)
  try {
    await waitFor(() => assert.equal(buttonNamed('Edit workflow').disabled, false))
    await press('Edit workflow')
    await change()
    await press('Validate and save')
    await waitFor(() => assert.ok(saved))
    return { saved: saved!, code }
  } finally { await view.unmount() }
}
const setField = (id: string, value: string) => act(async () => reactChange(document.body.querySelector<HTMLInputElement>(`#${id}`)!, value))

test('a guided edit keeps the saved tags, metadata and notes', async () => {
  const body = (code: string) => `---\nname: flow\ndescription: "Flow"\ntags: [builder, fanout, prod]\nowner: ops\ntools:\n  - "host::read"\n---\n\n# Flow\n\nMy notes cost $& here.\n\n\`\`\`js\n${code}\n\`\`\`\n\nAfter the code.\n`
  const { saved, code } = await editedWorkflow(body, () => press('Build draft'))
  assert.equal(saved, body(code))
})

test('a guided edit changes only the generated parts of the saved source', async () => {
  const stock = (description: string) => `# flow\n\n${description}. Review each selected tool's schema before running.`
  const body = (description: string, generated: string) => (code: string) => `---\nname: flow\ndescription: ${description}\ntags: [prod]\n${generated}---\n\n${stock(description)}\n\nMy notes.\n\n\`\`\`js\n${code}\n\`\`\``
  const { saved, code } = await editedWorkflow(body('Flow', 'inputs:\n  old:\n    type: string\n\ntools: []\n'), async () => {
    await setField('snippet-description', 'Costs $& now')
    await press('Build draft')
    await press('Back')
    await press('Build draft')
  })
  assert.equal(saved, body('Costs $& now', 'tools:\n  - "host::read"\n')(code))
})

test('choosing the source editor during a guided edit starts from the saved source', async () => {
  const body = (code: string) => `---\nname: flow\ndescription: Flow\ntags: [prod]\n---\n\nMy notes.\n\n\`\`\`js\n${code}\n\`\`\``
  const { saved, code } = await editedWorkflow(body, async () => {
    await press('Back')
    const custom = Array.from(document.body.querySelectorAll('button')).find((button) => button.textContent?.includes('Start from code'))!
    await act(async () => custom.click())
    await press('Use this pattern')
    await press('Review code')
  })
  assert.equal(saved, body(code))
})

const source = () => document.body.querySelector<HTMLTextAreaElement>('#snippet-body')
const typeSource = async (value: string) => act(async () => reactChange(source()!, value))
const shownDraft = () => Array.from(document.body.querySelectorAll('pre')).find((pre) => pre.textContent?.includes('```js'))?.textContent ?? source()?.value

test('code typed into a draft is replaced by a new build only after the author agrees', async () => {
  const body = (code: string) => `---\nname: flow\ndescription: Flow\n---\n\n\`\`\`js\n${code}\n\`\`\``
  const { saved } = await editedWorkflow(body, async () => {
    await press('Build draft')
    await press('Edit code')
    const built = source()!.value
    await typeSource('async () => 42')
    await press('Back')
    await press('Build draft')
    assert.match(discardQuestion()?.textContent ?? '', /Replace your edited code\?/)

    await press('Keep my code')
    assert.equal(discardQuestion() === null, true)
    assert.equal(source()?.value, 'async () => 42')

    await press('Back')
    await press('Build draft')
    await pressEscape()
    assert.equal(discardQuestion() === null, true)
    assert.equal(source()?.value, 'async () => 42', 'Escape keeps the code')

    await press('Back')
    await press('Build draft')
    await press('Replace my code')
    assert.equal(discardQuestion() === null, true)
    assert.equal(shownDraft(), built)

    await press('Back')
    await press('Build draft')
    assert.equal(discardQuestion() === null, true, 'a built draft is rebuilt without a question')

    await typeSource('async () => 1')
    await typeSource(built)
    await press('Back')
    await setField('snippet-description', 'Changed')
    await press('Build draft')
    assert.equal(discardQuestion() === null, true, 'typing that was undone leaves nothing to lose')
    assert.match(shownDraft() ?? '', /description: Changed/)

    await typeSource('async () => 7')
    await press('Guided view')
    await press('Back')
    await press('Build draft')
    await press('Keep my code')
    assert.equal(source()?.value, 'async () => 7', 'kept code opens in the editor')
  })
  assert.equal(saved, 'async () => 7')
})

test('code written from scratch is kept when the author switches to a guided pattern', async () => {
  const { saved } = await editedWorkflow((code) => `---\nname: flow\n---\n\n\`\`\`js\n${code}\n\`\`\``, async () => {
    const pick = async (text: string) => act(async () => { Array.from(document.body.querySelectorAll('button')).find((button) => button.textContent?.includes(text))!.click() })
    await press('Back')
    await pick('Start from code')
    await press('Use this pattern')
    await press('Review code')
    await typeSource('async () => "mine"')
    await press('Back')
    await press('Back')
    await pick('Gather in parallel')
    await press('Use this pattern')
    await press('Build draft')
    assert.ok(discardQuestion(), 'the build asks first')
    await press('Keep my code')
  })
  assert.equal(saved, 'async () => "mine"')
})

test('source typed and saved earlier is not taken for unsaved typing when the workflow is opened again', async () => {
  let snippet: Awaited<ReturnType<typeof draftSnippet>> = await draftSnippet()
  const view = await remediationPage((async (_url, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [snippet] })
    if (action === 'snippets.get') return jsonResponse(snippet)
    if (action === 'snippets.create') { snippet = { ...snippet, body: params.body }; return jsonResponse(snippet) }
    return jsonResponse({ valid: true, receipts: [] })
  }) as typeof fetch)
  const openWorkflow = async () => {
    await waitFor(() => assert.equal(buttonNamed('Edit workflow').disabled, false))
    await press('Edit workflow')
  }
  try {
    await openWorkflow()
    await press('Build draft')
    await press('Edit code')
    await typeSource(`${source()!.value}\n\nMy note.`)
    await press('Validate and save')
    await waitFor(() => assert.equal(draftDialogs(), 0))
    await openWorkflow()
    await setField('snippet-description', 'Changed')
    await press('Build draft')
    assert.equal(discardQuestion() === null, true, 'nothing was typed since the workflow was opened')
    assert.match(shownDraft() ?? '', /description: Changed[^]*My note\./)
  } finally { await view.unmount() }
})

test('the question about typed code closes with the draft when another user signs in', async () => {
  const { loadBrowserSession } = await import('@/lib/auth/session-store')
  const view = await remediationPage((async (url, init) => {
    if (String(url).includes('/auth/session')) return jsonResponse({ authenticated: true, user: { sub: 'second' }, expires_at: 9999999999, csrf_token: 'csrf' })
    const { action } = JSON.parse(String(init?.body))
    return jsonResponse(action === 'snippets.list' ? { snippets: [await draftSnippet()] } : action === 'snippets.get' ? await draftSnippet() : { receipts: [] })
  }) as typeof fetch)
  try {
    await waitFor(() => assert.equal(buttonNamed('Edit workflow').disabled, false))
    await press('Edit workflow')
    await press('Build draft')
    await press('Edit code')
    await typeSource('async () => "first"')
    await press('Back')
    await press('Build draft')
    assert.ok(discardQuestion())
    await act(async () => { await loadBrowserSession() })
    await waitFor(() => assert.equal(draftDialogs(), 0))
    assert.equal(discardQuestion() === null, true)
  } finally { await view.unmount() }
})

test('a builder draft does not carry over to another signed-in user', async () => {
  const { loadBrowserSession } = await import('@/lib/auth/session-store')
  let user = 'first'
  const view = await remediationPage((async (url, init) => {
    if (String(url).includes('/auth/session')) return jsonResponse({ authenticated: true, user: { sub: user }, expires_at: 9999999999, csrf_token: 'csrf' })
    const { action } = JSON.parse(String(init?.body))
    return jsonResponse(action === 'snippets.list' ? { snippets: [] } : { receipts: [] })
  }) as typeof fetch)
  const signIn = async (sub: string) => { user = sub; await act(async () => { await loadBrowserSession() }) }
  const step = () => document.querySelector('[aria-current="step"]')?.textContent
  const field = (id: string) => document.body.querySelector<HTMLInputElement>(`#${id}`)!.value
  try {
    await signIn('first')
    await press('New snippet')
    await press('Use this pattern')
    await setField('snippet-name', 'first-draft')
    await setField('snippet-description', 'Words of the first user')
    await signIn('second')
    await waitFor(() => assert.equal(draftDialogs(), 0))
    await press('New snippet')
    assert.equal(step(), '1Choose a pattern')
    await press('Use this pattern')
    assert.deepEqual([field('snippet-name'), field('snippet-description')], ['', ''])
  } finally { await view.unmount() }
})

/** Two saved snippets; `beta` takes a whole number. Every validation waits until the test finishes it. */
async function resultPage({ refuse }: { refuse?: string } = {}) {
  const make = (name: string, inputs = {}) => ({ name, source: 'user', path: `/${name}.md`, shadowed: false, tags: [], description: name, content_digest: name, inputs, body: 'async () => 1' })
  let snippets = [make('alpha'), make('beta', { count: { ty: 'integer', required: false } })]
  let user = 'first'
  const finish: Record<string, () => void> = {}
  const executed: string[] = []
  const writes: string[] = []
  let listHeld = false
  const view = await remediationPage((async (url, init) => {
    if (String(url).includes('/auth/session')) return jsonResponse({ authenticated: true, user: { sub: user }, expires_at: 9999999999, csrf_token: 'csrf' })
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') {
      if (listHeld) await new Promise<void>((resolve) => { finish.list = resolve })
      return jsonResponse({ snippets })
    }
    if (action === 'snippets.get') return jsonResponse(snippets.find(({ name }) => name === params.name))
    if (action === 'snippets.validate') {
      await new Promise<void>((resolve) => { finish[params.name] = resolve })
      if (refuse) return new Response(JSON.stringify({ kind: 'conflict', message: refuse }), { status: 409, headers: { 'content-type': 'application/json' } })
      return jsonResponse({ valid: true, name: params.name, ...(params.name === 'beta' ? { notes: 'n'.repeat(3000) } : {}) })
    }
    if (action === 'snippets.remove') { snippets = snippets.filter(({ name }) => name !== params.name); return jsonResponse({ removed: true }) }
    if (action === 'snippets.preview') return jsonResponse({ name: params.name, mode: 'metadata', coverage: 'declared_tools_only', can_execute: true, preview_fingerprint: 'p', drift: [], declared_tools: [], warnings: [] })
    if (action === 'snippets.create') { writes.push(params.name); return jsonResponse(make(params.name)) }
    if (action === 'snippets.exec') { executed.push(params.name); return jsonResponse({ result: { ok: true }, ran: params.name }) }
    return jsonResponse({ receipts: [] })
  }) as typeof fetch)
  await waitFor(() => assert.equal(buttonNamed('Validate').disabled, false))
  const signIn = async (sub: string) => { user = sub; const { loadBrowserSession } = await import('@/lib/auth/session-store'); await act(async () => { await loadBrowserSession() }) }
  const select = (name: string) => act(async () => snippetRow(name).click())
  const done = (name: string) => act(async () => { finish[name](); await new Promise((resolve) => setTimeout(resolve, 20)) })
  return { view, select, done, signIn, executed, writes, holdList: () => { listHeld = true }, restore: (name: string) => { snippets = [...snippets, make(name)] } }
}
const pageText = () => document.body.textContent ?? ''

test('a snippet result shows only with its own snippet and is kept for it', async () => {
  const { view, select, done } = await resultPage()
  try {
    await press('Validate')
    await done('alpha')
    assert.match(pageText(), /Validate completed[^]*"name": "alpha"/)
    await select('beta')
    assert.doesNotMatch(pageText(), /Validate completed/)
    await press('Validate')
    await done('beta')
    assert.match(pageText(), /Validate completed[^]*"name": "beta"/)
    await select('alpha')
    assert.match(pageText(), /Validate completed[^]*"name": "alpha"/)
  } finally { await view.unmount() }
})

test('an action that finishes after another snippet is selected reports to its own snippet', async () => {
  const { view, select, done } = await resultPage()
  try {
    await press('Validate')
    await select('beta')
    assert.doesNotMatch(pageText(), /Validate running/)
    assert.match(pageText(), /Waiting for validate of alpha to finish/)
    assert.equal(buttonNamed('Validate').disabled, true)
    assert.equal(buttonNamed('Validate').querySelector('.animate-spin') === null, true)
    await done('alpha')
    assert.doesNotMatch(pageText(), /Validate completed|Waiting for/)
    assert.equal(buttonNamed('Validate').disabled, false)
    await select('alpha')
    assert.match(pageText(), /Validate completed[^]*"name": "alpha"/)
  } finally { await view.unmount() }
})

test('executing from a row that is not selected reports under that row', async () => {
  const { view, select } = await resultPage()
  try {
    await select('beta')
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('[aria-label="count"]')!, 'many'))
    await select('alpha')
    await act(async () => buttonNamed('Execute beta').click())
    assert.equal(snippetToggle('beta').getAttribute('aria-pressed'), 'true')
    assert.match(pageText(), /Execute failed[^]*must be an integer/)
    await act(async () => buttonNamed('Execute beta').click())
    assert.equal(snippetToggle('beta').getAttribute('aria-pressed'), 'true')
  } finally { await view.unmount() }
})

test('a confirmed run reports to the snippet that ran', async () => {
  const { view, select, executed } = await resultPage()
  try {
    await press('Execute')
    await waitFor(() => assert.equal(buttonNamed('Run now').disabled, false))
    await press('Run now')
    await waitFor(() => assert.match(pageText(), /Execute completed[^]*"ran": "alpha"/))
    assert.deepEqual(executed, ['alpha'])
    await select('beta')
    assert.doesNotMatch(pageText(), /Execute completed/)
  } finally { await view.unmount() }
})

test('a snippet result is dropped when the signed-in user changes, also when it arrives late', async () => {
  const { view, done, signIn } = await resultPage()
  try {
    await signIn('first')
    await press('Validate')
    await done('alpha')
    assert.match(pageText(), /Validate completed/)
    await press('Validate')
    await signIn('second')
    assert.doesNotMatch(pageText(), /Validate (completed|running)/)
    assert.equal(buttonNamed('Validate').disabled, false)
    await done('alpha')
    // A late answer may be refused for the new user; that failure is not theirs to see either.
    assert.doesNotMatch(pageText(), /Validate (completed|failed|running)/)
  } finally { await view.unmount() }
})

test('a snippet saved again under a removed name starts without the old result', async () => {
  const { view, done, restore } = await resultPage()
  const remove = async () => {
    await press('Remove')
    await act(async () => [...document.body.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button, [role="dialog"] button')].find((button) => /Remove/.test(button.textContent ?? ''))!.click())
  }
  try {
    await press('Validate')
    await done('alpha')
    await remove()
    await waitFor(() => assert.equal(snippetRow('alpha') === undefined, true))
    // Removing the other snippet reloads the list, which then holds `alpha` again.
    restore('alpha')
    await remove()
    await waitFor(() => assert.equal(snippetRow('beta') === undefined && snippetToggle('alpha').getAttribute('aria-pressed') === 'true', true))
    assert.doesNotMatch(pageText(), /Validate completed/)
  } finally { await view.unmount() }
})

test('a run confirmed from a row that is not selected opens that row, and a cancelled preview does not', async () => {
  const { view, executed } = await resultPage()
  try {
    await press('Execute beta')
    await press('Cancel')
    assert.equal(snippetToggle('alpha').getAttribute('aria-pressed'), 'true')
    await press('Execute beta')
    await waitFor(() => assert.equal(buttonNamed('Run now').disabled, false))
    await press('Run now')
    await waitFor(() => assert.match(pageText(), /Execute completed[^]*"ran": "beta"/))
    assert.deepEqual([executed, snippetToggle('beta').getAttribute('aria-pressed')], [['beta'], 'true'])
  } finally { await view.unmount() }
})

test('the detail buttons wait until every action has finished', async () => {
  const { view, select, done } = await resultPage()
  try {
    await select('beta')
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('[aria-label="count"]')!, 'many'))
    await press('Validate')
    // The row's own button stays available; its input error must not hide the validation still in progress.
    await press('Execute beta')
    assert.match(pageText(), /Validate running[^]*Execute failed/)
    assert.equal(buttonNamed('Validate').disabled, true)
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('[aria-label="count"]')!, '1'))
    await press('Execute beta')
    await waitFor(() => assert.equal(buttonNamed('Run now').disabled, false))
    await press('Run now')
    await waitFor(() => assert.match(pageText(), /Validate running[^]*Execute completed/))
    assert.equal(buttonNamed('Validate').disabled, true)
    await done('beta')
    assert.match(pageText(), /Validate completed/)
    assert.equal(buttonNamed('Validate').disabled, false)
  } finally { await view.unmount() }
})

test('a long snippet result says how much of it is not shown', async () => {
  const { view, select, done } = await resultPage()
  try {
    await select('beta')
    await press('Validate')
    await done('beta')
    const length = JSON.stringify({ valid: true, name: 'beta', notes: 'n'.repeat(3000) }, null, 2).length
    assert.ok(pageText().includes(`… ${length - 2000} more characters not shown`))
  } finally { await view.unmount() }
})

test('an action the server refuses reports its error under its own snippet', async () => {
  const { view, select, done } = await resultPage({ refuse: 'gateway is busy' })
  try {
    await press('Validate')
    await select('beta')
    await done('alpha')
    assert.doesNotMatch(pageText(), /Validate failed/)
    await select('alpha')
    assert.match(pageText(), /Validate failed[^]*gateway is busy/)
    assert.equal(buttonNamed('Validate').disabled, false)
  } finally { await view.unmount() }
})

test('a snippet row is opened by a button of its own that holds no other control', async () => {
  const { view } = await resultPage()
  const click = (target: Element) => act(async () => { target.dispatchEvent(new MouseEvent('click', { bubbles: true })) })
  const pressed = () => ['alpha', 'beta'].map((name) => snippetToggle(name).getAttribute('aria-pressed'))
  try {
    const list = view.container.querySelector('[aria-label="Snippet list"]')!
    const nested = Array.from(list.querySelectorAll('button, [role="button"]')).filter((control) => control.querySelector('button, a, input, [role="button"], [tabindex]'))
    assert.deepEqual(nested.map((control) => control.textContent), [])
    assert.equal(snippetToggle('beta').tagName, 'BUTTON')
    assert.equal(snippetToggle('beta').textContent, 'beta beta', 'the name and the description are read as separate words')

    // The button and any other place in the row each toggle it once.
    await click(snippetToggle('beta'))
    assert.deepEqual(pressed(), ['false', 'true'])
    const styles = readFileSync(new URL('../../app/orbit/catalog.css', import.meta.url), 'utf8')
    const selectedStyle = styles.match(/\[data-catalog-page\] (\.orbit-tr[^{]*aria-pressed='true'[^{]*?) \{/)?.[1]
    assert.deepEqual(Array.from(view.container.querySelectorAll(selectedStyle ?? 'none'), (row) => row === snippetRow('beta')), [true], 'the selected row has its own look')
    await click(snippetToggle('beta'))
    assert.deepEqual(pressed(), ['false', 'false'])
    const lastRun = snippetRow('beta').children[3]
    await click(lastRun)
    assert.deepEqual(pressed(), ['false', 'true'])
    await click(lastRun)
    assert.deepEqual(pressed(), ['false', 'false'])

    // Execute asks for its own confirmation and leaves the row as it was.
    await click(buttonNamed('Execute beta'))
    assert.deepEqual(pressed(), ['false', 'false'])
    await waitFor(() => assert.match(document.body.querySelector('[role="dialog"]')?.textContent ?? '', /beta/))
  } finally { await view.unmount() }
})

const builderAlerts = () => Array.from(document.body.querySelectorAll('[role="dialog"] [role="alert"]')).map((alert) => alert.textContent)

test('going back in the snippet builder leaves the error of the later step behind', async () => {
  const { view } = await resultPage()
  try {
    await press('New snippet')
    await press('Use this pattern')
    await act(async () => reactChange(document.body.querySelector<HTMLInputElement>('#snippet-name')!, 'Not A Name'))
    await press('Build draft')
    assert.match(builderAlerts().join(), /Workflow name must contain/)
    await press('Back')
    assert.deepEqual(builderAlerts(), [])
    await press('Use this pattern')
    assert.doesNotMatch(builderAlerts().join(), /Workflow name must contain/)
    await press('Build draft')
    assert.match(builderAlerts().join(), /Workflow name must contain/, 'the draft is checked again')
  } finally { await view.unmount() }
})

/** Opens the saved workflow `flow` in the builder, against a store that saves by the native create action's rules. */
async function savedWorkflows(run: (store: Map<string, string>, writes: Array<Record<string, unknown>>) => Promise<void>, builtins: string[] = []) {
  const flow = await draftSnippet()
  const store = new Map([['flow', flow.body], ['taken', 'async () => "theirs"']])
  const writes: Array<Record<string, unknown>> = []
  const digest = (name: string) => `digest of ${store.get(name)}`
  const snippet = (name: string) => ({ ...flow, name, path: `/${name}.md`, body: store.get(name)!, content_digest: digest(name) })
  const refuse = (kind: string, message: string) => new Response(JSON.stringify({ kind, message }), { status: kind === 'conflict' ? 409 : 422, headers: { 'content-type': 'application/json' } })
  const view = await remediationPage((async (_url, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    if (action === 'snippets.list') return jsonResponse({ snippets: [
      ...[...store.keys()].map(snippet), ...builtins.map((name) => ({ ...snippet(name), source: 'builtin', shadowed: store.has(name) }))] })
    if (action === 'snippets.get') return jsonResponse(snippet(params.name))
    if (action === 'snippets.validate' || action === 'snippets.create') {
      const declared = /^---\n[^]*?^name: (.*)$/m.exec(params.body)?.[1]
      if (declared !== undefined && declared !== params.name) return refuse('invalid_param', `frontmatter name \`${declared}\` does not match snippet name \`${params.name}\``)
    }
    if (action === 'snippets.create') {
      writes.push(params)
      if (builtins.includes(params.name) && !params.shadow_builtin) return refuse('confirmation_required', `snippet \`${params.name}\` matches a built-in snippet; pass shadow_builtin:true to create a user override`)
      if (store.has(params.name) && !params.force) return refuse('conflict', `user snippet \`${params.name}\` already exists`)
      if (params.expected_digest !== undefined && (!store.has(params.name) || digest(params.name) !== params.expected_digest))
        return refuse('conflict', `snippet \`${params.name}\` changed since it was read; reload before editing`)
      store.set(params.name, params.body)
      return jsonResponse(snippet(params.name))
    }
    return jsonResponse({ valid: true, receipts: [] })
  }) as typeof fetch)
  try {
    await waitFor(() => assert.equal(buttonNamed('Edit workflow').disabled, false))
    await press('Edit workflow')
    await run(store, writes)
  } finally { await view.unmount() }
}
const draftText = () => document.body.querySelector('[role="dialog"]')?.textContent ?? ''
const startFromCode = async () => {
  await press('Back')
  await act(async () => Array.from(document.body.querySelectorAll('button')).find((button) => button.textContent?.includes('Start from code'))!.click())
  await press('Use this pattern')
  await press('Review code')
}

test('a workflow saved under a new name becomes a copy and the original stays', async () => {
  await savedWorkflows(async (store, writes) => {
    const original = store.get('flow')!
    assert.doesNotMatch(draftText(), /copy/)
    await setField('snippet-name', ' flow-copy ')
    assert.match(draftText(), /Saves a copy as flow-copy\. flow stays unchanged\./)
    await press('Build draft')
    await press('Validate and save')
    await waitFor(() => assert.equal(draftDialogs(), 0))
    assert.equal(store.get('flow'), original)
    assert.equal(store.get('flow-copy'), original.replace('name: flow', 'name: flow-copy').replace('---\n\n```', 'tools:\n  - "host::read"\n---\n\n```'))
    assert.equal('force' in writes[0]! || 'expected_digest' in writes[0]!, false)
    await waitFor(() => assert.match(document.body.textContent ?? '', /Created flow-copy/))
  })
})

test('a workflow copy never replaces the snippet that has the name', async () => {
  await savedWorkflows(async (store) => {
    const before = [...store]
    await setField('snippet-name', 'taken')
    await press('Build draft')
    await press('Validate and save')
    await waitFor(() => assert.match(document.body.querySelector('[role="dialog"] [role="alert"]')?.textContent ?? '', /`taken` already exists/))
    assert.deepEqual([...store], before)
    await press('Back')
    await setField('snippet-name', 'free')
    await press('Build draft')
    await press('Validate and save')
    await waitFor(() => assert.equal(draftDialogs(), 0))
    assert.deepEqual([...store.keys()], ['flow', 'taken', 'free'])
    assert.deepEqual([...store].slice(0, 2), before)
  })
})

test('a workflow that gets its own name back is saved over the original', async () => {
  await savedWorkflows(async (store, writes) => {
    await setField('snippet-name', 'other')
    await press('Build draft')
    await press('Back')
    await setField('snippet-name', 'flow')
    await setField('snippet-description', 'Changed')
    await press('Build draft')
    await press('Validate and save')
    await waitFor(() => assert.equal(draftDialogs(), 0))
    assert.equal(writes[0]!.force, true)
    assert.match(store.get('flow')!, /description: Changed/)
    assert.deepEqual([...store.keys()], ['flow', 'taken'])
  })
})

test('a copy started from the saved source follows the workflow name', async () => {
  await savedWorkflows(async (store) => {
    const original = store.get('flow')!
    await setField('snippet-name', 'taken')
    await startFromCode()
    await press('Validate and save')
    await waitFor(() => assert.match(draftText(), /`taken` already exists/))
    await press('Back')
    await setField('snippet-name', 'free')
    await press('Review code')
    await press('Validate and save')
    await waitFor(() => assert.equal(draftDialogs(), 0))
    assert.equal(store.get('free'), original.replace('name: flow', 'name: free'))
    assert.equal(store.get('flow'), original)
  })
})

test('typed code that is kept follows a new workflow name, but a name typed in the source is left alone', async () => {
  await savedWorkflows(async (store) => {
    const original = store.get('flow')!
    await press('Build draft')
    await press('Edit code')
    await typeSource(`${source()!.value}\n\nMy note.`)
    await press('Back')
    await setField('snippet-name', 'copy')
    await press('Build draft')
    await press('Keep my code')
    await press('Back')
    await press('Build draft')
    assert.ok(discardQuestion(), 'the kept code still counts as typed')
    await press('Keep my code')
    assert.match(source()!.value, /^---\nname: copy\n[^]*My note\.$/)
    await typeSource(source()!.value.replace('name: copy', 'name: mine'))
    await press('Back')
    await setField('snippet-name', 'flow')
    await press('Build draft')
    await press('Keep my code')
    await press('Validate and save')
    await waitFor(() => assert.match(draftText(), /name `mine` does not match snippet name `flow`/))
    assert.equal(store.get('flow'), original)
  })
})

test('a snippet that overrides a built-in is saved in both editors, and stays an override', async () => {
  await savedWorkflows(async (store, writes) => {
    await setField('snippet-description', 'Guided')
    await press('Build draft')
    await press('Validate and save')
    await waitFor(() => assert.equal(draftDialogs(), 0))
    assert.match(store.get('flow')!, /description: Guided/)
    await waitFor(() => assert.match(document.body.textContent ?? '', /Saved flow/))
    await waitFor(() => assert.equal(buttonNamed('Edit').disabled, false))
    await press('Edit')
    await setField('snippet-edit-description', 'By hand')
    await press('Validate and save')
    await waitFor(() => assert.equal(draftDialogs(), 0))
    assert.match(store.get('flow')!, /description: By hand/)
    assert.deepEqual(writes.map(({ force, shadow_builtin }) => [force, shadow_builtin]), [[true, true], [true, true]])
  }, ['flow'])
})

test('a workflow copy never takes the name of a built-in snippet, overridden or not', async () => {
  await savedWorkflows(async (store, writes) => {
    const before = [...store]
    for (const name of ['shipped', 'taken']) {
      await setField('snippet-name', name)
      await press('Build draft')
      await press('Validate and save')
      await waitFor(() => assert.ok(draftText().includes(`${name} is the name of a built-in snippet. Choose another name.`)))
      await press('Back')
    }
    assert.deepEqual([...store], before)
    assert.equal(writes.some((params) => 'force' in params || 'shadow_builtin' in params), false)
  }, ['shipped', 'taken'])
})

for (const during of ['the check', 'the reload'] as const) {
  test(`a new snippet whose save is overtaken during ${during} by another sign-in leaves that user's draft alone`, async () => {
    const { view, done, holdList, signIn, writes } = await resultPage()
    const start = async (name: string) => {
      await press('New snippet')
      await act(async () => Array.from(document.body.querySelectorAll('button')).find((button) => button.textContent?.startsWith('Start from code'))!.click())
      await press('Use this pattern')
      await setField('snippet-name', name)
    }
    try {
      await signIn('first')
      await start('gamma')
      await press('Review code')
      await press('Validate and save')
      if (during === 'the reload') { holdList(); await done('gamma') }
      await signIn('second')
      await waitFor(() => assert.equal(draftDialogs(), 0))
      await start('delta')
      await done(during === 'the reload' ? 'list' : 'gamma')
      assert.deepEqual(writes, during === 'the reload' ? ['gamma'] : [])
      assert.equal(document.body.querySelector<HTMLInputElement>('#snippet-name')?.value, 'delta')
      assert.deepEqual(builderAlerts(), [])
    } finally { await view.unmount() }
  })

  test(`an edited snippet whose save is overtaken during ${during} by another sign-in leaves that user's editor alone`, async () => {
    const { view, done, holdList, signIn, writes } = await resultPage()
    try {
      await signIn('first')
      await press('Edit')
      await setField('snippet-edit-description', 'Changed')
      await press('Validate and save')
      if (during === 'the reload') { holdList(); await done('alpha') }
      await signIn('second')
      await waitFor(() => assert.equal(draftDialogs(), 0))
      await press('Edit')
      assert.equal(draftDialogs(), 1)
      await done(during === 'the reload' ? 'list' : 'alpha')
      assert.deepEqual(writes, during === 'the reload' ? ['alpha'] : [])
      assert.equal(draftDialogs(), 1)
      assert.deepEqual(builderAlerts(), [])
    } finally { await view.unmount() }
  })
}
