import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { installTestDom } from '../../lib/testing/dom-install.ts'

// Radix resolves its DOM shims at module load, so the window comes first.
const testWindow = installTestDom()
for (const key of ['NodeFilter', 'HTMLInputElement', 'CSS'] as const) {
  Object.defineProperty(globalThis, key, { configurable: true, value: testWindow[key] })
}

const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)) })
const byText = (text: string) => [...document.querySelectorAll<HTMLElement>('button,[role="menuitem"]')].find((node) => node.textContent?.trim() === text)

// Body text can equal a lone button's text, so compare the element itself.
function assertFocused(text: string) {
  const target = byText(text)
  assert.ok(target, `missing ${text}`)
  assert.equal(document.activeElement === target, true, `focus is on ${document.activeElement?.tagName}, not on ${text}`)
}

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
      assert.equal(document.querySelector('[role="dialog"]') === null, true)
      assertFocused('Open')
    }
  } finally { await view.unmount() }
})

test('Escape during IME composition leaves the dialog open until a fresh Escape', async () => {
  const { Dialog, DialogContent, DialogTitle, DialogDescription, renderClient } = await load()
  function Page() {
    const [open, setOpen] = React.useState(false)
    return <>
      <button onClick={() => setOpen(true)}>Open</button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription><input autoFocus aria-label="Name" /></DialogContent>
      </Dialog>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    await press('Open')
    for (const extra of [{ isComposing: true }, { keyCode: 229 }]) {
      await act(async () => {
        const event = new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
        for (const [name, value] of Object.entries(extra)) Object.defineProperty(event, name, { value })
        document.activeElement?.dispatchEvent(event)
      })
      await settle()
      assert.ok(document.querySelector('[role="dialog"]'), 'composing Escape does not close the dialog')
      assert.equal(document.activeElement?.getAttribute('aria-label'), 'Name')
    }
    await escape()
    assert.equal(document.querySelector('[role="dialog"]'), null)
    assertFocused('Open')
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
    assertFocused('Open')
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
    assert.equal(document.querySelector('[role="alertdialog"]') === null, true)
    assertFocused('Actions')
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
    assertFocused('Elsewhere')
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
    assert.equal(document.querySelector('[role="dialog"]') === null, true)
    assert.equal(document.activeElement === document.body, true)
    await press('Trigger')
    await escape()
    assertFocused('Trigger')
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
    assert.equal(document.querySelector('[role="dialog"]') === null, true)
    assertFocused('Open')
  } finally { await view.unmount() }
})

test('a dialog opened from another dialog that closes returns focus to where the first one was opened', async () => {
  const { Dialog, DialogContent, DialogTitle, DialogDescription, renderClient } = await load()
  const { Sheet, SheetContent, SheetTitle, SheetDescription } = await import('./sheet')
  function Page() {
    const [step, setStep] = React.useState<'details' | 'reader' | null>(null)
    return <>
      <button>First</button>
      <button onClick={() => setStep('details')}>Details</button>
      <Dialog open={step === 'details'} onOpenChange={(open) => { if (!open) setStep(null) }}><DialogContent><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription><button onClick={() => setStep('reader')}>Read</button></DialogContent></Dialog>
      <Sheet open={step === 'reader'} onOpenChange={(open) => { if (!open) setStep(null) }}><SheetContent><SheetTitle>Title</SheetTitle><SheetDescription>Body</SheetDescription></SheetContent></Sheet>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    await press('Details')
    await press('Read')
    assert.equal(byText('Read') === undefined, true)
    assert.equal(document.querySelector('[role="dialog"]')?.contains(document.activeElement), true)
    await escape()
    assert.equal(document.querySelector('[role="dialog"]') === null, true)
    assertFocused('Details')
  } finally { await view.unmount() }
})

test('the same holds while the first dialog is still playing its exit animation', async () => {
  const { Dialog, DialogContent, DialogTitle, DialogDescription, renderClient } = await load()
  const style = document.head.appendChild(document.createElement('style'))
  style.textContent = '#details[data-state="open"] { animation-name: enter; } #details[data-state="closed"] { animation-name: exit; }'
  function Page() {
    const [step, setStep] = React.useState<'details' | 'reader' | null>(null)
    return <>
      <button>First</button>
      <button onClick={() => setStep('details')}>Details</button>
      <Dialog open={step === 'details'} onOpenChange={() => {}}><DialogContent id="details"><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription><button onClick={() => setStep('reader')}>Read</button></DialogContent></Dialog>
      <Dialog open={step === 'reader'} onOpenChange={(open) => { if (!open) setStep(null) }}><DialogContent id="reader"><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription><button>Inside</button></DialogContent></Dialog>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    await press('Details')
    await press('Read')
    const leaving = document.getElementById('details')
    assert.equal(leaving !== null, true, 'the first dialog is still leaving')
    assertFocused('Inside')
    const finished = Object.assign(new window.Event('animationend', { bubbles: true }), { animationName: 'exit' })
    await act(async () => { leaving!.dispatchEvent(finished) })
    await settle()
    assert.equal(document.getElementById('details') === null, true)
    assertFocused('Inside')
    await escape()
    assert.equal(document.getElementById('reader') === null, true)
    assertFocused('Details')
  } finally {
    await view.unmount()
    style.remove()
  }
})

test('a confirmation over an open dialog returns focus into that dialog, which then returns its own', async () => {
  const { Dialog, DialogContent, DialogTitle, DialogDescription, AlertDialog, AlertDialogContent, AlertDialogTitle, AlertDialogDescription, AlertDialogCancel, renderClient } = await load()
  function Page() {
    const [open, setOpen] = React.useState(false)
    const [confirming, setConfirming] = React.useState(false)
    return <>
      <button>First</button>
      <button onClick={() => setOpen(true)}>Edit</button>
      <Dialog open={open} onOpenChange={setOpen}><DialogContent><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription><button>Save</button><button onClick={() => setConfirming(true)}>Discard</button></DialogContent></Dialog>
      <AlertDialog open={confirming} onOpenChange={setConfirming}><AlertDialogContent><AlertDialogTitle>Discard?</AlertDialogTitle><AlertDialogDescription>Body</AlertDialogDescription><AlertDialogCancel>Keep</AlertDialogCancel><button onClick={() => { setConfirming(false); setOpen(false) }}>Drop both</button></AlertDialogContent></AlertDialog>
    </>
  }
  const view = await renderClient(<Page />)
  try {
    await press('Edit')
    await press('Discard')
    await press('Keep')
    assertFocused('Discard')
    await press('Discard')
    await press('Drop both')
    assert.equal(document.querySelector('[role="dialog"],[role="alertdialog"]') === null, true)
    assertFocused('Edit')
  } finally { await view.unmount() }
})

test('under StrictMode an open dialog keeps focus, and closing it returns focus', async () => {
  const { Dialog, DialogContent, DialogTitle, DialogDescription, renderClient } = await load()
  let openerFocused = 0
  function Page() {
    const [open, setOpen] = React.useState(false)
    return <>
      <button>First</button>
      <button onFocus={() => { openerFocused++ }} onClick={() => setOpen(true)}>Open</button>
      <Dialog open={open} onOpenChange={setOpen}><DialogContent><DialogTitle>Title</DialogTitle><DialogDescription>Body</DialogDescription><button>Inside</button></DialogContent></Dialog>
    </>
  }
  const view = await renderClient(<React.StrictMode><Page /></React.StrictMode>)
  try {
    await press('Open')
    assertFocused('Inside')
    assert.equal(openerFocused, 1)
    await escape()
    assertFocused('Open')
    assert.equal(openerFocused, 2)
  } finally { await view.unmount() }
})
