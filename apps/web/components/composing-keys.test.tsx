import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act, useState } from 'react'
import { installTestDom } from '../lib/testing/dom-install.ts'
import type { WorkflowPlan } from './snippets/workflow-model.ts'

// Radix looks for a document when its modules are first evaluated.
const window = installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement', 'ResizeObserver'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name] })

// A browser marks such a key with either sign, or with both.
const COMPOSING = [{ isComposing: true, keyCode: 229 }, { isComposing: true }, { keyCode: 229 }]

async function render(element: React.ReactElement) {
  const { renderClient } = await import('../lib/testing/dom-test-utils.tsx')
  return renderClient(element)
}

const labelled = (label: string) => document.querySelector<HTMLInputElement>(`[aria-label="${label}"]`)!

async function type(field: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(field, value)
    field.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
  })
}

async function press(field: Element, key: string, init: { isComposing?: boolean; keyCode?: number } = {}) {
  await act(async () => { field.dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key, ...init }) as unknown as Event) })
}

test('the palette adds a server on Enter, not on a composing Enter', async () => {
  const { PaletteAddServer } = await import('./palette/palette-add-server.tsx')
  const added: unknown[] = []
  const view = await render(<PaletteAddServer isSubmitting={false} onSubmit={(input) => { added.push(input) }}/>)
  try {
    const field = labelled('Command or endpoint')
    await type(field, 'uvx my-mcp-server')
    for (const init of COMPOSING) await press(field, 'Enter', init)
    assert.equal(added.length, 0)
    await press(field, 'Enter')
    assert.equal(added.length, 1)
  } finally { await view.unmount() }
})

test('the connect dialog probes on Enter, not on a composing Enter', async () => {
  const { upstreamOauthApi } = await import('../lib/api/upstream-oauth-client.ts')
  const { ConnectUpstreamDialog } = await import('./upstream-oauth/connect-upstream-dialog.tsx')
  const original = upstreamOauthApi.probe
  const probed: string[] = []
  upstreamOauthApi.probe = async (url) => { probed.push(url); throw new Error('no answer') }
  const view = await render(<ConnectUpstreamDialog open onOpenChange={() => {}} onConnected={() => {}}/>)
  try {
    const field = document.querySelector<HTMLInputElement>('#upstream-url')!
    await type(field, 'https://例え.example/mcp')
    for (const init of COMPOSING) await press(field, 'Enter', init)
    assert.deepEqual(probed, [])
    await press(field, 'Enter')
    assert.deepEqual(probed, ['https://例え.example/mcp'])
  } finally { await view.unmount(); upstreamOauthApi.probe = original }
})

test('a workflow step takes its name and dependencies on Enter, not on a composing Enter', async () => {
  const { WorkflowStepEditor } = await import('./snippets/workflow-step-editor.tsx')
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async () => Response.json({ input_schema: { type: 'object', properties: {} } })) as typeof fetch
  let plan: WorkflowPlan = { version: 1, steps: ['first', 'second'].map((id) => ({ id, tool: 'host::status', mapping: {}, dependsOn: [] })) }
  function Harness() {
    const [current, setCurrent] = useState(plan)
    return <WorkflowStepEditor plan={current} onChange={(next) => { plan = next; setCurrent(next) }} inputs={{}} onInputsChange={() => {}} schemas={{}} onSchema={() => {}} onValidationError={() => {}} onInputSchema={() => {}}/>
  }
  const view = await render(<Harness/>)
  try {
    const dependencies = document.querySelector<HTMLInputElement>('#dependencies-second')!
    await act(async () => dependencies.focus())
    await type(dependencies, 'first')
    for (const init of COMPOSING) await press(dependencies, 'Enter', init)
    assert.deepEqual(plan.steps[1].dependsOn, [])
    await press(dependencies, 'Enter')
    assert.deepEqual(plan.steps[1].dependsOn, ['first'])

    const name = document.querySelector<HTMLInputElement>('#step-name-0')!
    await type(name, 'renamed')
    for (const init of COMPOSING) await press(name, 'Enter', init)
    assert.equal(plan.steps[0].id, 'first')
    await press(name, 'Enter')
    assert.equal(plan.steps[0].id, 'renamed')
  } finally { await view.unmount(); globalThis.fetch = originalFetch }
})

test('the artifact composer takes a tag and a name on their keys, not while composing', async () => {
  const { ArtifactComposer } = await import('./library/artifact-composer.tsx')
  const view = await render(<ArtifactComposer/>)
  try {
    await act(async () => labelled('Show artifact metadata').click())
    const tag = labelled('Add a tag')
    await type(tag, 'にほん')
    for (const init of COMPOSING) for (const key of ['Enter', ' ', ',']) await press(tag, key, init)
    assert.ok(!labelled('Remove tag にほん'))
    assert.equal(tag.value, 'にほん')
    await press(tag, 'Enter')
    assert.ok(labelled('Remove tag にほん'))

    await act(async () => { labelled('Show artifact metadata').dispatchEvent(new window.MouseEvent('dblclick', { bubbles: true }) as unknown as Event) })
    for (const init of COMPOSING) for (const key of ['Enter', 'Escape']) await press(labelled('Artifact name'), key, init)
    assert.ok(labelled('Artifact name'))
    await press(labelled('Artifact name'), 'Enter')
    assert.ok(!labelled('Artifact name'))
  } finally { await view.unmount() }
})

test('Tab indents the artifact content, not while composing', async () => {
  const { ArtifactComposer } = await import('./library/artifact-composer.tsx')
  const view = await render(<ArtifactComposer/>)
  try {
    const content = document.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')!
    const before = content.value
    for (const init of COMPOSING) await press(content, 'Tab', init)
    assert.equal(content.value, before)
    await press(content, 'Tab')
    assert.equal(content.value.length, before.length + 2)
  } finally { await view.unmount() }
})

test('the command palette demo picks a result on Enter, not on a composing key', async () => {
  const { CommandPaletteDemo } = await import('./design-system/command-palette-demo.tsx')
  const view = await render(<CommandPaletteDemo/>)
  try {
    const field = () => document.querySelector('input')
    for (const init of COMPOSING) for (const key of ['Enter', 'Escape']) await press(field()!, key, init)
    assert.ok(field())
    await press(field()!, 'Enter')
    assert.ok(!field())
  } finally { await view.unmount() }
})

test('Escape closes a dialog, alert dialog, sheet, drawer and popover, not while composing', async () => {
  const [dialog, alert, sheet, drawer, popover] = await Promise.all([import('./ui/dialog.tsx'), import('./ui/alert-dialog.tsx'), import('./ui/sheet.tsx'), import('./ui/drawer.tsx'), import('./ui/popover.tsx')])
  const field = <input aria-label="Name"/>
  const layers: Record<string, (open: boolean, onOpenChange: (open: boolean) => void, onEscapeKeyDown: () => void) => React.ReactElement> = {
    dialog: (open, onOpenChange, onEscapeKeyDown) => <dialog.Dialog open={open} onOpenChange={onOpenChange}><dialog.DialogContent onEscapeKeyDown={onEscapeKeyDown}><dialog.DialogTitle>Title</dialog.DialogTitle><dialog.DialogDescription>Body</dialog.DialogDescription>{field}</dialog.DialogContent></dialog.Dialog>,
    'alert dialog': (open, onOpenChange, onEscapeKeyDown) => <alert.AlertDialog open={open} onOpenChange={onOpenChange}><alert.AlertDialogContent onEscapeKeyDown={onEscapeKeyDown}><alert.AlertDialogTitle>Title</alert.AlertDialogTitle><alert.AlertDialogDescription>Body</alert.AlertDialogDescription>{field}</alert.AlertDialogContent></alert.AlertDialog>,
    sheet: (open, onOpenChange, onEscapeKeyDown) => <sheet.Sheet open={open} onOpenChange={onOpenChange}><sheet.SheetContent onEscapeKeyDown={onEscapeKeyDown}><sheet.SheetTitle>Title</sheet.SheetTitle><sheet.SheetDescription>Body</sheet.SheetDescription>{field}</sheet.SheetContent></sheet.Sheet>,
    drawer: (open, onOpenChange, onEscapeKeyDown) => <drawer.Drawer open={open} onOpenChange={onOpenChange}><drawer.DrawerContent onEscapeKeyDown={onEscapeKeyDown}><drawer.DrawerTitle>Title</drawer.DrawerTitle><drawer.DrawerDescription>Body</drawer.DrawerDescription>{field}</drawer.DrawerContent></drawer.Drawer>,
    popover: (open, onOpenChange, onEscapeKeyDown) => <popover.Popover open={open} onOpenChange={onOpenChange}><popover.PopoverTrigger>Open</popover.PopoverTrigger><popover.PopoverContent onEscapeKeyDown={onEscapeKeyDown}>{field}</popover.PopoverContent></popover.Popover>,
  }
  const closedWhileComposing: string[] = []
  for (const [name, layer] of Object.entries(layers)) {
    const changes: boolean[] = []
    let asked = 0
    const view = await render(layer(true, (open) => { changes.push(open) }, () => { asked++ }))
    try {
      for (const init of COMPOSING) await press(labelled('Name'), 'Escape', init)
      if (changes.length || asked) { closedWhileComposing.push(name); continue }
      await press(labelled('Name'), 'Escape')
      assert.deepEqual(changes, [false], name)
      assert.equal(asked, 1, `${name} still tells its caller`)
    } finally { await view.unmount() }
  }
  assert.deepEqual(closedWhileComposing, [])
})

test('the exposure policy takes a pattern on Enter, not on a composing Enter', async () => {
  const { ExposurePolicyEditor } = await import('./gateway/exposure-policy-editor.tsx')
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async () => Response.json({ config: {} })) as typeof fetch
  const view = await render(<ExposurePolicyEditor gateway={{ id: 'one', name: 'one' } as never}/>)
  const field = () => labelled('Allowlist pattern')
  try {
    for (let left = 100; left && !document.querySelector('[role="switch"]'); left--) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
    await act(async () => document.querySelector<HTMLElement>('[role="switch"]')!.click())
    await type(field()!, 'にほん_*')
    for (const init of COMPOSING) await press(field()!, 'Enter', init)
    assert.equal(field()!.value, 'にほん_*')
    await press(field()!, 'Enter')
    assert.equal(field()!.value, '')
  } finally { await view.unmount(); globalThis.fetch = originalFetch }
})
