import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { SWRConfig } from 'swr'

import { installTestDom, renderClient } from '../testing/dom-test-utils.tsx'
import { __setBrowserSessionStateForTests } from '../auth/session-store.ts'
import { useConnectedClients } from './use-connected-clients.ts'

installTestDom()
process.env.NEXT_PUBLIC_MOCK_DATA = 'false'

const client = { subject: 'sub:a', client_name: 'Claude Code', connected_at: '2027-01-15T08:00:00Z' }

/** Mounts the hook with a gateway that answers through `respond`, and lets the test move the clock. */
async function mountClients(t: test.TestContext, respond: (read: number) => Response) {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  const originalFetch = globalThis.fetch
  let reads = 0
  globalThis.fetch = async () => { reads += 1; return respond(reads) }
  function Harness() {
    const { data, error } = useConnectedClients()
    return <span>{`${data?.length ?? 'none'} ${error ? 'failed' : 'ok'}`}</span>
  }
  const view = await renderClient(<SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0 }}><Harness /></SWRConfig>)
  t.after(async () => { await view.unmount(); globalThis.fetch = originalFetch; t.mock.timers.reset() })
  return {
    text: () => view.container.textContent,
    reads: () => reads,
    wait: (ms: number) => act(async () => { t.mock.timers.tick(ms); for (let i = 0; i < 20; i += 1) await Promise.resolve() }),
  }
}

const failure = (status: number) => Response.json({ message: 'made-up failure' }, { status })

test('the client list goes on refreshing after failed reads', async (t) => {
  const page = await mountClients(t, (read) => read === 1 || read > 3 ? Response.json([client]) : failure(503))
  assert.equal(page.text(), '1 ok')
  await page.wait(10_000)
  assert.equal(page.text(), '1 failed')
  await page.wait(10_000)
  assert.equal(page.reads(), 3)
  assert.equal(page.text(), '1 failed')
  await page.wait(10_000)
  assert.equal(page.reads(), 4)
  assert.equal(page.text(), '1 ok')
  await page.wait(10_000)
  assert.ok(page.reads() >= 5, 'the ordinary refresh takes over again')
})

test('the client list is not asked for again after a refusal', async (t) => {
  const page = await mountClients(t, () => failure(403))
  assert.equal(page.text(), 'none failed')
  await page.wait(60_000)
  assert.equal(page.reads(), 1)
})
