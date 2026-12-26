import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

type Row = { id: string; name: string; status: string }
const rows: Row[] = [{ id: 'a', name: 'alpha', status: 'OK' }, { id: 'b', name: 'beta', status: 'Failed' }]

/** What Tab stops at, in order; happy-dom does not move focus on Tab itself. */
const tabStops = (root: Element) => describe([...root.querySelectorAll<HTMLElement>('a[href], button, input, [tabindex]')].filter((element) => element.tabIndex >= 0))
/** Elements as text: comparing the nodes themselves makes a failure print the whole document. */
const describe = (elements: Iterable<Element>) => [...elements].map((element) => `${element.tagName.toLowerCase()} ${element.getAttribute('aria-label') ?? element.textContent}`)
const selected = (root: Element) => [...root.querySelectorAll('[aria-selected="true"]')].map((row) => row.getAttribute('data-orbit-row'))

async function mount(withShell: boolean, props: { linked?: boolean; inspect?: false; trailing?: (row: Row) => React.ReactNode; second?: boolean; canOpen?: (row: Row) => boolean; showInspector?: boolean } = {}) {
  const [{ OrbitTable }, { ConsoleShellProvider, useConsoleShell }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('./orbit-page.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  const opened: string[] = []
  let shell: ReturnType<typeof useConsoleShell> | undefined
  function Probe() { shell = useConsoleShell(); return props.showInspector ? <section data-test-inspector>{shell.inspector}</section> : null }
  const table = (current: Row[], extra: { prefix?: string } = {}) => (
    <OrbitTable<Row>
      columns={[
        { id: 'name', label: 'Name', width: '1fr', render: (row) => row.name },
        { id: 'status', label: 'Status', width: '1fr', render: (row) => row.status },
      ]}
      rows={current}
      rowKey={(row) => `${extra.prefix ?? ''}${row.id}`}
      rowLabel={(row) => row.name}
      {...(props.linked ? { rowHref: (row: Row) => `#open-${row.id}` } : { onOpen: (row: Row) => { opened.push(row.id) } })}
      canOpen={props.canOpen}
      inspect={props.inspect}
      trailing={props.trailing}
    />
  )
  const tree = (current: Row[]) => {
    const page = <>{table(current)}{props.second ? table(current, { prefix: 'second-' }) : null}</>
    return <ShellRoute pathname="/projects">{withShell ? <ConsoleShellProvider><Probe />{page}</ConsoleShellProvider> : page}</ShellRoute>
  }
  document.body.replaceChildren()
  const view = await renderClient(tree(rows))
  // A row link that is followed counts as opening; the browser's own navigation is not wanted here.
  const followed: string[] = []
  view.container.addEventListener('click', (event) => {
    const href = (event.target as Element).closest('a')?.getAttribute('href')
    if (href && !event.defaultPrevented) { followed.push(href); event.preventDefault() }
  })
  const row = (id: string) => view.container.querySelector<HTMLElement>(`[data-orbit-row="${id}"]`)!
  const link = (id: string) => row(id).querySelector<HTMLAnchorElement>('a.orbit-tr-link')!
  return { view, row, link, opened, followed, shell: () => shell, rerender: (current: Row[]) => view.rerender(tree(current)) }
}

const fire = (element: Element, type: string, init: KeyboardEventInit | MouseEventInit = {}) =>
  act(async () => { element.dispatchEvent(type.startsWith('key') ? new window.KeyboardEvent(type, { bubbles: true, cancelable: true, ...init }) : new window.MouseEvent(type, { bubbles: true, cancelable: true, ...init })) })

test('in the console, a click selects the row and inspects it; a double-click opens it', async () => {
  const { view, row, opened, shell } = await mount(true)
  await fire(row('a'), 'click')
  assert.equal(row('a').getAttribute('aria-selected'), 'true')
  assert.ok(shell()?.inspector, 'the row inspector opens')
  assert.deepEqual(opened, [])
  await fire(row('a'), 'dblclick')
  assert.deepEqual(opened, ['a'])
  await view.unmount()
})

test('an open row inspector displays refreshed values for the same selected identity', async () => {
  const { view, row, shell, rerender, opened } = await mount(true, { showInspector: true })
  try {
    await fire(row('a'), 'click')
    const inspector = () => view.container.querySelector('[data-test-inspector]')?.textContent ?? ''
    assert.match(inspector(), /alpha.*OK/)
    const original = shell()?.inspector
    await rerender([{ ...rows[1] }, { id: 'a', name: 'alpha updated', status: 'Ready' }])
    assert.deepEqual(selected(view.container), ['a'])
    assert.match(inspector(), /alpha updated.*Ready/)
    assert.doesNotMatch(inspector(), /Failed/)
    assert.equal(shell()?.inspector, original, 'the same inspector stays open')
    assert.deepEqual(opened, [])
    await rerender([rows[1]])
    assert.match(inspector(), /Not in current list/)
    assert.match(inspector(), /alpha updated.*Ready/)
    await rerender([{ ...rows[0], status: 'Back' }, rows[1]])
    assert.doesNotMatch(inspector(), /Not in current list/)
    assert.match(inspector(), /alpha.*Back/)
    assert.deepEqual(selected(view.container), ['a'])
    await act(async () => { shell()!.setInspector(<p>Other inspector</p>) })
    await rerender([{ ...rows[0], status: 'Other status' }, rows[1]])
    assert.equal(inspector(), 'Other inspector')
    assert.deepEqual(selected(view.container), [])
  } finally { await view.unmount() }
})

test('Copy link reports missing and refused clipboard, then confirms a real copy', async () => {
  const { toast } = await import('sonner')
  const { view, row, followed } = await mount(true, { linked: true, showInspector: true })
  const clipboard = Object.getOwnPropertyDescriptor(window.navigator, 'clipboard')
  const setClipboard = (value: unknown) => Object.defineProperty(window.navigator, 'clipboard', { configurable: true, value })
  const notices: string[] = []
  const original = { error: toast.error, success: toast.success }
  toast.error = (message) => { notices.push(String(message)); return 'toast' }
  toast.success = (message) => { notices.push(String(message)); return 'toast' }
  try {
    await fire(row('a'), 'click')
    const button = [...view.container.querySelectorAll<HTMLButtonElement>('[data-test-inspector] button')].find((button) => button.textContent?.trim() === 'Copy link')!
    assert.ok(button)
    for (const unavailable of [undefined, { writeText: async () => { throw new Error('blocked') } }]) {
      setClipboard(unavailable)
      await act(async () => { button.click(); await Promise.resolve() })
      assert.equal(notices.at(-1), 'Could not copy link. Use the row link to copy its address.')
    }
    const copied: string[] = []
    setClipboard({ writeText: async (text: string) => { copied.push(text) } })
    await act(async () => { button.click(); await Promise.resolve() })
    assert.deepEqual(copied, [new URL('#open-a', window.location.href).toString()])
    assert.equal(notices.at(-1), 'Link copied')
    assert.deepEqual(followed, [], 'copy does not open a row')
  } finally {
    toast.error = original.error
    toast.success = original.success
    if (clipboard) Object.defineProperty(window.navigator, 'clipboard', clipboard)
    else Reflect.deleteProperty(window.navigator, 'clipboard')
    await view.unmount()
  }
})

test('J and K move the selection between rows', async () => {
  const { view, row } = await mount(true)
  await fire(row('a'), 'click')
  await fire(row('a'), 'keydown', { key: 'j' })
  assert.equal(row('b').getAttribute('aria-selected'), 'true')
  assert.equal(row('a').getAttribute('aria-selected'), 'false')
  await fire(row('b'), 'keydown', { key: 'k' })
  assert.equal(row('a').getAttribute('aria-selected'), 'true')
  await view.unmount()
})

test('outside the console a click still opens the row', async () => {
  const { view, row, opened } = await mount(false)
  await fire(row('b'), 'click')
  assert.deepEqual(opened, ['b'])
  await view.unmount()
})

for (const linked of [false, true]) {
  test(`each ${linked ? 'linked ' : ''}row is one tab stop, named once`, async () => {
    const { view } = await mount(true, { linked })
    assert.deepEqual(tabStops(view.container), linked ? ['a alpha', 'a beta'] : ['div alpha', 'div beta'])
    assert.equal(view.container.querySelectorAll('[aria-label="alpha"]').length, 1)
    await view.unmount()
  })
}

test('a row says whether it is selected and holds only cells', async () => {
  const { view, row } = await mount(true, { linked: true })
  assert.equal(row('a').getAttribute('aria-selected'), 'false')
  await fire(row('a'), 'click')
  assert.equal(row('a').getAttribute('aria-selected'), 'true')
  assert.equal(view.container.querySelectorAll('[role="row"][aria-pressed]').length, 0)
  assert.deepEqual([...row('a').children].map((child) => child.getAttribute('role')), ['cell', 'cell', 'cell'])
  await view.unmount()
})

test('Enter opens an unlinked row on the second press, with a modifier too', async () => {
  const { view, row, opened } = await mount(true)
  await fire(row('a'), 'keydown', { key: 'Enter' })
  assert.deepEqual(opened, [])
  await fire(row('a'), 'keydown', { key: 'Enter', ctrlKey: true })
  assert.deepEqual(opened, ['a'])
  await view.unmount()
})

test('rows that cannot be selected claim no selection, and their link stays the tab stop', async () => {
  for (const { withShell, inspect } of [{ withShell: true, inspect: false as const }, { withShell: false, inspect: undefined }]) {
    const { view, row, link, followed } = await mount(withShell, { linked: true, inspect })
    assert.equal(row('a').hasAttribute('aria-selected'), false)
    assert.deepEqual(tabStops(view.container), ['a alpha', 'a beta'])
    await fire(link('a'), 'click')
    assert.deepEqual(followed, ['#open-a'])
    await view.unmount()
  }
})

test('on a linked row Enter inspects first and opens second', async () => {
  const { view, row, link, followed, shell } = await mount(true, { linked: true })
  link('a').focus()
  const enter = new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })
  await act(async () => { link('a').dispatchEvent(enter as never) })
  assert.equal(enter.defaultPrevented, true, 'the browser adds no click of its own')
  assert.equal(row('a').getAttribute('aria-selected'), 'true')
  assert.ok(shell()?.inspector)
  assert.deepEqual(followed, [])
  await fire(link('a'), 'keydown', { key: 'Enter' })
  assert.deepEqual(followed, ['#open-a'], 'opened once')
  await view.unmount()
})

test('a held Enter only inspects the row', async () => {
  for (const linked of [false, true]) {
    const { view, row, link, opened, followed } = await mount(true, { linked })
    const stop = linked ? link('a') : row('a')
    await fire(stop, 'keydown', { key: 'Enter' })
    await fire(stop, 'keydown', { key: 'Enter', repeat: true })
    assert.equal(row('a').getAttribute('aria-selected'), 'true')
    assert.deepEqual([...opened, ...followed], [], linked ? 'linked' : 'unlinked')
    await fire(stop, 'keydown', { key: 'Enter' })
    assert.equal([...opened, ...followed].length, 1)
    await view.unmount()
  }
})

test('Enter with a modifier is left to the browser, which opens the link in a new tab', async () => {
  const { view, row, link } = await mount(true, { linked: true })
  for (const modifier of ['ctrlKey', 'metaKey', 'shiftKey']) {
    const event = new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, [modifier]: true })
    await act(async () => { link('a').dispatchEvent(event as never) })
    assert.equal(event.defaultPrevented, false, modifier)
    assert.equal(row('a').getAttribute('aria-selected'), 'false', modifier)
  }
  await view.unmount()
})

test('J, K and the arrows move focus between linked rows and stop at the ends', async () => {
  const { view, row, link } = await mount(true, { linked: true })
  await fire(link('a'), 'click')
  link('a').focus()
  for (const [key, id] of [['j', 'b'], ['ArrowDown', 'b'], ['k', 'a'], ['ArrowUp', 'a'], ['ArrowDown', 'b']]) {
    await fire(document.activeElement!, 'keydown', { key })
    assert.equal(document.activeElement === link(id), true, `${key} must reach ${id}`)
    assert.equal(row(id).getAttribute('aria-selected'), 'true')
  }
  await view.unmount()
})

test("the shell's Ctrl+J and Cmd+J pass through a focused row", async () => {
  for (const linked of [false, true]) {
    const { view, row, link } = await mount(true, { linked })
    for (const modifier of ['ctrlKey', 'metaKey']) {
      const event = new window.KeyboardEvent('keydown', { key: 'j', bubbles: true, cancelable: true, [modifier]: true })
      await act(async () => { (linked ? link('a') : row('a')).dispatchEvent(event as never) })
      assert.equal(event.defaultPrevented, false)
      assert.equal(row('b').getAttribute('aria-selected'), 'false')
    }
    await view.unmount()
  }
})

test('controls in a row keep their own tab stops and keys', async () => {
  const pressed: string[] = []
  const { view, row } = await mount(true, { linked: true, trailing: (item) => <button type="button" onClick={() => pressed.push(item.id)}>Edit {item.name}</button> })
  const edit = row('a').querySelector('button')!
  assert.deepEqual(tabStops(view.container), ['a alpha', 'button Edit alpha', 'a beta', 'button Edit beta'])
  await fire(edit, 'keydown', { key: 'Enter' })
  await fire(edit, 'keydown', { key: 'j' })
  await fire(edit, 'click')
  assert.deepEqual(pressed, ['a'])
  assert.deepEqual(selected(view.container), [])
  await view.unmount()
})

test('closing the inspector lets the row go, and the next click selects it again', async () => {
  const { view, row, shell } = await mount(true)
  await fire(row('a'), 'click')
  await act(async () => { shell()!.setInspector(null) })
  assert.equal(row('a').getAttribute('aria-selected'), 'false')
  await fire(row('a'), 'click')
  assert.equal(row('a').getAttribute('aria-selected'), 'true')
  assert.ok(shell()?.inspector)
  await view.unmount()
})

test('a row is let go when another table or surface takes the inspector', async () => {
  const { view, row, shell } = await mount(true, { second: true })
  await fire(row('a'), 'click')
  await fire(row('second-b'), 'click')
  assert.deepEqual(selected(view.container), ['second-b'])
  await act(async () => { shell()!.setInspector(<p>A server on the map</p>) })
  assert.deepEqual(selected(view.container), [])
  await view.unmount()
})

test('a row that may not open is still selected and inspected, without a way in', async () => {
  const { renderToStaticMarkup } = await import('react-dom/server')
  const { view, row, opened, shell } = await mount(true, { canOpen: ({ id }) => id === 'b' })
  const inspector = () => renderToStaticMarkup(<>{shell()?.inspector}</>)
  await fire(row('a'), 'click')
  assert.deepEqual(selected(view.container), ['a'])
  assert.match(inspector(), /Status/)
  assert.doesNotMatch(inspector(), />Open</)
  await fire(row('a'), 'keydown', { key: 'Enter' })
  await fire(row('a'), 'dblclick')
  assert.deepEqual(opened, [])
  assert.equal(row('a').querySelector('.orbit-row-open'), null)
  await fire(row('a'), 'keydown', { key: 'j' })
  assert.deepEqual(selected(view.container), ['b'])
  assert.match(inspector(), />Open</)
  await fire(row('b'), 'keydown', { key: 'Enter' })
  assert.deepEqual(opened, ['b'])
  await view.unmount()
})

test('outside the console, a row that may not open takes no focus, click or pointer', async () => {
  const { view, row, opened } = await mount(false, { canOpen: ({ id }) => id === 'b' })
  for (const id of ['a', 'b']) { await fire(row(id), 'click'); await fire(row(id), 'keydown', { key: 'Enter' }) }
  assert.deepEqual(opened, ['b', 'b'])
  assert.deepEqual([row('a'), row('b')].map((element) => [element.getAttribute('tabindex'), element.style.cursor]), [[null, 'default'], ['0', '']])
  await view.unmount()
})
