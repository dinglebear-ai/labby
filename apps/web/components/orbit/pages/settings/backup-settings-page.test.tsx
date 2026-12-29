import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'
import { installTestDom } from '@/lib/testing/dom-install'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

test('backup requests can be cancelled and existing bundles checked without a download', async t => {
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { BackupSettingsPage } = await import('./backup-settings-page')
  const calls: string[] = []
  t.mock.method(globalThis, 'fetch', async (_url: unknown, init: RequestInit) => {
    const { action, params } = JSON.parse(String(init.body))
    calls.push(action)
    if (action === 'settings.suggest') return Response.json({ choices: [] })
    if (action === 'backups.check') {
      assert.deepEqual(params, { name: 'saved' })
      return Response.json({ ok: true, name: 'saved', says: 'All files verified' })
    }
    return Response.json({
      ready: true, folder: '/private', requested_at: action === 'backups.request' ? 'today' : null,
      backups: [{ name: 'saved', path: '/private/saved', complete: true, restore: [{ says: 'Stop Labby' }] }],
      take_elsewhere: [{ says: 'Encrypt first' }],
    })
  })
  const view = await renderClient(<BackupSettingsPage />)
  t.after(view.unmount)
  for (const label of ['Request backup', 'Cancel request', 'Check backup']) {
    const button = [...view.container.querySelectorAll('button')].find(item => item.textContent === label)
    assert.ok(button)
    await act(async () => button.click())
  }
  assert.match(view.container.textContent ?? '', /All files verified.*Stop Labby.*Encrypt first/)
  assert.equal(view.container.querySelector('[download]'), null)
  assert.deepEqual(calls.filter(action => action.startsWith('backups.')), ['backups.list', 'backups.request', 'backups.cancel', 'backups.check'])
})

test('credentials render only metadata and require confirmation before removal', async t => {
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { CredentialsSettingsPage } = await import('./credentials-settings-page')
  const calls: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: unknown, init: RequestInit) => {
    if (String(url).includes('/gateway/oauth/clear')) {
      calls.push(String(url).split('/gateway/')[1])
      return Response.json({ ok: true })
    }
    calls.push(JSON.parse(String(init.body)).action)
    return Response.json({ credentials: [{
      id: 'one', name: 'Calendar', owner: 'Alex', state: 'ok', used_by: ['Planner'], value: 'must never render',
      remove: { service: 'gateway', action: 'gateway.oauth.clear', params: { upstream: 'Planner' }, says: 'Planner will need a new sign-in' },
    }] })
  })
  const view = await renderClient(<CredentialsSettingsPage />)
  t.after(view.unmount)
  assert.match(view.container.textContent ?? '', /Calendar.*Alex.*Planner/)
  assert.doesNotMatch(view.container.textContent ?? '', /must never render/)
  await act(async () => view.container.querySelector('button')!.click())
  assert.match(document.body.textContent ?? '', /Planner will need a new sign-in/)
  assert.deepEqual(calls, ['credentials.list'])
  const remove = [...document.querySelectorAll<HTMLButtonElement>('[role=alertdialog] button')].find(button => button.textContent === 'Remove')
  assert.ok(remove)
  await act(async () => remove.click())
  assert.deepEqual(calls, ['credentials.list', 'oauth/clear?upstream=Planner&confirm=true', 'credentials.list'])
})
