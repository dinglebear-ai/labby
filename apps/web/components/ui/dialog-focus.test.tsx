import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { installTestDom } from '../../lib/testing/dom-install.ts'

// Radix resolves its DOM shims at module load, so the window comes first.
const testWindow = installTestDom()
for (const key of ['NodeFilter', 'HTMLInputElement'] as const) {
  Object.defineProperty(globalThis, key, { configurable: true, value: testWindow[key] })
}

const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)) })
const byText = (text: string) => [...document.querySelectorAll<HTMLElement>('button,[role="menuitem"]')].find((node) => node.textContent?.trim() === text)

async function press(text: string) {
  const target = byText(text)
  assert.ok(target, `missing ${text}`)
  await act(async () => {
    target.focus()
    target.click()
  })
  await settle()
}

async function escape() {
  await act(async () => {
    document.activeElement?.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
  })
  await settle()
}

async function load() {
  document.body.replaceChildren()
  const [dialog, alert, menu, { renderClient }] = await Promise.all([
    import('./dialog'), import('./alert-dialog'), import('./dropdown-menu'), import('../../lib/testing/dom-test-utils.tsx'),
  ])
  return { ...dialog, ...alert, ...menu, renderClient }
}

test('a dialog opened from page state returns focus to the button that opened it', async () => {
  const { Dialog, DialogContent, DialogTitle, DialogDescription, renderClient } = await load()
  function Page() {
    const [open, setOpen] = React.useState(false)
    return <>
      <button>First</button>
      <button onClick={() => setOpen(true)}>Open</button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription><input autoFocus aria-label="Name" /></DialogContent>
      </Dialog>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    for (let round = 0; round < 2; round++) {
      await press('Open')
      assert.equal(document.activeElement?.getAttribute('aria-label'), 'Name')
      await escape()
      assert.equal(document.querySelector('[role="dialog"]'), null)
      assert.equal(document.activeElement?.textContent, 'Open')
    }
  } finally { await view.unmount() }
})

test('a dialog that unmounts as it closes still returns focus', async () => {
  const { Dialog, DialogContent, DialogTitle, DialogDescription, renderClient } = await load()
  function Page() {
    const [open, setOpen] = React.useState(false)
    return <>
      <button onClick={() => setOpen(true)}>Open</button>
      {open ? <Dialog open onOpenChange={setOpen}><DialogContent><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription></DialogContent></Dialog> : null}
    </>
  }
  const view = await renderClient(<Page />)
  try {
    await press('Open')
    await escape()
    assert.equal(document.activeElement?.textContent, 'Open')
  } finally { await view.unmount() }
})

test('an alert dialog opened from a row menu returns focus to the menu button', async () => {
  const { AlertDialog, AlertDialogContent, AlertDialogTitle, AlertDialogDescription, AlertDialogCancel, DropdownMenu, DropdownMenuTrigger, DropdownMenuContent, DropdownMenuItem, renderClient } = await load()
  function Page() {
    const [open, setOpen] = React.useState(false)
    return <>
      <DropdownMenu>
        <DropdownMenuTrigger>Actions</DropdownMenuTrigger>
        <DropdownMenuContent><DropdownMenuItem onClick={() => setOpen(true)}>Remove</DropdownMenuItem></DropdownMenuContent>
      </DropdownMenu>
      <AlertDialog open={open} onOpenChange={setOpen}>
        <AlertDialogContent><AlertDialogTitle>Remove?</AlertDialogTitle><AlertDialogDescription>Body</AlertDialogDescription><AlertDialogCancel>Cancel</AlertDialogCancel></AlertDialogContent>
      </AlertDialog>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    await act(async () => {
      byText('Actions')!.focus()
      byText('Actions')!.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }))
    })
    await settle()
    await press('Remove')
    assert.ok(document.querySelector('[role="alertdialog"]'))
    await press('Cancel')
    assert.equal(document.querySelector('[role="alertdialog"]'), null)
    assert.equal(document.activeElement?.textContent, 'Actions')
  } finally { await view.unmount() }
})

test('a caller that prevents the default owns focus, and focus that moved on is left alone', async () => {
  const { Dialog, DialogContent, DialogTitle, DialogDescription, renderClient } = await load()
  let onClose: (event: Event) => void = () => {}
  function Page() {
    const [open, setOpen] = React.useState(false)
    return <>
      <button onClick={() => setOpen(true)}>Open</button>
      <button>Elsewhere</button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent onCloseAutoFocus={(event) => onClose(event)}><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription></DialogContent>
      </Dialog>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    onClose = (event) => event.preventDefault()
    await press('Open')
    await escape()
    assert.equal(document.activeElement === document.body, true)

    onClose = () => byText('Elsewhere')?.focus()
    await press('Open')
    await escape()
    assert.equal(document.activeElement?.textContent, 'Elsewhere')
  } finally { await view.unmount() }
})

test('an opener that is gone is skipped, and a real trigger still gets focus back', async () => {
  const { Dialog, DialogTrigger, DialogContent, DialogTitle, DialogDescription, renderClient } = await load()
  function Page() {
    const [open, setOpen] = React.useState(false)
    return <>
      {open ? null : <button onClick={() => setOpen(true)}>Row</button>}
      <Dialog open={open} onOpenChange={() => {}}><DialogContent><DialogTitle>Row dialog</DialogTitle><DialogDescription>Body</DialogDescription><button onClick={() => setOpen(false)}>Done</button></DialogContent></Dialog>
      <Dialog><DialogTrigger>Trigger</DialogTrigger><DialogContent><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription></DialogContent></Dialog>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    await press('Row')
    await press('Done')
    assert.equal(document.querySelector('[role="dialog"]'), null)
    assert.equal(document.activeElement === document.body, true)
    await press('Trigger')
    await escape()
    assert.equal(document.activeElement?.textContent, 'Trigger')
  } finally { await view.unmount() }
})

test('a sheet opened from page state returns focus too', async () => {
  const { renderClient } = await load()
  const { Sheet, SheetContent, SheetTitle, SheetDescription } = await import('./sheet')
  function Page() {
    const [open, setOpen] = React.useState(false)
    return <>
      <button onClick={() => setOpen(true)}>Open</button>
      <Sheet open={open} onOpenChange={setOpen}><SheetContent><SheetTitle>Title</SheetTitle><SheetDescription>Body</SheetDescription></SheetContent></Sheet>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    await press('Open')
    await escape()
    assert.equal(document.querySelector('[role="dialog"]'), null)
    assert.equal(document.activeElement?.textContent, 'Open')
  } finally { await view.unmount() }
})
