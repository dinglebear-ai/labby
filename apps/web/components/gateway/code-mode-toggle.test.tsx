import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import test, { afterEach } from 'node:test'
import React, { act } from 'react'
import postcss, { type AtRule } from 'postcss'
import { SWRConfig } from 'swr'
import { compile } from 'tailwindcss'

import { gatewayApi } from '@/lib/api/gateway-client'
import { installTestDom, renderClient } from '@/lib/testing/dom-test-utils'
import type { CodeModeConfig, CodeModeConfigInput } from '@/lib/types/gateway'

const page = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: page })
const require = createRequire(import.meta.url)
const config: CodeModeConfig = {
  enabled: false,
  timeout_ms: 5000,
  max_tool_calls: 8,
  max_response_bytes: 24 * 1024,
  max_response_tokens: 6000,
  search: { sources: ['personal_labby'], kinds: ['tool'] },
}
const originalFetch = globalThis.fetch
const original = { get: gatewayApi.getCodeModeConfig, set: gatewayApi.setCodeModeConfig }
let view: Awaited<ReturnType<typeof renderClient>> | undefined

afterEach(async () => {
  await view?.unmount()
  view = undefined
  gatewayApi.getCodeModeConfig = original.get
  gatewayApi.setCodeModeConfig = original.set
  globalThis.fetch = originalFetch
})

/** The Tailwind utilities for these classes, with media queries outside the rules: happy-dom reads no nested ones. */
async function utilities(classes: string[]): Promise<string> {
  const { build } = await compile("@import 'tailwindcss/theme.css'; @import 'tailwindcss/utilities.css';", {
    async loadStylesheet(id, base) {
      const path = require.resolve(id)
      return { path, base, content: readFileSync(path, 'utf8') }
    },
  })
  const sheet = postcss.parse(build(classes))
  sheet.walkRules((rule) => {
    rule.each((node) => {
      if (node.type !== 'atrule' || node.name !== 'media') return
      const media: AtRule = node.clone({ nodes: [] })
      media.append(rule.clone({ nodes: node.nodes }))
      node.remove()
      rule.after(media)
    })
  })
  return sheet.toString()
}

async function addStyles(classes: string[]) {
  const sheet = document.createElement('style')
  sheet.textContent = `${readFileSync(new URL('../../app/globals.css', import.meta.url), 'utf8')}\n${await utilities(classes)}`
  document.head.replaceChildren(sheet)
}

function setWidth(width: number) {
  page.happyDOM.setViewport({ width, height: 800 })
  // happy-dom keeps computed styles until the document changes, not until the viewport does.
  document.body.setAttribute('data-width', String(width))
}

function isShown(element: Element): boolean {
  for (let node: Element | null = element; node; node = node.parentElement) {
    if (getComputedStyle(node).display === 'none') return false
  }
  return true
}

async function mountPage() {
  globalThis.fetch = async () => { throw new Error('unexpected network request') }
  const { CodeModePage } = await import('@/components/orbit/pages/gateway/code-mode-page')
  view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <div className="console-root orbit-root"><CodeModePage /></div>
    </SWRConfig>,
  )
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  const control = view.container.querySelector<HTMLButtonElement>('[role="switch"][aria-label="Toggle Code Mode"]')
  assert.ok(control, 'the switch is rendered')
  await addStyles([...view.container.querySelectorAll('[class]')].flatMap((element) => [...element.classList]))
  return { container: view.container, control }
}

test('the test styles follow the screen width', async () => {
  await addStyles(['hidden', 'lg:inline-flex'])
  const probe = document.createElement('i')
  probe.className = 'hidden lg:inline-flex'
  document.body.append(probe)
  setWidth(1023)
  assert.equal(isShown(probe), false)
  setWidth(1024)
  assert.equal(isShown(probe), true)
  probe.remove()
})

test('the Code Mode switch the disabled notice points to is shown and works at every width', async () => {
  const saved: CodeModeConfigInput[] = []
  gatewayApi.getCodeModeConfig = async () => ({ ...config, enabled: saved.length > 0 })
  gatewayApi.setCodeModeConfig = async (input) => {
    saved.push(input)
    return { ...config, enabled: true }
  }
  const { container, control } = await mountPage()
  assert.match(container.textContent ?? '', /enabled with the switch above/)
  // 256px is 1280px at 500% zoom.
  for (const width of [256, 320, 390, 700, 768, 1023, 1024, 1280]) {
    setWidth(width)
    assert.ok(isShown(control), `${width}px: the switch is shown`)
  }

  setWidth(320)
  assert.equal(control.disabled, false)
  assert.equal(control.getAttribute('aria-checked'), 'false')
  await act(async () => {
    control.click()
    await new Promise((resolve) => setTimeout(resolve, 20))
  })
  assert.deepEqual(saved, [{ enabled: true }])
  assert.equal(control.getAttribute('aria-checked'), 'true')
  assert.doesNotMatch(container.textContent ?? '', /Code Mode is disabled/)
})

test('a narrow screen shows that Code Mode settings are unavailable, with the switch off limits', async () => {
  gatewayApi.getCodeModeConfig = async () => { throw new Error('offline') }
  const { container, control } = await mountPage()
  setWidth(320)
  assert.ok(isShown(control))
  assert.equal(control.disabled, true)
  assert.ok(container.querySelector('[aria-label="Code Mode settings unavailable"]'))
})

test('the switch group does not call Code Mode disabled before its settings arrive', async () => {
  let answer: (value: CodeModeConfig) => void = () => {}
  gatewayApi.getCodeModeConfig = () => new Promise((resolve) => { answer = resolve })
  const { container, control } = await mountPage()
  const group = control.closest('[role="group"]')
  assert.ok(group)
  assert.equal(group.getAttribute('aria-label'), 'Code Mode settings loading')
  assert.equal(control.disabled, true)
  await act(async () => {
    answer({ ...config, enabled: true })
    await new Promise((resolve) => setTimeout(resolve, 20))
  })
  assert.equal(group.getAttribute('aria-label'), 'Code Mode enabled')
  assert.equal(control.disabled, false)
  assert.doesNotMatch(container.textContent ?? '', /Code Mode is disabled/)
})

test('a change the server refuses leaves the switch at the state the server reports', async () => {
  let reads = 0
  gatewayApi.getCodeModeConfig = async () => { reads += 1; return config }
  gatewayApi.setCodeModeConfig = async () => { throw new Error('refused') }
  const { control } = await mountPage()
  const before = reads
  await act(async () => {
    control.click()
    await new Promise((resolve) => setTimeout(resolve, 20))
  })
  assert.equal(reads, before + 1)
  assert.equal(control.getAttribute('aria-checked'), 'false')
  assert.equal(control.disabled, false)
})
