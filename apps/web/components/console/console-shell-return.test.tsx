import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { SearchParamsContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'
import { SWRConfig } from 'swr'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

test('a space returns to the page last open in it, a server page included', async () => {
  const originalFetch = globalThis.fetch
  const mock = process.env.NEXT_PUBLIC_MOCK_DATA
  globalThis.fetch = (async () => Response.json({ kind: 'forbidden', message: 'not in this test' }, { status: 403 })) as typeof fetch
  process.env.NEXT_PUBLIC_MOCK_DATA = 'true'
  const [{ ConsoleShell }, { renderClient }, { ShellRoute, pushed }] = await Promise.all([
    import('./console-shell.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('./orbit-shell.test-helpers.tsx'),
  ])
  const at = (url: string) => {
    const { pathname, searchParams } = new URL(url, 'http://labby.test')
    return (
      <SWRConfig value={{ provider: () => new Map(), shouldRetryOnError: false }}>
        <ShellRoute pathname={pathname}>
          <SearchParamsContext.Provider value={searchParams}><ConsoleShell>page</ConsoleShell></SearchParamsContext.Provider>
        </ShellRoute>
      </SWRConfig>
    )
  }
  const view = await renderClient(at('/gateway/?id=alpha'))
  const dockHref = (space: string) => view.container.querySelector(`[data-space="${space}"]`)?.getAttribute('href')
  try {
    await view.rerender(at('/skills/'))
    assert.equal(dockHref('gateway'), '/gateway?id=alpha', 'without its id the page would show no server')

    // A saved rename changes only the query.
    await view.rerender(at('/gateway/?id=alpha'))
    await view.rerender(at('/gateway/?id=team+box%26co&tab=logs'))
    await view.rerender(at('/skills/'))
    assert.equal(dockHref('gateway'), '/gateway?id=team+box%26co&tab=logs')
    pushed.length = 0
    await act(async () => { document.body.dispatchEvent(new window.KeyboardEvent('keydown', { key: '2', metaKey: true, bubbles: true, cancelable: true }) as never) })
    assert.deepEqual(pushed, ['/gateway/?id=team+box%26co&tab=logs'], 'the key goes where the button goes')

    // A page with a pill reopens as its pill does, without a filter it was linked with.
    await view.rerender(at('/tools/?q=search'))
    await view.rerender(at('/docs/?doc=DESIGN.md'))
    assert.equal(dockHref('gateway'), '/tools')
    assert.equal(dockHref('catalog'), '/skills')
    assert.equal(dockHref('observe'), '/usage', 'a space not visited yet opens its first page')
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
    if (mock === undefined) delete process.env.NEXT_PUBLIC_MOCK_DATA
    else process.env.NEXT_PUBLIC_MOCK_DATA = mock
  }
})
