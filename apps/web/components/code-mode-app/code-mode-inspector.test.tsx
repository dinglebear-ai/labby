import assert from 'node:assert/strict'
import { test } from 'node:test'

import { act } from 'react'
import React from 'react'

import { CodeModeInspector } from './code-mode-inspector'
import { installTestDom, renderClient } from '@/lib/testing/dom-test-utils'

async function clickButton(container: Element, matcher: (text: string) => boolean) {
  const button = [...container.querySelectorAll('button')].find((candidate) =>
    matcher(candidate.textContent?.trim() ?? ''),
  )
  assert.ok(button, 'expected a matching button')
  await act(async () => {
    button.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await Promise.resolve()
  })
}

async function clickButtonByLabel(container: Element, label: string) {
  const button = container.querySelector(`button[aria-label="${label}"]`)
  assert.ok(button, `expected button labeled ${label}`)
  await act(async () => {
    button.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await Promise.resolve()
  })
}

/** Checks a frame's own limits and that its document opens with the policy; returns that document. */
function assertIsolatedFrame(iframe: Element): Document {
  // Forms stay enabled so an app's submit handler runs; the policy stops the navigation.
  assert.deepEqual((iframe.getAttribute('sandbox') ?? '').split(' ').sort(), ['allow-forms', 'allow-scripts'])
  assert.equal(iframe.getAttribute('referrerpolicy'), 'no-referrer')
  assert.equal(iframe.getAttribute('src'), null)
  const srcdoc = iframe.getAttribute('srcdoc') ?? ''
  const policy = /^<!doctype html><meta http-equiv="Content-Security-Policy" content="([^"]*)">/.exec(srcdoc)?.[1]
  assert.ok(policy, 'the policy must be the first thing in the document')
  const directives = new Map(
    policy.split(';').map((directive) => {
      const [name, ...values] = directive.trim().split(/\s+/)
      return [name, values.join(' ')]
    }),
  )
  assert.equal(directives.get('default-src'), "'none'")
  assert.equal(directives.get('frame-src'), "'none'")
  assert.equal(directives.get('form-action'), "'none'")
  assert.equal(directives.get('base-uri'), "'none'")
  // No directive names a network address or a wildcard.
  assert.deepEqual(
    [...new Set([...directives.values()].flatMap((value) => value.split(' ')))].sort(),
    ["'block'", "'none'", "'unsafe-inline'", 'blob:', 'data:'],
  )
  return new window.DOMParser().parseFromString(srcdoc, 'text/html')
}

async function renderMcpUi(contents: Array<Record<string, unknown>>) {
  installTestDom()
  globalThis.window.ExtApps = {
    App: class {
      readServerResource = async () => ({ contents })
      connect = async () => ({})
    },
  }
  const view = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [{ id: 'demo::show', ok: true, elapsed_ms: 1, ui: { resourceUri: 'ui://demo/app.html' } }],
      }}
    />,
  )
  await act(async () => {
    await Promise.resolve()
    await Promise.resolve()
  })
  return view
}

test('renders execute call rows with expandable redacted params', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [
          {
            id: 'github::search_issues',
            namespace: 'github',
            tool: 'search_issues',
            ok: true,
            elapsed_ms: 12,
            params: { query: 'bug', token: '[redacted]' },
          },
        ],
        result_shape: { type: 'object', key_count: 2 },
      }}
    />,
  )

  assert.match(container.textContent ?? '', /Run/)
  assert.match(container.textContent ?? '', /1 call/)
  assert.ok(container.querySelector('[aria-label="Read only"]'))
  assert.match(container.textContent ?? '', /github/)
  assert.match(container.textContent ?? '', /search_issues/)
  assert.match(container.textContent ?? '', /12 ms/)
  assert.ok(container.querySelector('[aria-label="success"]'))
  // Params are collapsed until the call row is expanded.
  assert.doesNotMatch(container.textContent ?? '', /\[redacted\]/)
  await clickButton(container, (text) => text.includes('search_issues'))
  assert.match(container.textContent ?? '', /Inputs, secrets hidden/)
  assert.match(container.textContent ?? '', /\[redacted\]/)
  assert.doesNotMatch(container.textContent ?? '', /raw-secret-token/)
  await unmount()
})

test('renders actionable recovery, cause, safety, and evidence', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        error_kind: 'tool_error',
        calls: [
          { id: 'shell::run', namespace: 'shell', tool: 'run', ok: false, elapsed_ms: 14, error_kind: 'tool_error' },
        ],
        error: {
          contract_version: 1,
          kind: 'tool_error',
          message: 'Tool shell::run ran but reported a failure.',
          tool: 'shell::run',
          origin: 'tool_execution',
          recovery: {
            action: 'revise_and_retry',
            same_arguments: 'discouraged',
            guidance: 'View the output, change the command, and retry only after revision.',
          },
          side_effects: 'possible',
          cause: 'Exit code 7',
          safety: { read_only_hint: false },
          evidence: { content: [{ type: 'text', text: 'Exit code 7' }] },
        },
      }}
    />,
  )

  assert.match(container.textContent ?? '', /Recovery/)
  assert.match(container.textContent ?? '', /revise and retry/)
  assert.match(container.textContent ?? '', /side effects possible/)
  // The failed run auto-opens the Recovery row — guidance, cause, safety, and
  // evidence are readable without a tap.
  assert.match(container.textContent ?? '', /Next Action/)
  assert.match(container.textContent ?? '', /change the command/)
  assert.match(container.textContent ?? '', /Exit code 7/)
  assert.match(container.textContent ?? '', /Safety Hints/)
  assert.match(container.textContent ?? '', /Evidence/)
  // Collapsing the row tucks the detail away again.
  await clickButton(container, (text) => text.startsWith('Recovery'))
  assert.doesNotMatch(container.textContent ?? '', /Next Action/)
  assert.doesNotMatch(container.textContent ?? '', /Safety Hints/)
  assert.doesNotMatch(container.textContent ?? '', /Exit code 7/)
  await unmount()
})

test('renders error badges from raw tokens with tool and retry-after detail', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 0,
        calls: [],
        error_kind: 'rate_limited',
        error: {
          contract_version: 1,
          kind: 'rate_limited',
          message: 'Upstream throttled the call.',
          tool: 'gotify::message.create',
          origin: 'upstream_transport',
          recovery: {
            action: 'retry_later',
            same_arguments: 'safe',
            guidance: 'Wait for the retry window before calling again.',
            retry_after_ms: 5000,
          },
          side_effects: 'none_expected',
        },
      }}
    />,
  )

  // Auto-opened Recovery row: badges are humanized exactly once — the raw
  // underscore token never reaches the DOM.
  assert.match(container.textContent ?? '', /upstream transport/)
  assert.doesNotMatch(container.textContent ?? '', /upstream_transport/)
  assert.match(container.textContent ?? '', /same args: safe/)
  assert.match(container.textContent ?? '', /retry after 5\.0 s/)
  // The failing tool sits in the row's summary line; the header keeps its
  // humanized action and side effects.
  assert.match(container.textContent ?? '', /gotify::message\.create/)
  assert.match(container.textContent ?? '', /retry later/)
  assert.match(container.textContent ?? '', /side effects none expected/)
  await unmount()
})

test('every disclosure row says whether it is open', async () => {
  installTestDom()
  globalThis.window.openai = { toolInput: { code: 'async () => 1' } }
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [{ id: 'demo::show', ok: true, elapsed_ms: 1 }],
        error: {
          kind: 'tool_error',
          message: 'Failed.',
          recovery: { action: 'inspect_and_escalate', same_arguments: 'never', guidance: 'Look.' },
        },
        result: { results: [{ id: 'demo::hit' }], total: 1 },
        artifacts: [{ path: 'report.md' }],
      }}
    />,
  )
  const rows = () => [...container.querySelectorAll('button.grid')]
  const states = () => rows().map((row) => row.getAttribute('aria-expanded'))
  assert.deepEqual(states(), ['true', 'false', 'false', 'false', 'false', 'false'])
  for (const index of rows().keys()) {
    await act(async () => {
      rows()[index].dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
  }
  assert.deepEqual(states(), ['false', 'true', 'true', 'true', 'true', 'true'])
  await unmount()
  globalThis.window.openai = undefined
})

test('minimizes and restores the inspector', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [
          { id: 'arcane::containers', namespace: 'arcane', tool: 'containers', ok: true, elapsed_ms: 96 },
        ],
        result_shape: { type: 'undefined' },
      }}
    />,
  )

  assert.match(container.textContent ?? '', /containers/)
  await clickButtonByLabel(container, 'Make the details smaller')
  assert.ok(container.querySelector('[aria-label="Show the details again"]'))
  assert.doesNotMatch(container.textContent ?? '', /containers/)
  await clickButtonByLabel(container, 'Show the details again')
  assert.match(container.textContent ?? '', /containers/)
  await unmount()
})

test('renders upstream MCP UI resources below the minimized inspector', async () => {
  installTestDom()
  globalThis.window.ExtApps = {
    App: class {
      readServerResource = async ({ uri }: { uri: string }) => ({
        contents: [
          {
            uri,
            mimeType: 'text/html;profile=mcp-app',
            text: '<main><h1>Quick shell</h1></main>',
          },
        ],
      })
      connect = async () => ({})
    },
  }
  try {
    const { container, unmount } = await renderClient(
      <CodeModeInspector
        initialTrace={{
          kind: 'code_mode_execute_trace',
          call_count: 1,
          calls: [
            {
              id: 'quick-shell::run_command',
              namespace: 'quick-shell',
              tool: 'run_command',
              ok: true,
              elapsed_ms: 18,
              ui: { resourceUri: 'ui://quick-shell/app.html' },
            },
          ],
          result_shape: { type: 'undefined' },
        }}
      />,
    )

    await act(async () => {
      await Promise.resolve()
      await Promise.resolve()
    })

    assert.ok(container.querySelector('[aria-label="Show the details again"]'))
    assert.doesNotMatch(container.textContent ?? '', /run_command/)
    assert.match(container.textContent ?? '', /MCP App/)
    assert.match(container.textContent ?? '', /quick-shell/)
    const iframe = container.querySelector('iframe[title="ui://quick-shell/app.html MCP UI"]')
    assert.ok(iframe)
    const shell = assertIsolatedFrame(iframe)
    const frames = shell.querySelectorAll('iframe')
    assert.equal(frames.length, 1)
    assertIsolatedFrame(frames[0])
    assert.ok((frames[0].getAttribute('srcdoc') ?? '').endsWith('<main><h1>Quick shell</h1></main>'))
    await unmount()
  } finally {
    globalThis.window.ExtApps = undefined
  }
})

test('upstream MCP UI markup stays inside the inner frame and reaches it unchanged', async () => {
  const documents = [
    '"></iframe><script>outside()</script><iframe srcdoc="',
    "'></iframe><img src=x>",
    '&quot;&gt;&lt;/iframe&gt;<b>entity</b> &amp;quot; &#34;&#x22;',
    '--></style></script></title></textarea></head></body></html><p>closed everything</p>',
    '<!doctype html><html lang="en"><head><meta http-equiv="Content-Security-Policy" content="default-src *"></head><body>own policy</body></html>',
    '<main data-x="a&b" title=\'$& $1 $`\'>dollar and ampersand</main>',
  ]
  try {
    for (const text of documents) {
      const { container, unmount } = await renderMcpUi([{ uri: 'ui://demo/app.html', mimeType: 'text/html', text }])
      const outer = container.querySelector('iframe')
      assert.ok(outer)
      const shell = assertIsolatedFrame(outer)
      const inner = shell.querySelectorAll('iframe')
      assert.equal(inner.length, 1, text)
      const elements = [...shell.querySelectorAll('*')].map((element) => element.tagName)
      assert.deepEqual(elements.filter((name) => !['HTML', 'HEAD', 'BODY'].includes(name)), ['META', 'STYLE', 'IFRAME'], text)
      assertIsolatedFrame(inner[0])
      const srcdoc = inner[0].getAttribute('srcdoc') ?? ''
      assert.equal(srcdoc.slice(srcdoc.indexOf('>', srcdoc.indexOf('<meta')) + 1), text)
      await unmount()
    }
  } finally {
    globalThis.window.ExtApps = undefined
  }
})

test('an MCP UI resource without HTML says so', async () => {
  try {
    const { container, unmount } = await renderMcpUi([{ uri: 'ui://demo/app.html', mimeType: 'image/png', blob: 'AA==' }])
    assert.ok(container.querySelector('iframe') === null)
    assert.match(container.textContent ?? '', /The app's card is empty./)
    assert.doesNotMatch(container.textContent ?? '', /reader unavailable/)
    await unmount()
  } finally {
    globalThis.window.ExtApps = undefined
  }
})

test('refreshing a trace with the same MCP UI keeps a restored inspector open', async () => {
  installTestDom()
  const trace = {
    kind: 'code_mode_execute_trace' as const,
    call_count: 1,
    calls: [
      {
        id: 'quick-shell::run_command',
        namespace: 'quick-shell',
        tool: 'run_command',
        ok: true,
        elapsed_ms: 18,
        ui: { resourceUri: 'ui://quick-shell/app.html' },
      },
    ],
    result_shape: { type: 'undefined' as const },
  }
  const { container, rerender, unmount } = await renderClient(
    <CodeModeInspector initialTrace={trace} />,
  )

  assert.ok(container.querySelector('[aria-label="Show the details again"]'))
  await clickButtonByLabel(container, 'Show the details again')
  assert.ok(container.querySelector('[aria-label="Make the details smaller"]'))

  await rerender(
    <CodeModeInspector
      initialTrace={{
        ...trace,
        calls: [{ ...trace.calls[0], elapsed_ms: 24 }],
      }}
    />,
  )

  assert.ok(container.querySelector('[aria-label="Make the details smaller"]'))
  assert.ok(container.querySelector('[aria-label="Show the details again"]') === null)
  await unmount()
})

test('renders the result disclosure with shape summary and expandable value', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [
          { id: 'arcane::containers', namespace: 'arcane', tool: 'containers', ok: true, elapsed_ms: 96 },
        ],
        result: { containers: 24, notified: true },
        result_shape: { type: 'object', key_count: 2, size_bytes: 212, keys: ['containers', 'notified'] },
        input_tokens: 412,
        output_tokens: 96,
        logs_count: 2,
      }}
    />,
  )

  assert.match(container.textContent ?? '', /Result/)
  assert.match(container.textContent ?? '', /object · 2 keys · 212 B — keys: containers, notified/)
  // The result value is collapsed by default.
  assert.doesNotMatch(container.textContent ?? '', /"containers": 24/)
  await clickButton(container, (text) => text.startsWith('Result'))
  assert.match(container.textContent ?? '', /"containers": 24/)
  // Token/log metadata from the trace lands in the footer.
  assert.match(container.textContent ?? '', /412→96 tokens/)
  assert.match(container.textContent ?? '', /2 logs/)
  await unmount()
})

test('renders in-sandbox search results as discovery match rows', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 0,
        calls: [],
        result: {
          results: [
            {
              id: 'unifi::device.list',
              path: 'codemode.unifi.device_list',
              kind: 'tool',
              namespace: 'unifi',
              name: 'device_list',
              description: 'List UniFi devices.',
              signature: 'device_list(params: { site?: string }): Promise<Device[]>',
              score: 0.91,
            },
          ],
          total: 42,
          truncated: true,
        },
        result_shape: { type: 'object', key_count: 3 },
      }}
    />,
  )

  // Discovery runs make zero broker calls — the hits render instead of a
  // bare "No calls were made." line.
  assert.doesNotMatch(container.textContent ?? '', /No calls were made/)
  assert.match(container.textContent ?? '', /1 match/)
  assert.match(container.textContent ?? '', /unifi/)
  assert.match(container.textContent ?? '', /device_list/)
  assert.match(container.textContent ?? '', /List UniFi devices/)
  // Tool detail is collapsed until the row is clicked — like the Result row.
  assert.doesNotMatch(container.textContent ?? '', /Promise<Device\[\]>/)
  await clickButton(container, (text) => text.includes('device_list'))
  assert.match(container.textContent ?? '', /Promise<Device\[\]>/)
  assert.match(container.textContent ?? '', /codemode.unifi.device_list/)
  assert.match(container.textContent ?? '', /score 0.91/)
  await unmount()
})

test('renders the zero-match discovery hint', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 0,
        calls: [],
        result: { results: [], total: 0, truncated: false, hint: 'No matches. Broaden or try synonyms.' },
        result_shape: { type: 'object', key_count: 4 },
      }}
    />,
  )

  assert.match(container.textContent ?? '', /0 matches/)
  assert.match(container.textContent ?? '', /Broaden or try synonyms/)
  await unmount()
})

test('renders the host-delivered tool input behind an Input row', async () => {
  installTestDom()
  let instance:
    | {
        ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
        ontoolinput?: (params: { arguments?: Record<string, unknown> }) => void
        connect: () => Promise<unknown>
      }
    | undefined

  globalThis.window.ExtApps = {
    App: class {
      ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
      ontoolinput?: (params: { arguments?: Record<string, unknown> }) => void
      connect = async () => ({})
      constructor() {
        // eslint-disable-next-line @typescript-eslint/no-this-alias -- capturing the mock instance for later test assertions
        instance = this
      }
    },
  }

  const { container, unmount } = await renderClient(<CodeModeInspector />)

  await act(async () => {
    instance?.ontoolinput?.({
      arguments: { code: 'async () => {\n  return await codemode.unifi.device_list({})\n}' },
    })
    instance?.ontoolresult?.({
      structuredContent: {
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [
          { id: 'unifi::device.list', namespace: 'unifi', tool: 'device.list', ok: true, elapsed_ms: 88 },
        ],
        result: { devices: 12 },
        result_shape: { type: 'object', key_count: 1 },
      },
    })
  })

  assert.match(container.textContent ?? '', /Input/)
  assert.match(container.textContent ?? '', /3 lines/)
  // The snippet is collapsed until the Input row is expanded.
  assert.doesNotMatch(container.textContent ?? '', /device_list\(\{\}\)/)
  await clickButton(container, (text) => text.startsWith('Input'))
  assert.match(container.textContent ?? '', /await codemode.unifi.device_list\(\{\}\)/)
  await unmount()
})

test('hydrates the Input row from window.openai.toolInput', async () => {
  installTestDom()
  globalThis.window.openai = {
    toolInput: { code: 'async () => 1' },
    toolOutput: {
      kind: 'code_mode_execute_trace',
      call_count: 0,
      calls: [],
      result: 1,
      result_shape: { type: 'number', size_bytes: 1 },
    },
  }
  try {
    const { container, unmount } = await renderClient(<CodeModeInspector />)
    assert.match(container.textContent ?? '', /Input/)
    await clickButton(container, (text) => text.startsWith('Input'))
    assert.match(container.textContent ?? '', /async \(\) => 1/)
    await unmount()
  } finally {
    globalThis.window.openai = undefined
  }
})

test('renders describe results as markdown behind the result row', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 0,
        calls: [],
        result: {
          id: 'unifi::device.list',
          kind: 'tool',
          path: 'codemode.unifi.device_list',
          markdown: '# device_list\n\nList UniFi devices.',
        },
        result_shape: { type: 'object', key_count: 4 },
      }}
    />,
  )

  assert.match(container.textContent ?? '', /describe/)
  await clickButton(container, (text) => text.startsWith('Result'))
  // Rendered as markdown: the heading text appears without the '#' marker.
  assert.match(container.textContent ?? '', /device_list/)
  assert.doesNotMatch(container.textContent ?? '', /# device_list/)
  assert.match(container.textContent ?? '', /List UniFi devices/)
  await unmount()
})

test('selects the latest history entry and shows failure metadata', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_history',
        entries: [
          {
            seq: 6,
            kind: 'execute',
            ok: true,
            elapsed_ms: 921,
            calls: [{ id: 'gotify::message.create', ok: true, elapsed_ms: 903 }],
          },
          {
            seq: 7,
            kind: 'execute',
            ok: false,
            elapsed_ms: 1243,
            error_kind: 'upstream_timeout',
            calls: [
              {
                id: 'gateway_alpha::downloader_beta.transfer_info',
                ok: false,
                elapsed_ms: 1010,
                error_kind: 'upstream_timeout',
                params: { instance: 'default' },
              },
            ],
          },
        ],
      }}
    />,
  )

  // The latest entry (#7, failed) is selected by default.
  assert.match(container.textContent ?? '', /upstream_timeout/)
  assert.match(container.textContent ?? '', /1.24 s/)
  // upstream/tool are derived from the history call id.
  assert.match(container.textContent ?? '', /gateway_alpha/)
  assert.match(container.textContent ?? '', /downloader_beta.transfer_info/)
  assert.match(container.textContent ?? '', /The result was not kept/)
  assert.match(container.textContent ?? '', /#6/)
  assert.match(container.textContent ?? '', /#7/)

  // Switching to #6 shows that entry's calls.
  await clickButton(container, (text) => text === 'Run #6')
  assert.match(container.textContent ?? '', /message.create/)
  await unmount()
})

test('joins a live trace to its history entry for elapsed and chip labeling', async () => {
  installTestDom()
  let instance:
    | {
        ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
        connect: () => Promise<unknown>
      }
    | undefined

  globalThis.window.ExtApps = {
    App: class {
      ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
      connect = async () => ({})
      constructor() {
        // eslint-disable-next-line @typescript-eslint/no-this-alias -- capturing the mock instance for later test assertions
        instance = this
      }
    },
  }

  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_history',
        entries: [
          {
            seq: 8,
            kind: 'execute',
            ok: true,
            elapsed_ms: 921,
            calls: [{ id: 'gotify::message.create', ok: true, elapsed_ms: 903 }],
          },
          {
            seq: 9,
            kind: 'execute',
            ok: true,
            elapsed_ms: 348,
            execution_id: 'exec-9',
            calls: [{ id: 'arcane::containers', ok: true, elapsed_ms: 96 }],
          },
        ],
      }}
    />,
  )

  await act(async () => {
    instance?.ontoolresult?.({
      structuredContent: {
        kind: 'code_mode_execute_trace',
        call_count: 1,
        execution_id: 'exec-9',
        calls: [
          { id: 'arcane::containers', namespace: 'arcane', tool: 'containers', ok: true, elapsed_ms: 96 },
        ],
        result: { containers: 24 },
        result_shape: { type: 'object', key_count: 1 },
      },
    })
  })

  // Elapsed comes from the matching history entry; the chip is marked live.
  assert.match(container.textContent ?? '', /348 ms/)
  assert.match(container.textContent ?? '', /Run #9 · live/)
  assert.match(container.textContent ?? '', /Result/)
  // A rendered trace proves the bridge works — no status badge.
  assert.doesNotMatch(container.textContent ?? '', /connected/i)
  await unmount()
})

test('keeps an unmatched live trace selectable alongside history', async () => {
  installTestDom()
  let instance:
    | {
        ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
        connect: () => Promise<unknown>
      }
    | undefined

  globalThis.window.ExtApps = {
    App: class {
      ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
      connect = async () => ({})
      constructor() {
        // eslint-disable-next-line @typescript-eslint/no-this-alias -- capturing the mock instance for later test assertions
        instance = this
      }
    },
  }

  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_history',
        entries: [
          {
            seq: 6,
            kind: 'execute',
            ok: true,
            elapsed_ms: 921,
            execution_id: 'exec-6',
            calls: [{ id: 'gotify::message.create', ok: true, elapsed_ms: 903 }],
          },
        ],
      }}
    />,
  )

  await act(async () => {
    instance?.ontoolresult?.({
      structuredContent: {
        kind: 'code_mode_execute_trace',
        call_count: 1,
        execution_id: 'exec-live',
        calls: [
          { id: 'arcane::containers', namespace: 'arcane', tool: 'containers', ok: true, elapsed_ms: 96 },
        ],
        result: { containers: 24 },
      },
    })
  })

  assert.match(container.textContent ?? '', /Run #6/)
  assert.match(container.textContent ?? '', /Live/)
  assert.match(container.textContent ?? '', /containers/)

  await clickButton(container, (text) => text === 'Run #6')
  assert.match(container.textContent ?? '', /message.create/)
  assert.doesNotMatch(container.textContent ?? '', /containers/)

  await clickButton(container, (text) => text === 'Live')
  assert.match(container.textContent ?? '', /containers/)
  await unmount()
})

test('hides the session strip when there is only a single run', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [{ id: 'arcane::containers', namespace: 'arcane', tool: 'containers', ok: true, elapsed_ms: 96 }],
        input_tokens: 42,
        output_tokens: 68,
      }}
    />,
  )

  // One run has nothing to switch between — no Session label, no lone chip.
  assert.doesNotMatch(container.textContent ?? '', /Session/)
  assert.doesNotMatch(container.textContent ?? '', /\blive\b/)
  // Token meta stays in the one-line command bar.
  assert.match(container.textContent ?? '', /42→68 tokens/)
  await unmount()
})

test('renders a failed-run trace with auto-expanded failing call', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 2,
        error_kind: 'timeout',
        elapsed_ms: 30012,
        calls: [
          {
            id: 'gateway_alpha::hidden_upstream.series.list',
            namespace: 'gateway_alpha',
            tool: 'hidden_upstream.series.list',
            ok: true,
            elapsed_ms: 214,
            start_ms: 0,
          },
          {
            id: 'gateway_alpha::downloader_beta.transfer_info',
            namespace: 'gateway_alpha',
            tool: 'downloader_beta.transfer_info',
            ok: false,
            elapsed_ms: 1010,
            start_ms: 226,
            error_kind: 'upstream_timeout',
            params: { instance: 'default' },
          },
        ],
      }}
    />,
  )

  // Trace-level error kind wins the header; elapsed comes from the trace.
  assert.match(container.textContent ?? '', /timeout/)
  assert.match(container.textContent ?? '', /30.01 s/)
  // The failing call is auto-expanded — its error kind and params are visible
  // without a click.
  assert.match(container.textContent ?? '', /upstream_timeout/)
  assert.match(container.textContent ?? '', /"instance": "default"/)
  await unmount()
})

test('renders artifact receipts behind an Artifacts row', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 0,
        calls: [],
        result: { ok: true },
        result_shape: { type: 'object', key_count: 1, truncated: true },
        artifacts: [{ path: 'report.md', content_type: 'text/markdown', bytes: 2048 }],
      }}
    />,
  )

  assert.match(container.textContent ?? '', /Artifacts/)
  assert.match(container.textContent ?? '', /1 file/)
  // result_shape.truncated surfaces as a chip on the Result row.
  assert.match(container.textContent ?? '', /truncated/)
  // Receipt detail is collapsed until expanded.
  assert.doesNotMatch(container.textContent ?? '', /text\/markdown/)
  await clickButton(container, (text) => text.startsWith('Artifacts'))
  assert.match(container.textContent ?? '', /report.md/)
  assert.match(container.textContent ?? '', /text\/markdown/)
  assert.match(container.textContent ?? '', /2048 B/)
  await unmount()
})

test('code blocks carry a copy affordance', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [
          {
            id: 'arcane::containers',
            namespace: 'arcane',
            tool: 'containers',
            ok: true,
            elapsed_ms: 96,
            params: { action: 'list' },
          },
        ],
      }}
    />,
  )

  await clickButton(container, (text) => text.includes('containers'))
  assert.ok(container.querySelector('[aria-label="Copy"]'))
  await unmount()
})

test('restarts copy feedback and clears its timer on unmount', async () => {
  installTestDom()
  Object.defineProperty(globalThis.navigator, 'clipboard', {
    configurable: true,
    value: { writeText: async () => undefined },
  })
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [
          {
            id: 'arcane::containers',
            namespace: 'arcane',
            tool: 'containers',
            ok: true,
            elapsed_ms: 96,
            params: { action: 'list' },
          },
        ],
      }}
    />,
  )

  await clickButton(container, (text) => text.includes('containers'))
  await clickButtonByLabel(container, 'Copy')
  await new Promise((resolve) => setTimeout(resolve, 700))
  await clickButtonByLabel(container, 'Copy')
  await new Promise((resolve) => setTimeout(resolve, 600))
  assert.ok(container.querySelector('.lucide-check'), 'the second copy should restart feedback timing')
  await unmount()
  await new Promise((resolve) => setTimeout(resolve, 650))
})

test('a copy that fails says so next to the block, and a later copy clears it', async () => {
  installTestDom()
  const setClipboard = (value: unknown) =>
    Object.defineProperty(globalThis.navigator, 'clipboard', { configurable: true, value })
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [{ id: 'arcane::containers', ok: true, elapsed_ms: 96, params: { action: 'list' } }],
      }}
    />,
  )
  const alert = () => container.querySelector('[role="alert"]')?.textContent
  await clickButton(container, (text) => text.includes('containers'))

  setClipboard(undefined)
  await clickButtonByLabel(container, 'Copy')
  assert.equal(alert(), 'Could not copy: This browser does not allow copying.')

  setClipboard({ writeText: async () => { throw new Error('Write permission denied.') } })
  await clickButtonByLabel(container, 'Copy')
  assert.equal(alert(), 'Could not copy: Write permission denied.')
  assert.ok(container.querySelector('button[aria-label="Copy"] .lucide-check') === null)

  setClipboard({ writeText: async () => undefined })
  await clickButtonByLabel(container, 'Copy')
  assert.equal(alert(), undefined)
  assert.ok(container.querySelector('button[aria-label="Copy"] .lucide-check'))
  await unmount()
})

test('unmounting while a copy is pending neither warns nor schedules feedback', async () => {
  installTestDom()
  let resolveWrite: (() => void) | undefined
  Object.defineProperty(globalThis.navigator, 'clipboard', {
    configurable: true,
    value: {
      writeText: () =>
        new Promise<void>((resolve) => {
          resolveWrite = resolve
        }),
    },
  })
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [
          {
            id: 'arcane::containers',
            namespace: 'arcane',
            tool: 'containers',
            ok: true,
            elapsed_ms: 96,
            params: { action: 'list' },
          },
        ],
      }}
    />,
  )

  await clickButton(container, (text) => text.includes('containers'))
  await clickButtonByLabel(container, 'Copy')
  // Unmount before the clipboard write resolves — cleanup runs first, then the
  // .then callback fires against the unmounted code block.
  await unmount()

  const scheduledDelays: (number | undefined)[] = []
  const originalSetTimeout = globalThis.setTimeout
  const errors: unknown[][] = []
  const originalConsoleError = console.error
  globalThis.setTimeout = ((handler: () => void, delay?: number) => {
    scheduledDelays.push(delay)
    return originalSetTimeout(handler, delay)
  }) as typeof globalThis.setTimeout
  console.error = (...args: unknown[]) => {
    errors.push(args)
  }
  try {
    assert.ok(resolveWrite, 'copy click must reach clipboard.writeText')
    resolveWrite()
    await Promise.resolve()
    await Promise.resolve()
  } finally {
    globalThis.setTimeout = originalSetTimeout
    console.error = originalConsoleError
  }
  assert.deepEqual(errors, [], 'resolving the copy after unmount must not warn')
  assert.ok(
    !scheduledDelays.includes(1200),
    'the copied-feedback timer must not be scheduled after unmount',
  )
})

test('renders parser warnings for dropped history rows', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(
    <CodeModeInspector
      initialTrace={{
        kind: 'code_mode_history',
        entries: [
          { seq: 1, kind: 'search', ok: true, elapsed_ms: 3 },
          { seq: 2, kind: 'unknown', ok: true, elapsed_ms: 3 },
        ],
      }}
    />,
  )

  assert.match(container.textContent ?? '', /Dropped 1 malformed history entry/)
  await unmount()
})

test('updates from bridge tool results using both structured content field names', async () => {
  installTestDom()
  let instance:
    | {
        ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
        connect: () => Promise<unknown>
      }
    | undefined

  globalThis.window.ExtApps = {
    App: class {
      ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
      connect = async () => ({})
      constructor() {
        // eslint-disable-next-line @typescript-eslint/no-this-alias -- capturing the mock instance for later test assertions
        instance = this
      }
    },
  }

  const { container, unmount } = await renderClient(<CodeModeInspector />)

  await act(async () => {
    instance?.ontoolresult?.({
      structuredContent: {
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [{ id: 'axon::ask', namespace: 'axon', tool: 'ask', ok: true, elapsed_ms: 40 }],
      },
    })
  })

  assert.match(container.textContent ?? '', /ask/)

  await act(async () => {
    instance?.ontoolresult?.({
      structured_content: {
        kind: 'code_mode_execute_trace',
        call_count: 1,
        calls: [
          {
            id: 'github::search_issues',
            namespace: 'github',
            tool: 'search_issues',
            ok: true,
            elapsed_ms: 12,
          },
        ],
      },
    })
  })

  assert.match(container.textContent ?? '', /search_issues/)
  await unmount()
})

test('renders a warning for malformed bridge payloads', async () => {
  installTestDom()
  let instance:
    | {
        ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
        connect: () => Promise<unknown>
      }
    | undefined

  globalThis.window.ExtApps = {
    App: class {
      ontoolresult?: (result: { structuredContent?: unknown; structured_content?: unknown }) => void
      connect = async () => ({})
      constructor() {
        // eslint-disable-next-line @typescript-eslint/no-this-alias -- capturing the mock instance for later test assertions
        instance = this
      }
    },
  }

  const { container, unmount } = await renderClient(<CodeModeInspector />)

  await act(async () => {
    instance?.ontoolresult?.({ structuredContent: { kind: 'tool_explorer' } })
  })

  assert.match(container.textContent ?? '', /A message from the app could not be read/)
  await unmount()
})

test('renders empty state without bridge data', async () => {
  installTestDom()
  const { container, unmount } = await renderClient(<CodeModeInspector />)

  assert.match(container.textContent ?? '', /Waiting for a run to show/)
  await unmount()
})

test('hydrates from window.openai.toolOutput on first paint', async () => {
  installTestDom()
  globalThis.window.openai = {
    toolOutput: {
      kind: 'code_mode_execute_trace',
      call_count: 1,
      calls: [{ id: 'axon::ask', namespace: 'axon', tool: 'ask', ok: true, elapsed_ms: 40 }],
    },
  }
  try {
    const { container, unmount } = await renderClient(<CodeModeInspector />)
    assert.match(container.textContent ?? '', /ask/)
    await unmount()
  } finally {
    globalThis.window.openai = undefined
  }
})

test('updates from the openai:set_globals event detail.globals', async () => {
  installTestDom()
  globalThis.window.openai = { toolOutput: undefined }
  try {
    const { container, unmount } = await renderClient(<CodeModeInspector />)
    // Empty until the host pushes tool output.
    assert.match(container.textContent ?? '', /Waiting for a run to show/)

    await act(async () => {
      globalThis.window.dispatchEvent(
        new globalThis.window.CustomEvent('openai:set_globals', {
          detail: {
            globals: {
              toolOutput: {
                kind: 'code_mode_execute_trace',
                call_count: 1,
                calls: [
                  {
                    id: 'github::search_issues',
                    namespace: 'github',
                    tool: 'search_issues',
                    ok: true,
                    elapsed_ms: 12,
                  },
                ],
              },
            },
          },
        }),
      )
    })

    assert.match(container.textContent ?? '', /search_issues/)
    await unmount()
  } finally {
    globalThis.window.openai = undefined
  }
})

test('surfaces a warning for malformed window.openai payloads', async () => {
  installTestDom()
  globalThis.window.openai = { toolOutput: { kind: 'tool_explorer' } }
  try {
    const { container, unmount } = await renderClient(<CodeModeInspector />)
    assert.match(container.textContent ?? '', /A message from the app could not be read/)
    await unmount()
  } finally {
    globalThis.window.openai = undefined
  }
})

test('clears the trace when openai:set_globals carries a null toolOutput', async () => {
  installTestDom()
  globalThis.window.openai = {
    toolOutput: {
      kind: 'code_mode_execute_trace',
      call_count: 1,
      calls: [{ id: 'axon::ask', namespace: 'axon', tool: 'ask', ok: true, elapsed_ms: 40 }],
    },
  }
  try {
    const { container, unmount } = await renderClient(<CodeModeInspector />)
    assert.match(container.textContent ?? '', /ask/)

    await act(async () => {
      globalThis.window.dispatchEvent(
        new globalThis.window.CustomEvent('openai:set_globals', {
          detail: { globals: { toolOutput: null } },
        }),
      )
    })

    // Host cleared the result — the stale trace is dropped, not left as "connected".
    assert.doesNotMatch(container.textContent ?? '', /axon/)
    assert.match(container.textContent ?? '', /Waiting for a run to show/)
    await unmount()
  } finally {
    globalThis.window.openai = undefined
  }
})

test('openai:set_globals with an unchanged toolOutput preserves expansion state', async () => {
  installTestDom()
  const trace = {
    kind: 'code_mode_execute_trace',
    call_count: 1,
    calls: [
      {
        id: 'arcane::containers',
        namespace: 'arcane',
        tool: 'containers',
        ok: true,
        elapsed_ms: 96,
        params: { action: 'list' },
      },
    ],
  }
  globalThis.window.openai = { toolOutput: trace }
  try {
    const { container, unmount } = await renderClient(<CodeModeInspector />)
    // Expand the call row — its redacted params become visible.
    await clickButton(container, (text) => text.includes('containers'))
    assert.match(container.textContent ?? '', /Inputs, secrets hidden/)

    // The host fires set_globals for ANY global change. A re-broadcast of the
    // same toolOutput must not collapse the operator's open panel.
    await act(async () => {
      globalThis.window.dispatchEvent(
        new globalThis.window.CustomEvent('openai:set_globals', {
          detail: { globals: { toolOutput: trace } },
        }),
      )
    })
    assert.match(container.textContent ?? '', /Inputs, secrets hidden/)

    // Nor may an unrelated-key change, where the sync handler falls back to
    // the unchanged live toolOutput snapshot.
    await act(async () => {
      globalThis.window.dispatchEvent(
        new globalThis.window.CustomEvent('openai:set_globals', {
          detail: { globals: { toolInput: { code: 'async () => 1' } } },
        }),
      )
    })
    assert.match(container.textContent ?? '', /Inputs, secrets hidden/)
    await unmount()
  } finally {
    globalThis.window.openai = undefined
  }
})

test('ignores a stale re-delivery of a superseded execute trace', async () => {
  installTestDom()
  const failed = {
    kind: 'code_mode_execute_trace',
    call_count: 1,
    execution_id: 'exec-stale',
    error_kind: 'timeout',
    calls: [
      {
        id: 'arcane::containers',
        namespace: 'arcane',
        tool: 'containers',
        ok: false,
        elapsed_ms: 30012,
        error_kind: 'timeout',
      },
    ],
  }
  const succeeded = {
    kind: 'code_mode_execute_trace',
    call_count: 1,
    execution_id: 'exec-next',
    calls: [
      { id: 'gotify::message.create', namespace: 'gotify', tool: 'message.create', ok: true, elapsed_ms: 40 },
    ],
  }
  globalThis.window.openai = { toolOutput: failed }
  try {
    const { container, unmount } = await renderClient(<CodeModeInspector />)
    assert.match(container.textContent ?? '', /timeout/)

    const push = async (toolOutput: unknown) => {
      await act(async () => {
        globalThis.window.dispatchEvent(
          new globalThis.window.CustomEvent('openai:set_globals', {
            detail: { globals: { toolOutput } },
          }),
        )
      })
    }

    await push(succeeded)
    assert.match(container.textContent ?? '', /message.create/)
    assert.doesNotMatch(container.textContent ?? '', /timeout/)

    // The failed run arrives again after its successor. Without a host-side
    // sequence number the inspector drops runs it already superseded instead
    // of repainting a red banner over the successful result.
    await push(failed)
    assert.match(container.textContent ?? '', /message.create/)
    assert.doesNotMatch(container.textContent ?? '', /timeout/)
    await unmount()
  } finally {
    globalThis.window.openai = undefined
  }
})

test('an explicit clear resets the superseded set so a re-sent run renders', async () => {
  installTestDom()
  const runA = {
    kind: 'code_mode_execute_trace',
    call_count: 1,
    execution_id: 'exec-a',
    calls: [
      { id: 'arcane::containers', namespace: 'arcane', tool: 'containers', ok: true, elapsed_ms: 21 },
    ],
  }
  const runB = {
    kind: 'code_mode_execute_trace',
    call_count: 1,
    execution_id: 'exec-b',
    calls: [
      { id: 'gotify::message.create', namespace: 'gotify', tool: 'message.create', ok: true, elapsed_ms: 40 },
    ],
  }
  globalThis.window.openai = { toolOutput: runA }
  try {
    const { container, unmount } = await renderClient(<CodeModeInspector />)
    assert.match(container.textContent ?? '', /containers/)

    const push = async (toolOutput: unknown) => {
      await act(async () => {
        globalThis.window.dispatchEvent(
          new globalThis.window.CustomEvent('openai:set_globals', {
            detail: { globals: { toolOutput } },
          }),
        )
      })
    }

    // Run B supersedes run A…
    await push(runB)
    assert.match(container.textContent ?? '', /message.create/)

    // …but an explicit host clear starts a new epoch: the previously
    // superseded run A must render when the host deliberately re-sends it.
    globalThis.window.openai = { toolOutput: undefined }
    await push(null)
    await push(runA)
    assert.match(container.textContent ?? '', /containers/)
    assert.doesNotMatch(container.textContent ?? '', /message.create/)
    await unmount()
  } finally {
    globalThis.window.openai = undefined
  }
})

test('history menu has overflow room and a bounded list when the inspector is minimized', async () => {
  installTestDom()
  globalThis.window.ExtApps = { App: class { connect = async () => ({}) } }
  const view = await renderClient(<CodeModeInspector initialTrace={{
    kind: 'code_mode_history', entries: [1, 2, 3].map(seq => ({
      seq, kind: 'execute', ok: true, elapsed_ms: 2, execution_id: 'made-up-'+seq, calls: [],
    })),
  }} />)
  try {
    await clickButtonByLabel(view.container, 'Make the details smaller')
    const summary = view.container.querySelector('summary[aria-label="Run history"]')!
    assert.ok(summary)
    const details = summary.closest('details')!
    details.setAttribute('open', '')
    const menu = details.querySelector('div')!
    assert.match(details.closest('section')?.className ?? '', /has-\[details\[data-run-menu\]\[open\]\]:overflow-visible/)
    assert.match(menu.className, /max-h-56/)
    assert.match(menu.className, /overflow-y-auto/)
    assert.match(menu.textContent ?? '', /Run #1.*Run #2.*Run #3/)
    assert.ok(view.container.querySelector('[aria-label="Show the details again"]'))
  } finally { await view.unmount() }
})
