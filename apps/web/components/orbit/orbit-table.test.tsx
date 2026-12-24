import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()

type Row = { id: string; name: string; status: string }
const rows: Row[] = [{ id: 'a', name: 'alpha', status: 'OK' }, { id: 'b', name: 'beta', status: 'Failed' }]

async function mount(withShell: boolean) {
  const [{ OrbitTable }, { ConsoleShellProvider, useConsoleShell }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('./orbit-page.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  const opened: string[] = []
  let shell: ReturnType<typeof useConsoleShell> | undefined
  function Probe() { shell = useConsoleShell(); return null }
  const table = (
    <OrbitTable<Row>
      columns={[
        { id: 'name', label: 'Name', width: '1fr', render: (row) => row.name },
        { id: 'status', label: 'Status', width: '1fr', render: (row) => row.status },
      ]}
      rows={rows}
      rowKey={(row) => row.id}
      rowLabel={(row) => row.name}
      onOpen={(row) => opened.push(row.id)}
    />
  )
  document.body.replaceChildren()
  const view = await renderClient(<ShellRoute pathname="/projects">{withShell ? <ConsoleShellProvider><Probe />{table}</ConsoleShellProvider> : table}</ShellRoute>)
  const row = (id: string) => view.container.querySelector<HTMLElement>(`[data-orbit-row="${id}"]`)!
  return { view, row, opened, shell: () => shell }
}

const fire = (element: Element, type: string, init: KeyboardEventInit | MouseEventInit = {}) =>
  act(async () => { element.dispatchEvent(type.startsWith('key') ? new window.KeyboardEvent(type, { bubbles: true, ...init }) : new window.MouseEvent(type, { bubbles: true, ...init })) })

test('in the console, a click selects the row and inspects it; a double-click opens it', async () => {
  const { view, row, opened, shell } = await mount(true)
  await fire(row('a'), 'click')
  assert.equal(row('a').getAttribute('aria-pressed'), 'true')
  assert.ok(shell()?.inspector, 'the row inspector opens')
  assert.deepEqual(opened, [])
  await fire(row('a'), 'dblclick')
  assert.deepEqual(opened, ['a'])
  await view.unmount()
})

test('J and K move the selection between rows', async () => {
  const { view, row } = await mount(true)
  await fire(row('a'), 'click')
  await fire(row('a'), 'keydown', { key: 'j' })
  assert.equal(row('b').getAttribute('aria-pressed'), 'true')
  assert.equal(row('a').getAttribute('aria-pressed'), 'false')
  await fire(row('b'), 'keydown', { key: 'k' })
  assert.equal(row('a').getAttribute('aria-pressed'), 'true')
  await view.unmount()
})

test('outside the console a click still opens the row', async () => {
  const { view, row, opened } = await mount(false)
  await fire(row('b'), 'click')
  assert.deepEqual(opened, ['b'])
  await view.unmount()
})
