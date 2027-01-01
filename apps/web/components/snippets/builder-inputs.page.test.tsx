import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom, renderClient } from '@/lib/testing/dom-test-utils'
import type { SnippetInputSpec } from '@/lib/types/snippets'
import { generateWorkflowCode } from './workflow-model'

const button = (name: string) => Array.from(document.body.querySelectorAll('button')).find((item) => [item.textContent?.trim(), item.getAttribute('aria-label')].includes(name))
async function until(ready: () => unknown, what: string) {
  for (let left = 100; !ready(); left--) {
    assert.ok(left, `Timed out waiting for ${what}`)
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  }
}
async function press(name: string) {
  await until(() => button(name)?.disabled === false, name)
  await act(async () => button(name)!.click())
}

/** Opens a saved workflow in the builder, types its example inputs, saves, and returns the saved source. */
async function saveWithExamples(inputs: Record<string, SnippetInputSpec>, edit: (shown: string) => string, tool: 'loaded' | 'loading' | 'failed' = 'loaded') {
  const window = installTestDom()
  for (const name of ['NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement'] as const) Object.defineProperty(globalThis, name, { value: window[name], configurable: true })
  const code = generateWorkflowCode({ version: 1, steps: [{ id: 'read', tool: 'host::read', mapping: { host: '$input.host' }, dependsOn: [] }] })
  const snippet = { name: 'flow', description: 'Flow', tags: [], inputs, source: 'user', path: '/flow.md', shadowed: false, content_digest: 'flow', body: `---\nname: flow\ndescription: Flow\n---\n\n\`\`\`js\n${code}\n\`\`\`` }
  let saved = ''
  const answer = (url: string, action: string, body: string) => {
    if (url.includes('/tools/describe')) return { path: 'host.read', id: 'host::read', namespace: 'host', name: 'read', description: 'Read', helper: 'host.read', signature: '()', tags: [], input_schema: { type: 'object', properties: { host: { type: 'string' } } } }
    if (action === 'snippets.list') return { snippets: [snippet] }
    if (action === 'snippets.create') saved = body
    return action === 'snippets.get' || action === 'snippets.create' ? snippet : { valid: true, receipts: [] }
  }
  globalThis.fetch = (async (url, init) => {
    if (tool !== 'loaded' && String(url).includes('/tools/describe'))
      return tool === 'loading' ? new Promise<Response>(() => {}) : new Response(JSON.stringify({ kind: 'unavailable', message: 'describe failed' }), { status: 503, headers: { 'content-type': 'application/json' } })
    const { action, params } = JSON.parse(String(init?.body ?? '{}'))
    return new Response(JSON.stringify(answer(String(url), action, params?.body)), { headers: { 'content-type': 'application/json' } })
  }) as typeof fetch
  const { SidebarProvider } = await import('@/components/ui/sidebar')
  const { SnippetsPageContent } = await import('./snippets-page-content')
  const view = await renderClient(<SidebarProvider><SnippetsPageContent /></SidebarProvider>)
  try {
    await press('Edit workflow')
    const field = document.body.querySelector<HTMLTextAreaElement>('#snippet-inputs')!
    const props = Object.keys(field).find((key) => key.startsWith('__reactProps$'))!
    const value = edit(field.value)
    await act(async () => (field as unknown as Record<string, { onChange: (event: unknown) => void }>)[props].onChange({ target: { value } }))
    // The step's schema decides which new defaults may be saved.
    const shows = (text: string) => document.body.textContent!.includes(text)
    await until(() => tool === 'loading' ? shows('Loading inputs') : shows(tool === 'failed' ? 'describe failed' : 'does not say what it returns') && !shows('Loading inputs'), 'the tool schema')
    await press('Build draft')
    await press('Check and save')
    await until(() => saved, 'the save')
    return saved
  } finally { await view.unmount() }
}
const declared: Record<string, SnippetInputSpec> = {
  host: { ty: 'string', required: false, nullable: false, default: 'old-node', description: 'Node' },
  unused: { ty: 'integer', required: false, nullable: false, default: 7 },
}

test('changing an example input of a saved workflow saves the new default', async () => {
  const saved = await saveWithExamples(declared, (shown) => shown.replace('old-node', 'new-node'))
  assert.match(saved, /inputs:\n {2}host:\n {4}type: string\n {4}required: false\n {4}nullable: false\n {4}default: "new-node"\n {4}description: Node\n {2}unused:\n {4}type: integer\n {4}required: false\n {4}nullable: false\n {4}default: 7\n/)
})

test('removing example inputs of a saved workflow removes their defaults', async () => {
  const saved = await saveWithExamples(declared, () => '{}')
  assert.match(saved, /inputs:\n {2}host:\n {4}type: string\n {4}required: true\n {4}nullable: false\n {4}description: Node\ntools:/)
})

for (const tool of ['loading', 'failed'] as const) {
  test(`rebuilding a saved workflow keeps its defaults when the tool schema is ${tool}`, async () => {
    const saved = await saveWithExamples(declared, (shown) => shown, tool)
    assert.match(saved, /inputs:\n {2}host:\n {4}type: string\n {4}required: false\n {4}nullable: false\n {4}default: "old-node"\n {4}description: Node\n {2}unused:\n/)
  })
}
