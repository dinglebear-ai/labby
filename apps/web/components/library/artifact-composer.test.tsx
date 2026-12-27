import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '@/lib/testing/dom-install'
import { renderToStaticMarkup } from 'react-dom/server'
import { __setBrowserSessionStateForTests, getBrowserSessionContextIdentity } from '@/lib/auth/session-store'
import type { WebMcpTool } from './create-page-webmcp'

// Radix resolves its layout-effect shim when its modules are first evaluated, so a
// document must exist before the composer (and its portal-based menus) is imported;
// otherwise the actions menu reports open but never mounts its content.
installTestDom()
let ArtifactComposer: typeof import('./artifact-composer').ArtifactComposer
let createArtifactDownload: typeof import('./artifact-composer').createArtifactDownload
let createDraftStorageKey: typeof import('./artifact-composer').createDraftStorageKey
let draftMayContainCredential: typeof import('./artifact-composer').draftMayContainCredential
let renderClient: typeof import('@/lib/testing/dom-test-utils').renderClient
test.before(async () => {
  ;({ renderClient } = await import('@/lib/testing/dom-test-utils'))
  ;({ ArtifactComposer, createArtifactDownload, createDraftStorageKey, draftMayContainCredential } = await import('./artifact-composer'))
})

const authority = {
  schemaVersion: 1 as const, compatibilityGeneration: 1 as const, principalId: 'principal-a', organizationId: 'org',
  activeOwner: { kind: 'project' as const, id: 'project-a' }, activeTeamId: 'team-a', activeProjectId: 'project-a',
  teams: [{ id: 'team-a', role: 'member', membershipEpoch: 1, policyEpoch: 1 }],
  projects: [{ id: 'project-a', role: 'manager' }], capabilities: ['scope.read', 'scope.create'], generation: 1,
}

function authenticate(sub = 'operator-a', project = 'project-a') {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', projectId: project, authority: { ...authority, principalId: sub, activeOwner: { kind: 'project', id: project }, activeProjectId: project, projects: [{ id: project, role: 'manager' }] } })
}

const waitForAutosave = () => new Promise(resolve => setTimeout(resolve, 180))
function setControlValue(window: ReturnType<typeof installTestDom>, control: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const prototype = control.tagName === 'TEXTAREA' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype
  Object.getOwnPropertyDescriptor(prototype, 'value')?.set?.call(control, value)
  control.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
}

test('Create renders the prototype head and cards above the composer without enabling saving', async () => {
  const { CatalogCreatePage } = await import('@/components/orbit/pages/catalog/create-page')
  const html = renderToStaticMarkup(<CatalogCreatePage />)
  assert.match(html, /data-orbit-page-head/)
  assert.match(html, /<h1 class="orbit-page-title">Create<\/h1>/)
  assert.match(html, />Catalog</)
  assert.match(html, /aria-label="What do you want to make\?"/)
  for (const title of ['Skill', 'Snippet', 'Loadout']) assert.match(html, new RegExp(`class="catalog-tile-title">${title}<`))
  // Snippet and Loadout open the pages that own them; Skill jumps to the composer.
  for (const href of ['#create-composer', '/snippets/', '/loadouts/']) assert.match(html, new RegExp(`href="${href}" class="catalog-tile"`))
  assert.match(html, /aria-label="Creation workspace"/)
  assert.match(html, /id="create-composer"/)
  assert.doesNotMatch(html, /data-console-hero/)
  assert.match(html, /aria-label="Show artifact metadata"/)
  assert.match(html, /Click for metadata · double-click to rename/)
  assert.doesNotMatch(html, /aria-label="Artifact metadata"/)
  // Saving stays disabled until the session is bound to a project.
  assert.match(html, /<button(?=[^>]*aria-label="Save skill to library")(?=[^>]*disabled="")[^>]*>/)
  assert.match(html, /aria-label="Change artifact kind: Skill" data-visible-label="1"/)
  assert.match(html, /grid items-start gap-3/)
  assert.doesNotMatch(html, /lg:grid-cols-\[minmax\(0,1fr\)_272px\]/)
  assert.ok(html.indexOf('aria-label="More artifact actions"') > -1)
  assert.ok(html.indexOf('aria-label="More artifact actions"') < html.indexOf('aria-label="Save skill to library"'))
  assert.match(html, /aria-label="Source"/)
  assert.match(html, /aria-label="Preview"/)
  assert.match(html, /aria-label="Insert a section"/)
  assert.ok(html.indexOf('aria-label="Italic"') < html.indexOf('aria-label="Inline code"'))
  assert.ok(html.indexOf('aria-label="Inline code"') < html.indexOf('aria-label="Bulleted list"'))
  assert.match(html, /title="Select a project workspace to save to your library."/)
  assert.doesNotMatch(html, /orbit-banner/)
  assert.match(html, /aria-label="Artifact document status"/)
  assert.match(html, /skills\/repo-triage\/SKILL.md/)
  assert.match(html, /Skill · Markdown source/)
  assert.match(html, /Passing · \d+\/\d+ checks|Needs work · \d+\/\d+ checks/)
})

test('Create card filter narrows the choices by name and purpose', async () => {
  const { matchCreateChoices } = await import('@/components/orbit/pages/catalog/create-page')
  assert.equal(matchCreateChoices('').length, 3)
  assert.deepEqual(matchCreateChoices('tool').map(choice => choice.id), ['snippet', 'loadout'])
  assert.deepEqual(matchCreateChoices('zzz'), [])
})

test('writing tips toggle reclaims editor width without resetting the draft', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  // Radix measures the menu trigger with ResizeObserver, which happy-dom does not expose globally.
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: window.ResizeObserver ?? class { observe() {} unobserve() {} disconnect() {} } })
  const priorFetch = globalThis.fetch
  globalThis.fetch = async () => { throw new Error('editing a draft must not call the server') }
  const registeredTools = new Map<string, { tool: WebMcpTool; signal?: AbortSignal }>()
  Object.defineProperty(window.document, 'modelContext', {
    configurable: true,
    value: {
      registerTool(tool: WebMcpTool, options?: { signal?: AbortSignal }) {
        registeredTools.set(tool.name, { tool, signal: options?.signal })
      },
    },
  })
  let webMcpSignal: AbortSignal | undefined
  const { CatalogCreatePage } = await import('@/components/orbit/pages/catalog/create-page')
  const view = await renderClient(<CatalogCreatePage />)
  try {
    assert.deepEqual([...registeredTools.keys()], ['read_create_draft', 'configure_create_draft', 'save_skill_draft'])
    webMcpSignal = registeredTools.get('read_create_draft')!.signal
    assert.ok(webMcpSignal)
    assert.equal(webMcpSignal.aborted, false)
    const initialDraft = await registeredTools.get('read_create_draft')!.tool.execute({ includeContent: true }) as Record<string, unknown>
    assert.equal(initialDraft.kind, 'Skill')
    assert.equal(initialDraft.path, 'skills/repo-triage/SKILL.md')
    assert.match(String(initialDraft.content), /When to use/)

    // The writing-tips toggle lives in the "More artifact actions" menu. Radix opens
    // the menu on pointerdown, so a plain click on the trigger is not enough.
    const toggleTips = async () => {
      const trigger = view.container.querySelector<HTMLButtonElement>('[aria-label="More artifact actions"]')!
      assert.ok(trigger)
      await act(async () => {
        trigger.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0 }) as unknown as Event)
        trigger.dispatchEvent(new window.PointerEvent('pointerup', { bubbles: true, button: 0 }) as unknown as Event)
        trigger.dispatchEvent(new window.MouseEvent('click', { bubbles: true }) as unknown as Event)
      })
      const item = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(node => /writing tips/.test(node.textContent ?? ''))!
      assert.ok(item, 'the writing tips toggle must be listed in the actions menu')
      await act(async () => item.dispatchEvent(new window.MouseEvent('click', { bubbles: true }) as unknown as Event))
    }
    const tips = view.container.querySelector<HTMLElement>('#artifact-writing-tips')!
    const editor = view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')!
    const chrome = view.container.querySelector('[aria-label="Document controls"]')!
    assert.ok(chrome.querySelector('[aria-label="Change artifact kind: Skill"]'))
    assert.ok(chrome.querySelector('[aria-label="Document view"]'))
    const title = chrome.querySelector<HTMLButtonElement>('[aria-label="Show artifact metadata"]')!
    assert.ok(title)
    assert.ok(view.container.querySelector('[aria-label="Artifact metadata"]') === null)
    await act(async () => title.click())
    assert.ok(view.container.querySelector('[aria-label="Artifact metadata"]'))
    await act(async () => title.dispatchEvent(new window.MouseEvent('dblclick', { bubbles: true }) as unknown as Event))
    assert.ok(chrome.querySelector<HTMLInputElement>('[aria-label="Artifact name"]'))
    assert.match(chrome.textContent!, /authenticated workspace required/)
    assert.ok(chrome.parentElement === editor.closest('section'), 'the document controls share the editor section')
    const draft = editor.value
    const editorViewport = editor.parentElement!
    const gutter = editorViewport.querySelector<HTMLElement>('[aria-hidden="true"] > div')!
    const highlight = editorViewport.querySelector<HTMLPreElement>('pre[aria-hidden="true"]')!
    assert.equal(gutter.textContent!.split('\n').length, draft.split('\n').length)
    assert.equal(editor.getAttribute('wrap'), 'off')
    assert.match(editorViewport.className, /overflow-hidden/, 'the translated syntax layer must be clipped to the editor viewport')
    editor.scrollTop = 42
    editor.scrollLeft = 11
    await act(async () => editor.dispatchEvent((new window.Event('scroll', { bubbles: true }) as unknown as Event)))
    assert.equal(gutter.style.transform, 'translateY(-42px)')
    assert.equal(highlight.style.transform, 'translate(-11px, -42px)')
    assert.doesNotMatch(editor.closest('section')!.className, /min-h-\[680px\]/)
    assert.equal(tips.hidden, true)
    assert.doesNotMatch(tips.parentElement!.className, /lg:grid-cols/)
    await toggleTips()
    assert.equal(tips.hidden, false)
    assert.match(tips.parentElement!.className, /lg:grid-cols/)
    assert.equal(editor.value, draft)
    await toggleTips()
    assert.equal(tips.hidden, true)
    assert.doesNotMatch(tips.parentElement!.className, /lg:grid-cols/)
    assert.equal(editor.value, draft)
    const preview = view.container.querySelector<HTMLButtonElement>('[aria-label="Document view"] button[aria-label="Preview"]')!
    const source = view.container.querySelector<HTMLButtonElement>('[aria-label="Document view"] button[aria-label="Source"]')!
    await act(async () => preview.dispatchEvent((new window.MouseEvent('click', { bubbles: true }) as unknown as Event)))
    assert.equal(preview.getAttribute('aria-pressed'), 'true')
    assert.equal(editor.closest<HTMLElement>('[data-artifact-source]')!.hidden, true)
    assert.match(view.container.querySelector('[aria-label="Artifact preview"]')!.textContent!, /When to use/)
    assert.ok(view.container.querySelector('[aria-label="Artifact preview"] h2'))
    await act(async () => source.dispatchEvent((new window.MouseEvent('click', { bubbles: true }) as unknown as Event)))
    assert.equal(editor.closest<HTMLElement>('[data-artifact-source]')!.hidden, false)
    assert.equal(editor.value, draft)
    assert.ok(view.container.querySelector('[aria-label="Artifact preview"]') === null)
    assert.equal(view.container.querySelector<HTMLButtonElement>('[aria-label="Save skill to library"]')?.disabled, true)

    const configureDraft = registeredTools.get('configure_create_draft')!.tool
    await act(async () => {
      await configureDraft.execute({
        name: 'webmcp-updated',
        description: 'Updated through WebMCP.',
        tags: ['webmcp', 'test'],
        content: '## Updated\n\nVisible WebMCP edit.',
      })
    })
    const updatedTitle = view.container.querySelector<HTMLButtonElement>('[aria-label="Show artifact metadata"]')!
    assert.equal(updatedTitle.textContent, 'webmcp-updated')
    await act(async () => updatedTitle.click())
    assert.equal(view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact description"]')!.value, 'Updated through WebMCP.')
    assert.equal(view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')!.value, '## Updated\n\nVisible WebMCP edit.')
    assert.match(view.container.querySelector('[aria-label="Artifact document status"]')!.textContent!, /skills\/webmcp-updated\/SKILL\.md/)
    for (const [key, label] of [['license', 'License'], ['compatibility', 'Compatibility'], ['allowedTools', 'Allowed tools']] as const) {
      const input = view.container.querySelector<HTMLInputElement>(`[aria-label="${label}"]`)!
      await act(async () => setControlValue(window, input, 'manual-value'))
      await act(async () => { await configureDraft.execute({ [key]: 'tool-value' }) })
      assert.equal(input.value, 'tool-value')
      const composed = await registeredTools.get('read_create_draft')!.tool.execute({ includeSource: true }) as { source: string }
      assert.match(composed.source, /tool-value/)
      assert.doesNotMatch(JSON.stringify(await registeredTools.get('read_create_draft')!.tool.execute({})), /manual-value/)
      await act(async () => { await configureDraft.execute({ [key]: '' }) })
      assert.equal(input.value, '')
      const cleared = await registeredTools.get('read_create_draft')!.tool.execute({ includeSource: true }) as { source: string }
      assert.doesNotMatch(cleared.source, /tool-value/)
      assert.doesNotMatch(JSON.stringify(await registeredTools.get('read_create_draft')!.tool.execute({})), /tool-value/)
    }

  } finally {
    await view.unmount()
    assert.equal(webMcpSignal?.aborted, true)
    globalThis.fetch = priorFetch
  }
})

test('draft storage is authority scoped and refuses credential values', () => {
  assert.notEqual(createDraftStorageKey('authenticated:operator-a:project-a'), createDraftStorageKey('authenticated:operator-b:project-a'))
  assert.equal(draftMayContainCredential('TOKEN=${CATALOG_TOKEN}'), false)
  assert.equal(draftMayContainCredential('{"env":{"API_TOKEN":"real-secret-value"}}'), true)
  assert.equal(draftMayContainCredential('Authorization: Bearer actual-token-value'), true)
})

test('download data contains the complete authored source with a usable filename', () => {
  assert.deepEqual(createArtifactDownload('Skill', 'repo-triage', '---\nname: repo-triage\n---\n\n# Body'), {
    filename: 'repo-triage-SKILL.md',
    type: 'text/markdown;charset=utf-8',
    content: '---\nname: repo-triage\n---\n\n# Body',
  })
  assert.deepEqual(createArtifactDownload('Hook', 'pre commit', 'exit 0'), {
    filename: 'pre-commit.sh',
    type: 'text/plain;charset=utf-8',
    content: 'exit 0',
  })
})

test('clean drafts restore only inside the same authority workspace and secret drafts are removed', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: window.ResizeObserver ?? class { observe() {} unobserve() {} disconnect() {} } })
  const priorFetch = globalThis.fetch
  globalThis.fetch = async () => { throw new Error('editing a draft must not call the server') }
  window.localStorage.clear()
  authenticate()
  const key = createDraftStorageKey(getBrowserSessionContextIdentity())
  let view = await renderClient(<ArtifactComposer />)
  try {
    await act(async () => view.container.querySelector<HTMLButtonElement>('[aria-label="Show artifact metadata"]')!.dispatchEvent(new window.MouseEvent('dblclick', { bubbles: true }) as unknown as Event))
    const name = view.container.querySelector<HTMLInputElement>('[aria-label="Artifact name"]')!
    await act(async () => { setControlValue(window, name, 'workspace-a-draft'); await new Promise(resolve => setTimeout(resolve, 0)) })
    await act(async () => { await waitForAutosave() })
    assert.match(view.container.querySelector('[aria-label="Draft save status"]')?.textContent ?? '', /Saved locally/)
    assert.ok(window.localStorage.getItem(key)?.includes('workspace-a-draft'))
    await view.unmount()

    view = await renderClient(<ArtifactComposer />)
    assert.equal(view.container.querySelector<HTMLButtonElement>('[aria-label="Show artifact metadata"]')?.textContent, 'workspace-a-draft')
    await view.unmount()

    authenticate('operator-b', 'project-b')
    view = await renderClient(<ArtifactComposer />)
    assert.equal(view.container.querySelector<HTMLButtonElement>('[aria-label="Show artifact metadata"]')?.textContent, 'repo-triage')
    await view.unmount()

    authenticate()
    view = await renderClient(<ArtifactComposer />)
    const content = view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')!
    await act(async () => { setControlValue(window, content, 'TOKEN=real-secret-value'); await new Promise(resolve => setTimeout(resolve, 0)) })
    await act(async () => { await waitForAutosave() })
    assert.equal(window.localStorage.getItem(key), null)
    assert.match(view.container.querySelector('[aria-label="Draft save status"]')?.textContent ?? '', /credential/)
  } finally {
    await view.unmount()
    window.localStorage.clear()
    globalThis.fetch = priorFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('draft controls support tag keyboard editing, editor indentation, and truthful storage failures', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: window.ResizeObserver ?? class { observe() {} unobserve() {} disconnect() {} } })
  const priorFetch = globalThis.fetch
  globalThis.fetch = async () => { throw new Error('editing a draft must not call the server') }
  window.localStorage.clear()
  authenticate()
  const view = await renderClient(<ArtifactComposer />)
  const storage = window.localStorage
  const originalSetItem = storage.setItem.bind(storage)
  try {
    await act(async () => view.container.querySelector<HTMLButtonElement>('[aria-label="Show artifact metadata"]')!.click())
    const tags = view.container.querySelector<HTMLInputElement>('[aria-label="Add a tag"]')!
    await act(async () => { setControlValue(window, tags, 'operations'); await new Promise(resolve => setTimeout(resolve, 0)) })
    await act(async () => tags.dispatchEvent(new window.KeyboardEvent('keydown', { key: ' ', bubbles: true }) as unknown as Event))
    assert.match(tags.parentElement?.textContent ?? '', /#operations/)
    await act(async () => tags.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Backspace', bubbles: true }) as unknown as Event))
    assert.doesNotMatch(tags.parentElement?.textContent ?? '', /#operations/)

    const content = view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')!
    content.setSelectionRange(0, 0)
    await act(async () => {
      content.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true }) as unknown as Event)
      await new Promise(resolve => requestAnimationFrame(resolve))
    })
    assert.ok(content.value.startsWith('  ## When to use'))
    assert.equal(content.selectionStart, 2)

    Object.defineProperty(storage, 'setItem', { configurable: true, value: () => { throw new DOMException('quota', 'QuotaExceededError') } })
    await act(async () => view.container.querySelector<HTMLButtonElement>('[aria-label="Show artifact metadata"]')!.dispatchEvent(new window.MouseEvent('dblclick', { bubbles: true }) as unknown as Event))
    const name = view.container.querySelector<HTMLInputElement>('[aria-label="Artifact name"]')!
    await act(async () => { setControlValue(window, name, 'quota-failure'); await new Promise(resolve => setTimeout(resolve, 0)) })
    await act(async () => { await waitForAutosave() })
    assert.match(view.container.querySelector('[aria-label="Draft save status"]')?.textContent ?? '', /could not be saved/)
  } finally {
    Object.defineProperty(storage, 'setItem', { configurable: true, value: originalSetItem })
    await view.unmount()
    window.localStorage.clear()
    globalThis.fetch = priorFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('Shift+Tab leaves the content editor for the control before it, and Tab still indents', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: window.ResizeObserver ?? class { observe() {} unobserve() {} disconnect() {} } })
  window.localStorage.clear()
  const view = await renderClient(<ArtifactComposer />)
  try {
    const content = view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')!
    // The test document moves no focus on Tab, so do what a browser does with a key the page left alone.
    const press = async (shiftKey: boolean) => {
      const event = new window.KeyboardEvent('keydown', { key: 'Tab', shiftKey, bubbles: true, cancelable: true })
      await act(async () => {
        content.dispatchEvent(event as unknown as Event)
        if (!event.defaultPrevented) {
          const stops = Array.from(view.container.querySelectorAll<HTMLElement>('button:not([disabled]), input, textarea, a[href]')).filter(node => node.tabIndex >= 0 && !node.closest('[hidden]'))
          stops[stops.indexOf(content) + (shiftKey ? -1 : 1)]!.focus()
        }
        await new Promise(resolve => requestAnimationFrame(resolve))
      })
    }
    const focused = () => document.activeElement?.getAttribute('aria-label')
    const before = content.value
    const status = view.container.querySelector('[aria-label="Draft save status"]')!.textContent
    await act(async () => { content.focus(); content.setSelectionRange(3, 7) })

    await press(true)
    assert.equal(content.value, before)
    assert.equal(focused(), 'Insert a section')
    assert.equal(view.container.querySelector('[aria-label="Draft save status"]')!.textContent, status)

    await act(async () => { content.focus(); content.setSelectionRange(0, 0) })
    await press(false)
    assert.equal(content.value, `  ${before}`)
    assert.equal(focused(), 'Artifact content')
  } finally { await view.unmount(); window.localStorage.clear() }
})

test('keys pressed in the content editor before the next frame keep the caret and the focus where they belong', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: window.ResizeObserver ?? class { observe() {} unobserve() {} disconnect() {} } })
  window.localStorage.clear()
  const view = await renderClient(<ArtifactComposer />)
  try {
    const content = view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')!
    const tab = () => { content.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }) as unknown as Event) }
    const nextFrame = () => new Promise(resolve => requestAnimationFrame(resolve))
    const before = content.value
    await act(async () => { content.focus(); content.setSelectionRange(3, 3) })
    await act(async () => { tab(); tab(); await nextFrame() })
    assert.equal(content.value, `${before.slice(0, 3)}    ${before.slice(3)}`)
    assert.equal(content.selectionStart, 7)
    assert.equal(content.selectionEnd, 7)

    const section = view.container.querySelector<HTMLElement>('[aria-label="Insert a section"]')!
    await act(async () => { tab(); section.focus(); await nextFrame() })
    assert.equal(document.activeElement?.getAttribute('aria-label'), 'Insert a section')
  } finally { await view.unmount(); window.localStorage.clear() }
})

test('a draft too large to restore is reported as not saved', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: window.ResizeObserver ?? class { observe() {} unobserve() {} disconnect() {} } })
  window.localStorage.clear()
  authenticate()
  const key = createDraftStorageKey(getBrowserSessionContextIdentity())
  const view = await renderClient(<ArtifactComposer />)
  try {
    const content = view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')!
    const status = () => view.container.querySelector('[aria-label="Draft save status"]')!.textContent
    const write = async (value: string) => {
      await act(async () => setControlValue(window, content, value))
      await act(async () => { await waitForAutosave() })
    }
    await write('## Small')
    assert.equal(status(), 'Saved locally')
    // Fewer than a million characters, more than a million bytes.
    await write('あ'.repeat(400_000))
    assert.equal(status(), 'Draft could not be saved on this device')
    assert.match(window.localStorage.getItem(key)!, /## Small/)
    await write('## Small again')
    assert.equal(status(), 'Saved locally')
    assert.match(window.localStorage.getItem(key)!, /## Small again/)
  } finally {
    await view.unmount()
    window.localStorage.clear()
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('a validation row opens the part of the draft it is about and focuses the field', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: window.ResizeObserver ?? class { observe() {} unobserve() {} disconnect() {} } })
  const view = await renderClient(<ArtifactComposer />)
  try {
    const find = (label: string) => view.container.querySelector<HTMLElement>(`[aria-label="${label}"]`)
    const press = async (row: string) => {
      const button = Array.from(view.container.querySelectorAll<HTMLButtonElement>('[aria-label="Draft validation"] button')).find(node => node.textContent?.startsWith(row))
      assert.ok(button, `${row} is listed`)
      await act(async () => { button.focus(); button.click(); await new Promise(resolve => requestAnimationFrame(resolve)) })
    }
    assert.ok(find('Artifact metadata') === null)
    for (const [row, field] of [['Description is loadable', 'Artifact description'], ['At least two tags', 'Add a tag'], ['Name is a slug', 'Artifact name'], ['Body has sections', 'Artifact content'], ['Description is loadable', 'Artifact description']]) {
      await press(row)
      assert.ok(find(field), `${row} shows ${field}`)
      assert.equal(document.activeElement?.getAttribute('aria-label'), field)
    }
    // The preview hides the source, so a row about the body brings it back.
    await act(async () => find('Preview')!.click())
    await press('Body has substance')
    assert.equal(document.activeElement?.getAttribute('aria-label'), 'Artifact content')
    assert.equal(view.container.querySelector<HTMLElement>('[data-artifact-source]')!.hidden, false)
  } finally { await view.unmount() }
})

test('a draft stored with the retired bundle workspace still restores its artifact', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  window.localStorage.clear()
  authenticate()
  window.localStorage.setItem(createDraftStorageKey(getBrowserSessionContextIdentity()), JSON.stringify({
    version: 1, kind: 'Skill', metadata: { name: 'older-draft', description: 'Older draft.', tags: [], license: '', compatibility: '', allowedTools: '' },
    content: '## Older', workspaceMode: 'bundle', bundleEntries: { Skill: 'team/reviewer' },
  }))
  const view = await renderClient(<ArtifactComposer />)
  try {
    assert.equal(view.container.querySelector('[aria-label="Show artifact metadata"]')?.textContent, 'older-draft')
    assert.equal(view.container.querySelector<HTMLTextAreaElement>('[aria-label="Artifact content"]')?.value, '## Older')
  } finally {
    await view.unmount()
    window.localStorage.clear()
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('saving validates the composed source and creates a private skill in the local library', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { value: window, configurable: true })
  const priorFetch = globalThis.fetch
  window.localStorage.clear()
  authenticate()
  const requests: Array<{ url: string; action: string; params: Record<string, unknown> }> = []
  let conflict = false
  globalThis.fetch = async (url, init) => {
    const body = JSON.parse(String(init?.body)) as { action: string; params: Record<string, unknown> }
    requests.push({ url: String(url), ...body })
    if (body.action === 'artifacts.list') return Response.json({ library_version: 7, published_library_version: 7, can_create: true, create_visibilities: ['private', 'shared'], allowed_actions: [], items: [] })
    if (body.action === 'artifacts.validate') return Response.json({ valid: true, rejections: [] })
    if (conflict) return Response.json({ kind: 'conflict', message: 'artifact_exists' }, { status: 409 })
    return Response.json({ artifact_id: 'artifact-1', committed_library_version: 8, published_library_version: 7, new_generation: 1, relist_required: true, relist_guidance: '' })
  }
  const { CatalogCreatePage } = await import('@/components/orbit/pages/catalog/create-page')
  const view = await renderClient(<CatalogCreatePage />)
  const settle = async (check: () => boolean) => {
    for (let attempt = 0; attempt < 100 && !check(); attempt++) await act(async () => { await new Promise(resolve => setTimeout(resolve, 10)) })
    assert.ok(check(), view.container.querySelector('.orbit-banner')?.textContent ?? 'no banner')
  }
  const text = () => view.container.querySelector('.orbit-banner')?.textContent ?? ''
  try {
    const save = view.container.querySelector<HTMLButtonElement>('[aria-label="Save skill to library"]')!
    assert.equal(save.disabled, false)
    await act(async () => save.click())
    await settle(() => /repo-triage is saved to your library/.test(text()))
    assert.deepEqual(requests.map(request => request.action), ['artifacts.list', 'artifacts.validate', 'artifacts.create'])
    assert.ok(requests.every(request => request.url === '/v1/artifacts'))
    const { idempotency_key: idempotencyKey, files, ...created } = requests[2].params as { idempotency_key: string; files: Array<{ path: string; content: string }> }
    assert.match(idempotencyKey, /^gateway-admin-create-/)
    assert.deepEqual(created, { name: 'repo-triage', visibility: 'private', expected_library_version: 7 })
    assert.equal(files.length, 1)
    assert.equal(files[0].path, 'SKILL.md')
    assert.match(files[0].content, /^---\nname: "repo-triage"/)
    assert.equal(view.container.querySelector('.orbit-banner a')?.getAttribute('href'), '/library/')

    conflict = true
    await act(async () => save.click())
    await settle(() => /artifact_exists/.test(text()))
    assert.ok(view.container.querySelector('.orbit-banner [role="alert"]'))
  } finally {
    await view.unmount()
    window.localStorage.clear()
    globalThis.fetch = priorFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})
