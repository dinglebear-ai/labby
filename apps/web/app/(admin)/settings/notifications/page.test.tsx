import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install'

test('a failed notification feed says so and refresh clears its error', async () => {
  installTestDom()
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { default: NotificationsSettingsPage } = await import('./page')
  const originalFetch = globalThis.fetch
  let feedAvailable = false

  globalThis.fetch = async () => new Response(
    feedAvailable ? JSON.stringify({ notifications: [] }) : JSON.stringify({ message: 'feed unavailable' }),
    { status: feedAvailable ? 200 : 503 },
  )

  try {
    const view = await renderClient(<NotificationsSettingsPage />)
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
    assert.match(view.container.textContent ?? '', /Recent notifications/)
    assert.match(view.container.textContent ?? '', /feed unavailable/)
    assert.doesNotMatch(view.container.textContent ?? '', /No notifications recorded/)

    feedAvailable = true
    const refresh = [...view.container.querySelectorAll('button')].find((button) => button.textContent?.includes('Refresh'))
    assert.ok(refresh)
    await act(async () => {
      refresh.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    assert.doesNotMatch(view.container.textContent ?? '', /feed unavailable/)
    assert.match(view.container.textContent ?? '', /No notifications recorded/)
    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

for (const staleStatus of [200, 503]) {
  for (const latestStatus of [200, 503]) {
    test(`latest notification response (${latestStatus}) wins over stale response (${staleStatus})`, async () => {
      installTestDom()
      const { renderClient } = await import('@/lib/testing/dom-test-utils')
      const { default: NotificationsSettingsPage } = await import('./page')
      const originalFetch = globalThis.fetch
      const pending: { signal: AbortSignal | null | undefined, resolve: (response: Response) => void }[] = []
      // Ignore cancellation to also exercise responses already received before abort.
      globalThis.fetch = async (_url, init) => new Promise<Response>((resolve) => {
        pending.push({ signal: init?.signal, resolve })
      })
      function response(title: string, status: number): Response {
        return new Response(JSON.stringify(status === 200 ? { notifications: [{
          id: title, createdAtUnixMs: 1, level: 'error', title,
          body: '', source: 'test', dedupeKey: title,
        }] } : { message: title }), { status })
      }

      let view: Awaited<ReturnType<typeof renderClient>> | undefined
      try {
        view = await renderClient(<NotificationsSettingsPage />)
        assert.equal(pending.length, 1)
        assert.match(view.container.textContent ?? '', /Loading notifications/)
        assert.doesNotMatch(view.container.textContent ?? '', /No notifications recorded|could not be read/)
        const refresh = [...view.container.querySelectorAll('button')].find((button) => button.textContent?.includes('Refresh'))
        assert.ok(refresh)
        await act(async () => {
          refresh.dispatchEvent(new MouseEvent('click', { bubbles: true }))
        })
        assert.equal(pending.length, 2)
        await act(async () => { pending[1].resolve(response('latest response', latestStatus)) })
        assert.match(view.container.textContent ?? '', /latest response/)
        await act(async () => { pending[0].resolve(response('stale response', staleStatus)) })
        assert.match(view.container.textContent ?? '', /latest response/)
        assert.doesNotMatch(view.container.textContent ?? '', /stale response/)
        assert.equal(pending[0].signal?.aborted, true)

        await act(async () => {
          refresh.dispatchEvent(new MouseEvent('click', { bubbles: true }))
        })
        assert.equal(pending.length, 3)
        await view.unmount()
        view = undefined
        assert.equal(pending[2].signal?.aborted, true)
        await act(async () => { pending[2].resolve(response('unmounted response', 200)) })
      } finally {
        await view?.unmount()
        globalThis.fetch = originalFetch
      }
    })
  }
}
