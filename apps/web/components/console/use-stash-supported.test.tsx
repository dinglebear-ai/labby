import assert from 'node:assert/strict'
import test from 'node:test'
import React from 'react'

import type { AuthoritySnapshot } from '@/lib/auth/authority.ts'
import { __setBrowserSessionStateForTests } from '@/lib/auth/session-store.ts'
import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

const authority: AuthoritySnapshot = {
  schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1',
  activeOwner: { kind: 'personal', id: 'principal-1' },
  teams: [], projects: [], capabilities: ['scope.read'], generation: 1,
}

const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

async function probe(status: number): Promise<boolean> {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', authority })
  globalThis.fetch = (async () => Response.json({ message: 'nope' }, { status })) as typeof globalThis.fetch
  const [{ useStashSupported }, { renderClient }] = await Promise.all([
    import('./use-stash-supported.ts'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  let seen = true
  function Probe() {
    seen = useStashSupported(authority)
    return null
  }
  const view = await renderClient(<Probe />)
  for (let attempt = 0; attempt < 20; attempt += 1) await new Promise((resolve) => setTimeout(resolve, 5))
  await view.unmount()
  return seen
}

test('an explicit 404 from the stash probe hides Stash', async () => {
  assert.equal(await probe(404), false)
})

test('any other probe failure keeps Stash visible', async () => {
  assert.equal(await probe(500), true)
})
