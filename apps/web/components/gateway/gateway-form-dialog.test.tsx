import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { act } from 'react'
import { SWRConfig } from 'swr'
import { Window } from 'happy-dom'

import type {
  CreateGatewayInput,
  Gateway,
  GatewayWriteConfig,
  ProtectedMcpRoute,
  UpdateGatewayInput,
} from '@/lib/types/gateway'

const TEST_PROTECTED_MCP_HOST = 'mcp.example.test'

process.env.NEXT_PUBLIC_PROTECTED_MCP_HOST = TEST_PROTECTED_MCP_HOST

test('new custom URL auto-switches to OAuth and shows blocked popup fallback', async () => {
  const window = installGatewayDialogDom()
  let openCalls = 0
  Object.defineProperty(window, 'open', {
    configurable: true,
    value: () => {
      openCalls += 1
      return null
    },
  })

  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return new Response(JSON.stringify([]), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      })
    }
    if (path === '/v1/gateway/oauth/probe') {
      return new Response(JSON.stringify({
        upstream: 'github',
        url: 'https://github.example/mcp',
        oauth_discovered: true,
        issuer: 'https://github.example',
        scopes: ['mcp:read'],
        registration_strategy: 'dynamic',
      }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      })
    }
    if (path === '/v1/gateway/oauth/start') {
      return new Response(JSON.stringify({
        authorization_url: 'https://github.example/oauth/authorize',
      }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      })
    }
    return new Response(JSON.stringify([]), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    })
  }) as typeof fetch

  try {
    const view = await renderOpenGatewayDialog()
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(urlInput)

    await act(async () => {
      const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set
      setValue?.call(urlInput, 'https://github.example/mcp')
      urlInput.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'https://github.example/mcp' }) as unknown as Event)
      await new Promise((resolve) => setTimeout(resolve, 700))
    })

    await waitFor(() => {
      assert.match(document.body.textContent ?? '', /OAuth \(MCP\)/)
      assert.match(document.body.textContent ?? '', /OAuth detected\. Click to authorize; the browser blocked the automatic popup\./)
      assert.match(document.body.textContent ?? '', /Click to authorize/)
      assert.equal(openCalls, 1)
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('stale delayed OAuth probe cannot auto-connect the previous URL', async () => {
  const window = installGatewayDialogDom()
  const openCalls: string[] = []
  Object.defineProperty(window, 'open', {
    configurable: true,
    value: (url?: string | URL) => {
      openCalls.push(String(url))
      return null
    },
  })

  const originalFetch = globalThis.fetch
  let firstProbeResolve: ((response: Response) => void) | null = null
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      const body = JSON.parse(String(init?.body ?? '{}')) as { url: string }
      if (body.url === 'https://old.example/mcp') {
        return new Promise<Response>((resolve) => {
          firstProbeResolve = resolve
        })
      }
      return jsonResponse({
        upstream: 'new',
        url: body.url,
        oauth_discovered: false,
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const view = await renderOpenGatewayDialog()
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(urlInput)

    await setInputValue(window, urlInput, 'https://old.example/mcp')
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 650))
    })
    await setInputValue(window, urlInput, 'https://new.example/mcp')
    await act(async () => {
      firstProbeResolve?.(jsonResponse({
        upstream: 'old',
        url: 'https://old.example/mcp',
        oauth_discovered: true,
        issuer: 'https://old.example',
      }))
      await new Promise((resolve) => setTimeout(resolve, 700))
    })

    await waitFor(() => {
      assert.doesNotMatch(document.body.textContent ?? '', /OAuth \(MCP\)/)
      assert.deepEqual(openCalls, [])
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('auto OAuth opens authorization URL when popups are allowed', async () => {
  const window = installGatewayDialogDom()
  const openCalls: string[] = []
  const tabs: Array<{ closed: boolean; opener: unknown; location: { href: string }; close: () => void }> = []
  Object.defineProperty(window, 'open', {
    configurable: true,
    value: (url?: string | URL) => {
      openCalls.push(String(url))
      const tab = {
        closed: false,
        opener: window,
        location: { href: '' },
        close: () => {},
      }
      tabs.push(tab)
      return tab
    },
  })

  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'github',
        url: 'https://github.example/mcp',
        oauth_discovered: true,
        issuer: 'https://github.example',
        scopes: ['mcp:read'],
        registration_strategy: 'dynamic',
      })
    }
    if (path === '/v1/gateway/oauth/start') {
      return jsonResponse({ authorization_url: 'https://github.example/oauth/authorize' })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const view = await renderOpenGatewayDialog()
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(urlInput)

    await setInputValue(window, urlInput, 'https://github.example/mcp')

    await waitFor(() => {
      assert.deepEqual(openCalls, ['about:blank'])
      assert.equal(tabs[0]?.opener, null)
      assert.equal(tabs[0]?.location.href, 'https://github.example/oauth/authorize')
      assert.match(document.body.textContent ?? '', /Waiting\.\.\./)
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('renaming a gateway invalidates an in-flight OAuth start', async () => {
  const window = installGatewayDialogDom()
  const openedTabs: string[] = []
  Object.defineProperty(window, 'open', {
    configurable: true,
    value: (url?: string | URL) => {
      openedTabs.push(String(url))
      return { closed: false, opener: window, location: { href: '' }, close: () => {} }
    },
  })

  const originalFetch = globalThis.fetch
  let startResolve: ((response: Response) => void) | null = null
  let signalStartCalled: (() => void) | null = null
  const startCalled = new Promise<void>((resolve) => { signalStartCalled = resolve })
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') return gatewayActionResponse(init, {})
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'old-name',
        url: 'https://github.example/mcp',
        oauth_discovered: true,
        issuer: 'https://github.example',
      })
    }
    if (path === '/v1/gateway/oauth/start') {
      return new Promise<Response>((resolve) => {
        startResolve = resolve
        signalStartCalled?.()
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const view = await renderOpenGatewayDialog()
    const nameInput = document.querySelector('#name') as HTMLInputElement | null
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(nameInput)
    assert.ok(urlInput)
    await setInputValue(window, nameInput, 'old-name')
    await setInputValue(window, urlInput, 'https://github.example/mcp')
    await waitForSignal(startCalled, 'OAuth start request')
    assert.ok(startResolve)
    await setInputValue(window, nameInput, 'new-name')
    await act(async () => {
      startResolve?.(jsonResponse({ authorization_url: 'https://github.example/oauth/authorize' }))
      await new Promise((resolve) => setTimeout(resolve, 0))
    })

    assert.deepEqual(openedTabs, [])
    assert.doesNotMatch(document.body.textContent ?? '', /Waiting\.\.\./)
    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('switching away from OAuth invalidates an in-flight OAuth start', async () => {
  const window = installGatewayDialogDom()
  const openedTabs: string[] = []
  Object.defineProperty(window, 'open', {
    configurable: true,
    value: (url?: string | URL) => {
      openedTabs.push(String(url))
      return { closed: false, opener: window, location: { href: '' }, close: () => {} }
    },
  })

  const originalFetch = globalThis.fetch
  let startResolve: ((response: Response) => void) | null = null
  let signalStartCalled: (() => void) | null = null
  const startCalled = new Promise<void>((resolve) => { signalStartCalled = resolve })
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') return gatewayActionResponse(init, {})
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'github',
        url: 'https://github.example/mcp',
        oauth_discovered: true,
        issuer: 'https://github.example',
      })
    }
    if (path === '/v1/gateway/oauth/start') {
      return new Promise<Response>((resolve) => {
        startResolve = resolve
        signalStartCalled?.()
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const view = await renderOpenGatewayDialog()
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(urlInput)
    await setInputValue(window, urlInput, 'https://github.example/mcp')
    await waitForSignal(startCalled, 'OAuth start request')
    assert.ok(startResolve)
    await act(async () => {
      const authSelect = document.querySelector('[role="combobox"]') as HTMLElement | null
      assert.ok(authSelect)
      authSelect.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
      const noAuth = [...document.querySelectorAll('[role="option"]')]
        .find((option) => option.textContent?.includes('No auth')) as HTMLElement | undefined
      assert.ok(noAuth)
      noAuth.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
      startResolve?.(jsonResponse({ authorization_url: 'https://github.example/oauth/authorize' }))
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    assert.deepEqual(openedTabs, [])
    assert.doesNotMatch(document.body.textContent ?? '', /Waiting\.\.\./)
    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('blocked OAuth popup can be retried from a user click', async () => {
  const window = installGatewayDialogDom()
  const tabs: Array<{ closed: boolean; location: { href: string }; close: () => void }> = []
  let openCalls = 0
  Object.defineProperty(window, 'open', {
    configurable: true,
    value: (url?: string | URL) => {
      openCalls += 1
      if (openCalls === 1) return null
      const tab = { closed: false, location: { href: String(url) }, close: () => {} }
      tabs.push(tab)
      return tab
    },
  })

  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'github',
        url: 'https://github.example/mcp',
        oauth_discovered: true,
        issuer: 'https://github.example',
        scopes: ['mcp:read'],
        registration_strategy: 'dynamic',
      })
    }
    if (path === '/v1/gateway/oauth/start') {
      return jsonResponse({ authorization_url: 'https://github.example/oauth/authorize' })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const view = await renderOpenGatewayDialog()
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(urlInput)
    await setInputValue(window, urlInput, 'https://github.example/mcp')

    await waitFor(() => {
      assert.match(document.body.textContent ?? '', /Click to authorize/)
    })

    const retry = [...document.querySelectorAll('button')]
      .find((button) => button.textContent?.includes('Click to authorize')) as HTMLButtonElement | undefined
    assert.ok(retry)
    await act(async () => {
      retry.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })

    await waitFor(() => {
      assert.equal(openCalls, 2)
      assert.equal(tabs[0]?.location.href, 'https://github.example/oauth/authorize')
      assert.match(document.body.textContent ?? '', /Waiting\.\.\./)
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('a protected subset keeps the ID and accepts a label without changing routing', async () => {
  const route: ProtectedMcpRoute = {
    ...protectedRouteFixture('happier', '/team', 'unused'),
    upstream: null,
    target: { kind: 'gateway_subset', upstreams: ['linear'] },
    protected_upstream_ids: ['linear'],
  }
  await withGatewayDialog(gatewayFixture('linear'), async ({ window, saves }) => {
    const id = document.querySelector<HTMLInputElement>('#name')!
    await waitFor(() => assert.ok(id.readOnly))
    assert.match(document.body.textContent ?? '', /happier uses this ID/)
    assert.equal(document.querySelector<HTMLInputElement>('#protected-public-path')!.value, '')
    assert.doesNotMatch(document.body.textContent ?? '', /Not published/)
    await enterEnvironment(window, 'GOTIFY_URL=https://linear.example/mcp')
    assert.equal(id.value, 'linear')
    await setInputValue(window, document.querySelector<HTMLInputElement>('#display_name')!, 'Linear Issues')
    await clickSave()
    await waitFor(() => assert.equal(saves.length, 1))
    assert.equal(saves[0].name, 'linear')
    assert.equal(saves[0].display_name, 'Linear Issues')
    assert.equal(saves[0].protected_route, undefined)
  }, { protectedRoutes: [route] })
})

test('a disabled subset does not lock the gateway ID', async () => {
  await withGatewayDialog(gatewayFixture('linear'), async ({ window, saves }) => {
    const id = document.querySelector<HTMLInputElement>('#name')!
    await setInputValue(window, id, 'new-linear')
    await clickSave()
    await waitFor(() => assert.equal(saves[0]?.name, 'new-linear'))
  }, { protectedRoutes: [{
    ...protectedRouteFixture('happier', '/team', 'unused'),
    enabled: false,
    upstream: null,
    target: { kind: 'gateway_subset', upstreams: ['linear'] },
  }] })
})

test('unchanged protected paths omit the nested policy mutation on ordinary edits', async () => {
  installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (_input, init) => gatewayActionResponse(init, {
    protectedRoutes: [protectedRouteFixture('old-route', '/old', 'tools')],
  })) as typeof fetch
  try {
    const inputs: Array<CreateGatewayInput | UpdateGatewayInput> = []
    const view = await renderOpenGatewayDialog(gatewayFixture('tools'), async input => { inputs.push(input) })
    await waitFor(() => assert.equal((document.querySelector('#protected-public-path') as HTMLInputElement).value, 'old'))
    await clickSave()
    await waitFor(() => assert.equal(inputs.length, 1))
    assert.equal('protected_route' in inputs[0], false)
    await view.unmount()
  } finally { globalThis.fetch = originalFetch }
})

test('saving a changed protected route sends it in the atomic gateway save', async () => {
  const window = installGatewayDialogDom()
  const actions: string[] = []
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {
        protectedRoutes: [protectedRouteFixture('old-route', '/old', 'tools')],
        onAction: (action) => actions.push(action),
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: unknown[] = []
    const view = await renderOpenGatewayDialog(gatewayFixture('tools'), async (input) => {
      onSaveInputs.push(input)
    })

    const pathInput = document.querySelector('#protected-public-path') as HTMLInputElement | null
    assert.ok(pathInput)
    await waitFor(() => assert.equal(pathInput.value, 'old'))
    await setInputValue(window, pathInput, 'new')

    await clickSave()

    await waitFor(() => {
      assert.deepEqual(onSaveInputs.map(() => 'save'), ['save'])
      const saved = onSaveInputs[0] as { protected_route?: { operation: string; name: string; route: { public_path: string } } }
      assert.equal(saved.protected_route?.operation, 'upsert')
      assert.equal(saved.protected_route?.name, 'old-route')
      assert.equal(saved.protected_route?.route.public_path, '/new')
      assert.ok(!actions.includes('gateway.protected_route.update'))
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('clearing a protected route removes the existing route after saving', async () => {
  const window = installGatewayDialogDom()
  const actions: string[] = []
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {
        protectedRoutes: [protectedRouteFixture('old-route', '/old', 'tools')],
        onAction: (action) => actions.push(action),
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: unknown[] = []
    const view = await renderOpenGatewayDialog(gatewayFixture('tools'), async (input) => {
      onSaveInputs.push(input)
    })

    const pathInput = document.querySelector('#protected-public-path') as HTMLInputElement | null
    assert.ok(pathInput)
    await waitFor(() => assert.equal(pathInput.value, 'old'))
    await setInputValue(window, pathInput, '')

    await clickSave()

    await waitFor(() => {
      assert.deepEqual(onSaveInputs.map(() => 'save'), ['save'])
      assert.deepEqual((onSaveInputs[0] as { protected_route: unknown }).protected_route, { operation: 'remove', name: 'old-route' })
      assert.ok(!actions.includes('gateway.protected_route.remove'))
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

for (const code of ['conflict', 'access_setup_required']) {
  test(`a rejected atomic save keeps its draft without retrying or compensating (${code})`, async () => {
    const window = installGatewayDialogDom()
    const actions: string[] = []
    const originalFetch = globalThis.fetch
    globalThis.fetch = (async (_input, init) => gatewayActionResponse(init, {
      protectedRoutes: [protectedRouteFixture('old-route', '/old', 'tools')],
      onAction: action => actions.push(action),
    })) as typeof fetch
    try {
      let saves = 0
      const view = await renderOpenGatewayDialog(gatewayFixture('tools'), async input => {
        saves++
        assert.equal(input.protected_route?.operation, 'upsert')
        throw Object.assign(new Error('Atomic route save failed'), { status: 409, code })
      })
      const pathInput = document.querySelector('#protected-public-path') as HTMLInputElement
      await waitFor(() => assert.equal(pathInput.value, 'old'))
      await setInputValue(window, pathInput, 'new')
      await clickSave()
      await waitFor(() => assert.match(document.body.textContent ?? '', /Atomic route save failed/))
      assert.equal(saves, 1)
      assert.equal(pathInput.value, 'new')
      assert.ok(document.querySelector('[role="dialog"]'))
      assert.deepEqual(actions.filter(action => action.startsWith('gateway.protected_route.')), ['gateway.protected_route.list_state'])
      await view.unmount()
    } finally { globalThis.fetch = originalFetch }
  })
}

test('closing the dialog aborts an in-flight gateway connection test', async () => {
  installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  let testSignal: AbortSignal | undefined
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      const body = JSON.parse(String(init.body ?? '{}')) as { action?: string }
      if (body.action === 'gateway.test') {
        testSignal = init.signal ?? undefined
        return new Promise<Response>((_resolve, reject) => {
          testSignal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), { once: true })
        })
      }
      return gatewayActionResponse(init, {})
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const view = await renderOpenGatewayDialog(gatewayFixture('tools'))
    const testButton = [...document.querySelectorAll('button')]
      .find((button) => button.textContent?.trim() === 'Test') as HTMLButtonElement | undefined
    assert.ok(testButton)
    await act(async () => { testButton.click() })
    await waitFor(() => assert.ok(testSignal))

    const cancelButton = [...document.querySelectorAll('button')]
      .find((button) => button.textContent?.trim() === 'Cancel') as HTMLButtonElement | undefined
    assert.ok(cancelButton)
    await act(async () => { cancelButton.click() })
    assert.equal(testSignal?.aborted, true)
    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('saving a custom HTTP server with no auth sends no bearer credential', async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'deepwiki',
        url: 'https://mcp.deepwiki.com/mcp',
        oauth_discovered: false,
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: unknown[] = []
    const view = await renderOpenGatewayDialog(null, async (input) => {
      onSaveInputs.push(input)
    })

    const nameInput = document.querySelector('#name') as HTMLInputElement | null
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(nameInput)
    assert.ok(urlInput)

    await setInputValue(window, nameInput, 'deepwiki')
    await setInputValue(window, urlInput, 'https://mcp.deepwiki.com/mcp')
    await clickSave()

    await waitFor(() => {
      assert.equal(onSaveInputs.length, 1)
      assert.deepEqual(onSaveInputs[0], {
        name: 'deepwiki',
        display_name: null,
        transport: 'http',
        config: {
          url: 'https://mcp.deepwiki.com/mcp',
          bearer_token_env: null,
          bearer_token_value: undefined,
          oauth: undefined,
          proxy_resources: true,
          proxy_prompts: true,
          proxy_skills: false,
          expose_skills: null,
          proxy_apps: false,
        },
      })
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('saving a custom server saves the MCP App trust toggle', async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'deepwiki',
        url: 'https://mcp.deepwiki.com/mcp',
        oauth_discovered: false,
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: unknown[] = []
    const view = await renderOpenGatewayDialog(null, async (input) => {
      onSaveInputs.push(input)
    })

    const nameInput = document.querySelector('#name') as HTMLInputElement | null
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    const proxyAppsSwitch = document.querySelector('#proxy-apps') as HTMLElement | null
    assert.ok(nameInput)
    assert.ok(urlInput)
    assert.ok(proxyAppsSwitch)

    await setInputValue(window, nameInput, 'deepwiki')
    await setInputValue(window, urlInput, 'https://mcp.deepwiki.com/mcp')
    await act(async () => {
      proxyAppsSwitch.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    await clickSave()

    await waitFor(() => {
      assert.equal(onSaveInputs.length, 1)
      assert.equal((onSaveInputs[0] as CreateGatewayInput).config.proxy_apps, true)
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('saving a custom server shares it only when the toggle is on', async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'deepwiki',
        url: 'https://mcp.deepwiki.com/mcp',
        oauth_discovered: false,
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: unknown[] = []
    const view = await renderOpenGatewayDialog(null, async (input) => {
      onSaveInputs.push(input)
    })

    const nameInput = document.querySelector('#name') as HTMLInputElement | null
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    const shareSwitch = document.querySelector('#share-with-members') as HTMLElement | null
    assert.ok(nameInput)
    assert.ok(urlInput)
    assert.ok(shareSwitch)

    await setInputValue(window, nameInput, 'deepwiki')
    await setInputValue(window, urlInput, 'https://mcp.deepwiki.com/mcp')
    await act(async () => {
      shareSwitch.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    await clickSave()

    await waitFor(() => {
      assert.equal(onSaveInputs.length, 1)
      assert.equal((onSaveInputs[0] as CreateGatewayInput).config.share_with_members, true)
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('saving a custom server preserves Agent Skills trust and exposure patterns', async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'skills-mcp',
        url: 'https://skills.example/mcp',
        oauth_discovered: false,
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: unknown[] = []
    const view = await renderOpenGatewayDialog(null, async (input) => {
      onSaveInputs.push(input)
    })

    const nameInput = document.querySelector('#name') as HTMLInputElement | null
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    const proxySkillsSwitch = document.querySelector('#proxy-skills') as HTMLElement | null
    assert.ok(nameInput)
    assert.ok(urlInput)
    assert.ok(proxySkillsSwitch)

    await setInputValue(window, nameInput, 'skills-mcp')
    await setInputValue(window, urlInput, 'https://skills.example/mcp')
    await act(async () => {
      proxySkillsSwitch.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })

    const exposeAllSkillsSwitch = document.querySelector('#expose-all-skills') as HTMLElement | null
    assert.ok(exposeAllSkillsSwitch)
    await act(async () => {
      exposeAllSkillsSwitch.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })

    const exposeSkillsInput = document.querySelector('#expose-skills') as HTMLInputElement | null
    assert.ok(exposeSkillsInput)
    await setInputValue(window, exposeSkillsInput, 'review-*, deploy, review-*')
    await clickSave()

    await waitFor(() => {
      assert.equal(onSaveInputs.length, 1)
      const config = (onSaveInputs[0] as CreateGatewayInput).config
      assert.equal(config.proxy_skills, true)
      assert.deepEqual(config.expose_skills, ['review-*', 'deploy'])
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('inline environment editor applies HTTP env vars to gateway saves', async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'gdrive',
        url: 'https://drivemcp.googleapis.com/mcp/v1',
        oauth_discovered: false,
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: unknown[] = []
    const view = await renderOpenGatewayDialog(null, async (input) => {
      onSaveInputs.push(input)
    })

    const nameInput = document.querySelector('#name') as HTMLInputElement | null
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(nameInput)
    assert.ok(urlInput)

    await setInputValue(window, nameInput, 'gdrive')
    await setInputValue(window, urlInput, 'https://drivemcp.googleapis.com/mcp/v1')
    const environmentSummary = [...document.querySelectorAll('summary')]
      .find((item) => item.textContent?.includes('Environment')) as HTMLElement | undefined
    assert.ok(environmentSummary)
    await act(async () => {
      environmentSummary.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    const envInput = document.querySelector('textarea') as HTMLTextAreaElement | null
    assert.ok(envInput)
    await setTextareaValue(window, envInput, 'GOOGLE_APPLICATION_CREDENTIALS=/run/secrets/gdrive.json')
    await clickSave()

    await waitFor(() => {
      assert.equal(onSaveInputs.length, 1)
      assert.deepEqual((onSaveInputs[0] as CreateGatewayInput).config.env, {
        GOOGLE_APPLICATION_CREDENTIALS: '/run/secrets/gdrive.json',
      })
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('inline environment editor applies stdio env vars to gateway saves', async () => {
  const window = installGatewayDialogDom()
  const onSaveInputs: unknown[] = []
  const view = await renderOpenGatewayDialog(null, async (input) => {
    onSaveInputs.push(input)
  })

  try {
    const nameInput = document.querySelector('#name') as HTMLInputElement | null
    const stdioRadio = document.querySelector('#transport-stdio') as HTMLElement | null
    assert.ok(nameInput)
    assert.ok(stdioRadio)

    await setInputValue(window, nameInput, 'searxng')
    await act(async () => {
      stdioRadio.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    const commandInput = document.querySelector('#command') as HTMLInputElement | null
    assert.ok(commandInput)
    await setInputValue(window, commandInput, 'npx -y mcp-searxng')

    const environmentSummary = [...document.querySelectorAll('summary')]
      .find((item) => item.textContent?.includes('Environment')) as HTMLElement | undefined
    assert.ok(environmentSummary)
    await act(async () => {
      environmentSummary.click()
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    const envInput = document.querySelector('textarea') as HTMLTextAreaElement | null
    assert.ok(envInput)
    await setTextareaValue(window, envInput, 'SEARXNG_URL=https://search.example.com')
    await clickSave()

    await waitFor(() => {
      assert.equal(onSaveInputs.length, 1)
      assert.deepEqual(onSaveInputs[0], {
        name: 'searxng',
        display_name: null,
        transport: 'stdio',
        config: {
          command: 'npx',
          args: ['-y', 'mcp-searxng'],
          env: { SEARXNG_URL: 'https://search.example.com' },
          bearer_token_env: undefined,
          bearer_token_value: undefined,
          oauth: undefined,
          proxy_resources: true,
          proxy_prompts: true,
          proxy_skills: false,
          expose_skills: null,
          proxy_apps: false,
        },
      })
    })
  } finally {
    await view.unmount()
  }
})

test('SSH device selection builds a remote stdio server command', async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    if (String(input) === '/v1/gateway' && init?.method === 'POST') {
      const request = JSON.parse(String(init.body)) as { action?: string }
      return jsonResponse(request.action === 'gateway.ssh_hosts.list' ? ['tootie', 'dookie'] : [])
    }
    return jsonResponse([])
  }) as typeof fetch
  const saved: CreateGatewayInput[] = []

  try {
    const view = await renderOpenGatewayDialog(null, async (input) => {
      saved.push(input as CreateGatewayInput)
    })
    const stdioRadio = document.querySelector('#transport-stdio') as HTMLElement
    await act(async () => {
      stdioRadio.click()
    })
    await waitFor(() => assert.match(document.querySelector('#stdio-host')?.textContent ?? '', /tootie/))
    const nameInput = document.querySelector('#name') as HTMLInputElement
    await setInputValue(window, nameInput, 'remote-mcp')
    const hostSelect = document.querySelector('#stdio-host') as HTMLSelectElement
    await act(async () => {
      hostSelect.value = 'tootie'
      hostSelect.dispatchEvent(new window.Event('change', { bubbles: true }) as unknown as Event)
    })
    const remoteInput = document.querySelector('#remote-command') as HTMLInputElement
    await setInputValue(window, remoteInput, '/usr/local/bin/mcp serve')
    await clickSave()

    assert.equal(saved.length, 1)
    assert.equal(saved[0]?.config.command, 'ssh')
    assert.deepEqual(saved[0]?.config.args, ['-T', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=10', 'tootie', '/usr/local/bin/mcp serve'])
    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('shouldAutoConnectOauth only allows new HTTP no-auth OAuth discoveries', async () => {
  const { shouldAutoConnectOauth } = await import('./gateway-form-dialog')

  assert.equal(shouldAutoConnectOauth({
    open: true,
    isEditing: false,
    transport: 'http',
    authMode: 'none',
    oauthDiscovered: true,
    upstream: 'github',
  }), true)

  assert.equal(shouldAutoConnectOauth({
    open: true,
    isEditing: false,
    transport: 'http',
    authMode: 'bearer',
    oauthDiscovered: true,
    upstream: 'github',
  }), false)

  assert.equal(shouldAutoConnectOauth({
    open: true,
    isEditing: true,
    transport: 'http',
    authMode: 'none',
    oauthDiscovered: true,
    upstream: 'github',
  }), false)

  assert.equal(shouldAutoConnectOauth({
    open: true,
    isEditing: false,
    transport: 'stdio',
    authMode: 'none',
    oauthDiscovered: true,
    upstream: 'github',
  }), false)

  assert.equal(shouldAutoConnectOauth({
    open: true,
    isEditing: false,
    transport: 'http',
    authMode: 'none',
    oauthDiscovered: true,
    upstream: '',
  }), false)
})

test('parseGatewayJsonEntry accepts standard mcpServers config wrapper', async () => {
  const { parseGatewayJsonEntry } = await import('./gateway-form-dialog')

  const entry = parseGatewayJsonEntry(JSON.stringify({
    mcpServers: {
      searxng: {
        command: 'npx',
        args: ['-y', 'mcp-searxng'],
        env: { SEARXNG_URL: 'https://search.example.com' },
      },
    },
  }))

  assert.equal(entry?.name, 'searxng')
  assert.equal(entry?.config.command, 'npx')
  assert.deepEqual(entry?.config.args, ['-y', 'mcp-searxng'])
})

test('parseEnvText detects custom MCP env prefixes', async () => {
  const { parseEnvText } = await import('./gateway-form-dialog')

  const parsed = parseEnvText('SEARXNG_URL=https://search.example.com\n')

  assert.equal(parsed.pairs.SEARXNG_URL, 'https://search.example.com')
  assert.deepEqual(parsed.detectedServices, ['searxng'])
})

test('buildEnvTextFromGatewayForm reflects form state for env text', async () => {
  const { buildEnvTextFromGatewayForm } = await import('./gateway-form-dialog')

  assert.equal(
    buildEnvTextFromGatewayForm({
      name: 'searxng',
      transport: 'http',
      url: 'https://search.example.com',
      stdioEnv: {},
    }),
    'SEARXNG_URL=https://search.example.com',
  )

  assert.equal(
    buildEnvTextFromGatewayForm({
      name: 'searxng',
      transport: 'stdio',
      url: '',
      stdioEnv: { SEARXNG_URL: 'https://search.example.com' },
    }),
    'SEARXNG_URL=https://search.example.com',
  )
})

test('oauthConnectButtonLabel exposes blocked popup recovery copy', async () => {
  const { oauthConnectButtonLabel } = await import('./gateway-form-dialog')

  assert.equal(oauthConnectButtonLabel({ kind: 'blocked', upstream: 'github' }), 'Click to authorize')
  assert.equal(oauthConnectButtonLabel({ kind: 'probing' }), 'Detecting OAuth...')
  assert.equal(oauthConnectButtonLabel({ kind: 'authorizing', upstream: 'github' }), 'Waiting...')
  assert.equal(oauthConnectButtonLabel({ kind: 'idle' }), 'Connect via OAuth')
})

test('manual bearer mode prevents OAuth auto-connect even when probe discovers OAuth', async () => {
  const { shouldAutoConnectOauth } = await import('./gateway-form-dialog')

  assert.equal(shouldAutoConnectOauth({
    open: true,
    isEditing: false,
    transport: 'http',
    authMode: 'bearer',
    oauthDiscovered: true,
    upstream: 'github',
  }), false)
})

test('editing an existing gateway prevents OAuth auto-connect', async () => {
  const { shouldAutoConnectOauth } = await import('./gateway-form-dialog')

  assert.equal(shouldAutoConnectOauth({
    open: true,
    isEditing: true,
    transport: 'http',
    authMode: 'none',
    oauthDiscovered: true,
    upstream: 'github',
  }), false)
})

test('editing an existing OAuth HTTP server preserves OAuth config by omission', async () => {
  installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: Array<CreateGatewayInput | UpdateGatewayInput> = []
    const existing = gatewayFixture('gdrive-mcp')
    existing.config.oauth_enabled = true
    Object.assign(existing.config, {
      oauth: {
        registration_strategy: 'dynamic',
        scopes: ['https://www.googleapis.com/auth/drive.readonly'],
      },
    } satisfies Partial<GatewayWriteConfig>)

    const view = await renderOpenGatewayDialog(existing, async (input) => {
      onSaveInputs.push(input)
    })

    await waitFor(() => {
      assert.equal((document.querySelector('#name') as HTMLInputElement | null)?.value, 'gdrive-mcp')
      assert.match(document.body.textContent ?? '', /Connected/)
    })

    await clickSave()

    await waitFor(() => {
      assert.equal(onSaveInputs.length, 1)
      const saved = onSaveInputs[0]
      assert.ok(saved)
      assert.equal(saved.config?.oauth, undefined)
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

for (const authLabel of ['No auth', 'Bearer token']) test(`switching an existing OAuth server to ${authLabel} explicitly clears OAuth`, async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (_input, init) => gatewayActionResponse(init, {})) as typeof fetch
  let view: Awaited<ReturnType<typeof renderOpenGatewayDialog>> | undefined
  try {
    const existing = gatewayFixture('oauth-clear')
    existing.config.oauth_enabled = true
    existing.config.bearer_token_env = 'OAUTH_REPLACEMENT_TOKEN'
    const inputs: Array<CreateGatewayInput | UpdateGatewayInput> = []
    view = await renderOpenGatewayDialog(existing, async input => { inputs.push(input) })
    const trigger = [...document.querySelectorAll('[role="combobox"]')]
      .find(item => item.textContent?.includes('OAuth (MCP)')) as HTMLElement
    assert.ok(trigger)
    await act(async () => {
      trigger.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event)
    })
    const option = [...document.querySelectorAll('[role="option"]')].find(item => item.textContent?.trim() === authLabel) as HTMLElement
    assert.ok(option)
    await act(async () => {
      option.dispatchEvent(new window.PointerEvent('pointerup', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event)
      option.click()
    })
    await clickSave()
    await waitFor(() => {
      assert.equal(inputs.length, 1)
      assert.equal(inputs[0].config?.oauth, null)
      assert.equal(inputs[0].config?.bearer_token_env, authLabel === 'No auth' ? null : 'OAUTH_REPLACEMENT_TOKEN')
    })
  } finally {
    await view?.unmount()
    globalThis.fetch = originalFetch
  }
})

test('a server that signs in for everybody can be shared, and one where each person signs in cannot', async () => {
  installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (_input, init) => gatewayActionResponse(init, {})) as typeof fetch
  try {
    for (const admin_only of [true, false]) {
      const existing = gatewayFixture('mail')
      Object.assign(existing.config, { oauth_enabled: true, admin_only })
      const inputs: Array<CreateGatewayInput | UpdateGatewayInput> = []
      const view = await renderOpenGatewayDialog(existing, async (input) => { inputs.push(input) })
      try {
        await waitFor(() => assert.equal((document.querySelector('#name') as HTMLInputElement | null)?.value, 'mail'))
        const share = document.querySelector('#share-with-members') as HTMLElement | null
        assert.equal(Boolean(share), admin_only)
        if (!share) continue
        await act(async () => { share.click(); await new Promise((resolve) => setTimeout(resolve, 0)) })
        await clickSave()
        await waitFor(() => assert.equal(inputs[0]?.config?.share_with_members, true))
      } finally {
        await view.unmount()
      }
    }
  } finally {
    globalThis.fetch = originalFetch
  }
})

function installGatewayDialogDom() {
  const window = new Window()
  Object.defineProperty(globalThis, 'window', { configurable: true, value: window })
  Object.defineProperty(globalThis, 'document', { configurable: true, value: window.document })
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: window.navigator })
  Object.defineProperty(globalThis, 'DOMException', { configurable: true, value: window.DOMException })
  Object.defineProperty(globalThis, 'Node', { configurable: true, value: window.Node })
  Object.defineProperty(globalThis, 'NodeFilter', { configurable: true, value: window.NodeFilter })
  Object.defineProperty(globalThis, 'MouseEvent', { configurable: true, value: window.MouseEvent })
  Object.defineProperty(globalThis, 'PointerEvent', { configurable: true, value: window.PointerEvent })
  Object.defineProperty(globalThis, 'KeyboardEvent', { configurable: true, value: window.KeyboardEvent })
  Object.defineProperty(globalThis, 'Event', { configurable: true, value: window.Event })
  Object.defineProperty(globalThis, 'CustomEvent', { configurable: true, value: window.CustomEvent })
  Object.defineProperty(globalThis, 'InputEvent', { configurable: true, value: window.InputEvent })
  Object.defineProperty(globalThis, 'HTMLElement', { configurable: true, value: window.HTMLElement })
  Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })
  Object.defineProperty(globalThis, 'Element', { configurable: true, value: window.Element })
  Object.defineProperty(globalThis, 'DocumentFragment', { configurable: true, value: window.DocumentFragment })
  Object.defineProperty(globalThis, 'MutationObserver', { configurable: true, value: window.MutationObserver })
  Object.defineProperty(globalThis, 'getComputedStyle', { configurable: true, value: window.getComputedStyle.bind(window) })
  Object.defineProperty(globalThis, 'requestAnimationFrame', {
    configurable: true,
    value: (callback: FrameRequestCallback) => window.setTimeout(() => callback(Date.now()), 0),
  })
  Object.defineProperty(globalThis, 'cancelAnimationFrame', {
    configurable: true,
    value: (handle: ReturnType<typeof window.setTimeout>) => window.clearTimeout(handle),
  })
  Object.defineProperty(globalThis, 'IS_REACT_ACT_ENVIRONMENT', { configurable: true, value: true })
  return window
}

async function renderDialog(element: React.ReactElement) {
  const { createRoot } = await import('react-dom/client')
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  await act(async () => {
    root.render(element)
  })
  return {
    container,
    unmount: async () => {
      await act(async () => root.unmount())
      container.remove()
    },
  }
}

async function waitFor(assertion: () => void) {
  const deadline = Date.now() + 2_000
  let lastError: unknown
  while (Date.now() < deadline) {
    try {
      assertion()
      return
    } catch (error) {
      lastError = error
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 20))
      })
    }
  }
  throw lastError
}

async function waitForSignal(signal: Promise<void>, label: string) {
  let timeout: ReturnType<typeof setTimeout> | undefined
  try {
    await Promise.race([
      signal,
      new Promise<never>((_, reject) => {
        timeout = setTimeout(() => reject(new Error(`timed out waiting for ${label}`)), 2_000)
      }),
    ])
  } finally {
    if (timeout) clearTimeout(timeout)
  }
}

async function renderOpenGatewayDialog(
  gateway: Gateway | null = null,
  onSave: (input: CreateGatewayInput | UpdateGatewayInput) => Promise<(() => Promise<void>) | void> = async () => {},
  onOpenChange: (open: boolean) => void = () => {},
) {
  const { GatewayFormDialog } = await import('./gateway-form-dialog')

  return renderDialog(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0 }}>
      <GatewayFormDialog
        open
        onOpenChange={onOpenChange}
        gateway={gateway}
        onSave={onSave}
      />
    </SWRConfig>,
  )
}

async function setInputValue(window: Window, input: HTMLInputElement, value: string) {
  await act(async () => {
    dispatchInputValue(window, input, value)
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

function dispatchInputValue(window: Window, input: HTMLInputElement, value: string) {
  const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set
  setValue?.call(input, value)
  input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
}

async function setTextareaValue(window: Window, input: HTMLTextAreaElement, value: string) {
  await act(async () => {
    const setValue = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set
    setValue?.call(input, value)
    input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

async function clickSave() {
  const save = [...document.querySelectorAll('button')]
    .find((button) => /^(Add Server|Add server|Save Changes|Save changes)$/.test(button.textContent?.trim() ?? '')) as HTMLButtonElement | undefined
  assert.ok(save)
  await act(async () => {
    save.click()
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

function jsonResponse(value: unknown, status = 200) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

function gatewayActionResponse(
  init: RequestInit | undefined,
  options: {
    protectedRoutes?: ProtectedMcpRoute[]
    onAction?: (action: string, params: Record<string, unknown>) => void
    failAction?: string
    failWith?: { action: string; status: number; kind: string; message: string }
  },
) {
  const body = JSON.parse(String(init?.body ?? '{}')) as { action?: string; params?: Record<string, unknown> }
  const action = body.action ?? ''
  const params = body.params ?? {}
  options.onAction?.(action, params)
  if (action === options.failAction) {
    return jsonResponse({ kind: 'upstream_error', message: 'route write failed' }, 500)
  }
  if (options.failWith && action === options.failWith.action) {
    return jsonResponse(
      { kind: options.failWith.kind, message: options.failWith.message },
      options.failWith.status,
    )
  }

  switch (action) {
    case 'gateway.protected_route.list_state':
      return jsonResponse(options.protectedRoutes ?? [])
    case 'gateway.protected_route.add':
    case 'gateway.protected_route.update':
      return jsonResponse(params.route ?? {})
    case 'gateway.protected_route.remove': {
      const removed = (options.protectedRoutes ?? []).find((route) => route.name === params.name)
      return jsonResponse(removed ?? {})
    }
    default:
      return jsonResponse([])
  }
}

function gatewayFixture(name: string): Gateway {
  return {
    id: name,
    name,
    transport: 'http',
    source: 'custom_gateway',
    configured: true,
    enabled: true,
    config: {
      url: `https://${name}.example/mcp`,
      proxy_resources: true,
      proxy_prompts: true,
      proxy_apps: true,
    },
    status: {
      healthy: true,
      connected: true,
      discovered_tool_count: 0,
      exposed_tool_count: 0,
      discovered_resource_count: 0,
      exposed_resource_count: 0,
      discovered_prompt_count: 0,
      exposed_prompt_count: 0,
    },
    discovery: { tools: [], resources: [], prompts: [] },
    warnings: [],
    created_at: '2026-05-11T00:00:00Z',
    updated_at: '2026-05-11T00:00:00Z',
  }
}

function protectedRouteFixture(name: string, publicPath: string, upstream: string): ProtectedMcpRoute {
  return {
    name,
    enabled: true,
    public_host: TEST_PROTECTED_MCP_HOST,
    public_path: publicPath,
    upstream,
    backend_url: '',
    backend_mcp_path: '/mcp',
    scopes: ['mcp:read', 'mcp:write'],
    health_path: null,
  }
}

test('a display name fills the ID and both are saved', async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const path = String(input)
    if (path === '/v1/gateway' && init?.method === 'POST') {
      return gatewayActionResponse(init, {})
    }
    if (path === '/v1/gateway/oauth/probe') {
      return jsonResponse({
        upstream: 'deepwiki-docs',
        url: 'https://mcp.deepwiki.com/mcp',
        oauth_discovered: false,
      })
    }
    throw new Error(`unexpected fetch ${path}`)
  }) as typeof fetch

  try {
    const onSaveInputs: unknown[] = []
    const view = await renderOpenGatewayDialog(null, async (input) => {
      onSaveInputs.push(input)
    })

    const displayNameInput = document.querySelector('#display_name') as HTMLInputElement | null
    const nameInput = document.querySelector('#name') as HTMLInputElement | null
    const urlInput = document.querySelector('#url') as HTMLInputElement | null
    assert.ok(displayNameInput)
    assert.ok(nameInput)
    assert.ok(urlInput)

    await setInputValue(window, displayNameInput, 'DeepWiki (Docs)')
    await waitFor(() => assert.equal(nameInput.value, 'deepwiki-docs'))
    // The URL's host must not overwrite an ID derived from the display name.
    await setInputValue(window, urlInput, 'https://mcp.deepwiki.com/mcp')
    await clickSave()

    await waitFor(() => {
      assert.equal(onSaveInputs.length, 1)
      const saved = onSaveInputs[0] as { name: string; display_name: string | null }
      assert.equal(saved.name, 'deepwiki-docs')
      assert.equal(saved.display_name, 'DeepWiki (Docs)')
    })

    await view.unmount()
  } finally {
    globalThis.fetch = originalFetch
  }
})

for (const argv of [
  ['[REDACTED]'],
  ['TOKEN=[redacted]'],
  ['--token', '[redacted]'],
]) {
  test(`ordinary stdio edit omits unchanged masked argv ${JSON.stringify(argv)}`, async () => {
    const window = installGatewayDialogDom()
    const existing = gatewayFixture('masked-argv')
    existing.transport = 'stdio'
    existing.config = { command: 'node', args: argv, proxy_resources: true, proxy_prompts: true, proxy_apps: true }
    const inputs: Array<CreateGatewayInput | UpdateGatewayInput> = []
    const originalFetch = globalThis.fetch
    globalThis.fetch = (async (_input, init) => gatewayActionResponse(init, {})) as typeof fetch
    const view = await renderOpenGatewayDialog(existing, async input => { inputs.push(input) })
    try {
      const label = document.querySelector('#display_name') as HTMLInputElement
      assert.ok(label)
      await setInputValue(window, label, 'Renamed label')
      await clickSave()
      await waitFor(() => assert.equal(inputs.length, 1))
      assert.equal(Object.hasOwn(inputs[0].config ?? {}, 'command'), false)
      assert.equal(Object.hasOwn(inputs[0].config ?? {}, 'args'), false)
      assert.equal(inputs[0].display_name, 'Renamed label')
    } finally { await view.unmount(); globalThis.fetch = originalFetch }
  })
}

for (const replacement of ['node --safe', 'node', 'node --safe [REDACTED]']) {
  test(`masked stdio argv edit ${replacement.includes('REDACTED') ? 'requires secret re-entry' : 'saves explicit replacement ' + replacement}`, async () => {
    const window = installGatewayDialogDom()
    const existing = gatewayFixture('masked-replacement')
    existing.transport = 'stdio'
    existing.config = { command: 'node', args: ['[REDACTED]'], proxy_resources: true, proxy_prompts: true, proxy_apps: true }
    const inputs: Array<CreateGatewayInput | UpdateGatewayInput> = []
    const originalFetch = globalThis.fetch
    globalThis.fetch = (async (_input, init) => gatewayActionResponse(init, {})) as typeof fetch
    const view = await renderOpenGatewayDialog(existing, async input => { inputs.push(input) })
    try {
      const input = document.querySelector('#command') as HTMLInputElement
      assert.ok(input)
      await setInputValue(window, input, replacement)
      await clickSave()
      if (replacement.includes('REDACTED')) {
        assert.equal(inputs.length, 0)
        assert.match(document.body.textContent ?? '', /Re-enter.*redacted.*credentials/i)
      } else {
        await waitFor(() => assert.equal(inputs.length, 1))
        assert.deepEqual(inputs[0].config?.args, replacement === 'node' ? [] : ['--safe'])
      }
    } finally { await view.unmount(); globalThis.fetch = originalFetch }
  })
}

for (const projectedUrl of ['https://example.com/mcp?token=%5BREDACTED%5D', 'https://example.com/mcp']) for (const replacement of [undefined, 'https://new.example/mcp', 'https://new.example/mcp?token=%5BREDACTED%5D']) {
  test(`HTTP edit ${projectedUrl} ${replacement?.includes('REDACTED') ? 'requires credential re-entry' : replacement ? 'sends intentional URL replacement' : 'omits unchanged projected credential URL'}`, async () => {
    const window = installGatewayDialogDom()
    const existing = gatewayFixture('masked-http')
    existing.config.url = projectedUrl
    const inputs: Array<CreateGatewayInput | UpdateGatewayInput> = []
    const originalFetch = globalThis.fetch
    globalThis.fetch = (async (_input, init) => gatewayActionResponse(init, {})) as typeof fetch
    const view = await renderOpenGatewayDialog(existing, async input => { inputs.push(input) })
    try {
      await setInputValue(window, document.querySelector('#display_name') as HTMLInputElement, 'Renamed')
      if (replacement) await setInputValue(window, document.querySelector('#url') as HTMLInputElement, replacement)
      await clickSave()
      if (replacement?.includes('REDACTED')) {
        assert.equal(inputs.length, 0)
        assert.match(document.body.textContent ?? '', /Re-enter.*redacted.*credentials/i)
        return
      }
      await waitFor(() => assert.equal(inputs.length, 1))
      assert.equal(Object.hasOwn(inputs[0].config ?? {}, 'url'), Boolean(replacement))
      if (replacement) assert.equal(inputs[0].config?.url, replacement)
    } finally { await view.unmount(); globalThis.fetch = originalFetch }
  })
}

test('CLI Add Server sends the approved host manifest and runs the registered gateway test', async () => {
  const window = installGatewayDialogDom()
  const { buildGatewayCreatePayload } = await import('@/lib/server/gateway-adapter')
  const originalFetch = globalThis.fetch
  const actions: Array<{ action: string; params: Record<string, unknown> }> = []
  const saved: unknown[] = []
  globalThis.fetch = (async (input, init) => {
    if (String(input) === '/v1/gateway' && init?.method === 'POST') {
      const body = JSON.parse(String(init.body)) as typeof actions[number]
      actions.push(body)
      if (body.action === 'gateway.test') return jsonResponse({ connected: true, healthy: true, discovered_tool_count: 1 })
      if (body.action === 'gateway.get') return jsonResponse({ config: { name: 'cli-fixture' } })
    }
    return jsonResponse([])
  }) as typeof fetch
  try {
    const view = await renderOpenGatewayDialog(null, async (input) => {
      saved.push(buildGatewayCreatePayload(input as CreateGatewayInput))
    })
    try {
      await act(async () => { document.querySelector<HTMLElement>('#transport-cli')?.click() })
      assert.ok(document.querySelector('#url') === null)
      assert.ok(document.querySelector('#command') === null)
      assert.ok(document.querySelector('#protected-public-path') === null)
      assert.match(document.body.textContent ?? '', /does not upload a file/)
      const add = [...document.querySelectorAll('button')].find(button => button.textContent?.trim() === 'Add server')
      assert.ok(add?.disabled)
      await setInputValue(window, document.querySelector<HTMLInputElement>('#name')!, 'cli-fixture')
      await setInputValue(window, document.querySelector<HTMLInputElement>('#display_name')!, 'CLI fixture')
      await setInputValue(window, document.querySelector<HTMLInputElement>('#adapter-manifest-path')!, 'relative.toml')
      assert.equal(add.disabled, true)
      await setInputValue(window, document.querySelector<HTMLInputElement>('#adapter-manifest-path')!, '/srv/labby/cli/status.toml')
      assert.equal(add.disabled, false)
      await clickSave()
      await waitFor(() => assert.ok(actions.some(action => action.action === 'gateway.test')))
      assert.deepEqual(saved, [{
        spec: { name: 'cli-fixture', display_name: 'CLI fixture' },
        adapter: { kind: 'cli', manifest_path: '/srv/labby/cli/status.toml' },
      }])
      assert.deepEqual(actions.find(action => action.action === 'gateway.test')?.params, { name: 'cli-fixture', confirm: true })
    } finally { await view.unmount() }
  } finally { globalThis.fetch = originalFetch }
})

test('OpenAPI Add Server keeps the form after a rejected registration and excludes duplicate operations', async () => {
  const window = installGatewayDialogDom()
  const originalFetch = globalThis.fetch
  const probes: string[] = []
  const calls: CreateGatewayInput[] = []
  globalThis.fetch = (async (resource, init) => {
    if (String(resource) === '/v1/gateway' && init?.method === 'POST') {
      const request = JSON.parse(String(init.body)) as { action: string }
      if (request.action === 'gateway.test') probes.push(request.action)
    }
    return jsonResponse([])
  }) as typeof fetch
  try {
    const view = await renderOpenGatewayDialog(null, async (next) => {
      calls.push(next as CreateGatewayInput)
      throw new Error('The gateway host could not open this specification')
    })
    try {
      await act(async () => { document.querySelector<HTMLElement>('#transport-openapi')?.click() })
      assert.ok(document.querySelector('#url') === null)
      assert.equal(document.querySelector('#adapter-allow-write')?.getAttribute('aria-checked'), 'false')
      await setInputValue(window, document.querySelector<HTMLInputElement>('#name')!, 'catalog')
      await setInputValue(window, document.querySelector<HTMLInputElement>('#adapter-spec-path')!, '/srv/labby/catalog.json')
      await setInputValue(window, document.querySelector<HTMLInputElement>('#adapter-base-url')!, 'https://api.example.com')
      await setTextareaValue(window, document.querySelector<HTMLTextAreaElement>('#adapter-operations')!, 'listItems, listItems')
      const add = [...document.querySelectorAll('button')].find(button => button.textContent?.trim() === 'Add server')
      assert.ok(add?.disabled)
      await clickSave()
      assert.equal(calls.length, 0)
      await setTextareaValue(window, document.querySelector<HTMLTextAreaElement>('#adapter-operations')!, 'listItems\ngetItem')
      assert.equal(add.disabled, false)
      await clickSave()
      await waitFor(() => assert.match(document.querySelector('[role="alert"]')?.textContent ?? '', /could not open this specification/))
      assert.deepEqual(calls[0]?.adapter, {
        kind: 'openapi', spec_path: '/srv/labby/catalog.json', base_url: 'https://api.example.com',
        allowed_operations: ['listItems', 'getItem'],
      })
      assert.equal(document.querySelector<HTMLInputElement>('#adapter-spec-path')?.value, '/srv/labby/catalog.json')
      assert.deepEqual(probes, [])
    } finally { await view.unmount() }
  } finally { globalThis.fetch = originalFetch }
})

test('stopping guided verification aborts only the test and leaves a saved-server notice', async () => {
  const window = installGatewayDialogDom()
  const { toast } = await import('sonner')
  const originalFetch = globalThis.fetch
  const originalLoading = toast.loading
  const originalSuccess = toast.success
  const closed: boolean[] = []
  const messages: unknown[] = []
  const notice = 'guided-adapter-connection'
  let finishCommit: () => void = () => {}
  const commit = new Promise<void>(resolve => { finishCommit = resolve })
  let saveRequests = 0
  let probeSignal: AbortSignal | undefined
  let view: Awaited<ReturnType<typeof renderOpenGatewayDialog>> | undefined

  toast.loading = (message) => {
    messages.push({ type: 'loading', message })
    return notice
  }
  toast.success = (message, options) => {
    messages.push({ type: 'success', message, id: options?.id })
    return notice
  }
  globalThis.fetch = (async (request, init) => {
    if (String(request) === '/v1/gateway' && init?.method === 'POST') {
      const body = JSON.parse(String(init.body)) as { action: string }
      if (body.action === 'gateway.test') {
        probeSignal = init.signal ?? undefined
        return new Promise<Response>((_resolve, reject) => {
          probeSignal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), { once: true })
        })
      }
      if (body.action === 'gateway.get') return jsonResponse({ config: { name: 'cli-fixture' } })
    }
    return jsonResponse([])
  }) as typeof fetch

  try {
    view = await renderOpenGatewayDialog(null, async () => {
      saveRequests++
      await commit
    }, (nextOpen) => { closed.push(nextOpen) })
    await act(async () => { document.querySelector<HTMLElement>('#transport-cli')?.click() })
    await setInputValue(window, document.querySelector<HTMLInputElement>('#name')!, 'cli-fixture')
    await setInputValue(window, document.querySelector<HTMLInputElement>('#adapter-manifest-path')!, '/srv/labby/cli/status.toml')
    await clickSave()
    await waitFor(() => {
      assert.equal(saveRequests, 1)
      const cancel = [...document.querySelectorAll('button')].find(button => button.textContent?.trim() === 'Cancel')
      assert.ok(cancel?.disabled)
    })
    assert.equal(Boolean(probeSignal), false)
    assert.deepEqual(messages, [])
    assert.deepEqual(closed, [])

    await act(async () => { finishCommit() })
    await waitFor(() => {
      assert.ok(probeSignal)
      assert.equal(document.querySelector('[role="status"]')?.textContent?.trim(), 'Server added. Checking the connection.')
    })
    const stop = [...document.querySelectorAll('button')].find(button => button.textContent?.trim() === 'Stop checking')
    assert.ok(stop && !stop.disabled)
    await act(async () => { stop.click() })

    assert.equal(probeSignal?.aborted, true)
    assert.deepEqual(closed, [false])
    assert.equal(saveRequests, 1)
    assert.deepEqual(messages, [
      { type: 'loading', message: 'Server added' },
      { type: 'success', message: 'Server added', id: notice },
    ])
  } finally {
    finishCommit()
    try { await view?.unmount() } finally {
      globalThis.fetch = originalFetch
      toast.loading = originalLoading
      toast.success = originalSuccess
    }
  }
})

async function pressEscape(window: Window) {
  await act(async () => {
    (document.activeElement ?? document.body).dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }) as unknown as Event)
    await new Promise((resolve) => setTimeout(resolve, 10))
  })
}

function buttonNamed(name: string, within: ParentNode = document) {
  return [...within.querySelectorAll('button')].find((button) => (
    button.getAttribute('aria-label') === name || button.textContent?.trim() === name
  )) as HTMLButtonElement | undefined
}

async function clickNamed(name: string, within: ParentNode = document) {
  const button = buttonNamed(name, within)
  assert.ok(button, `missing ${name}`)
  await act(async () => {
    button.click()
    await new Promise((resolve) => setTimeout(resolve, 10))
  })
}

const discardDialog = () => document.querySelector<HTMLElement>('[role="alertdialog"]')

/** Mount the dialog with a quiet backend and record what it asks its owner to do. */
async function withGatewayDialog(
  gateway: Gateway | null,
  run: (context: {
    window: Window
    closed: boolean[]
    saves: Array<CreateGatewayInput | UpdateGatewayInput>
    toasts: string[]
    unmount: () => Promise<void>
  }) => Promise<void>,
  { onSave = async () => {}, protectedRoutes = [] }: { onSave?: () => Promise<void>; protectedRoutes?: ProtectedMcpRoute[] } = {},
) {
  const window = installGatewayDialogDom()
  const { toast } = await import('sonner')
  const originalFetch = globalThis.fetch
  const originals = { success: toast.success, error: toast.error }
  const closed: boolean[] = []
  const saves: Array<CreateGatewayInput | UpdateGatewayInput> = []
  const toasts: string[] = []
  toast.success = (message) => { toasts.push(String(message)); return 'toast' }
  toast.error = (message) => { toasts.push(String(message)); return 'toast' }
  globalThis.fetch = (async (input, init) => (
    String(input) === '/v1/gateway' ? gatewayActionResponse(init, { protectedRoutes }) : jsonResponse({ upstream: 'x', url: 'x', oauth_discovered: false })
  )) as typeof fetch
  let view: Awaited<ReturnType<typeof renderOpenGatewayDialog>> | undefined
  const unmount = async () => { await view?.unmount(); view = undefined }
  try {
    view = await renderOpenGatewayDialog(gateway, async (input) => { saves.push(input); await onSave() }, (open) => { closed.push(open) })
    await run({ window, closed, saves, toasts, unmount })
  } finally {
    await unmount()
    globalThis.fetch = originalFetch
    Object.assign(toast, originals)
  }
}

test('the closed JSON drawer takes no focus, and closing it from inside returns to its toggle', async () => {
  await withGatewayDialog(null, async () => {
    const drawer = () => document.querySelector<HTMLElement>('[data-gateway-json-drawer]')!
    assert.equal(drawer().hasAttribute('inert'), true)
    await clickNamed('JSON')
    assert.equal(drawer().hasAttribute('inert'), false)
    assert.equal(buttonNamed('JSON')?.getAttribute('aria-expanded'), 'true')
    buttonNamed('Close JSON editor')!.focus()
    await clickNamed('Close JSON editor')
    assert.equal(drawer().hasAttribute('inert'), true)
    assert.equal(document.activeElement === buttonNamed('JSON'), true)
  })
})

for (const editing of [false, true]) test(`${editing ? 'an edit' : 'an add'} in progress cannot be cancelled, only awaited`, async () => {
  let finish: () => void = () => {}
  const commit = new Promise<void>((resolve) => { finish = resolve })
  await withGatewayDialog(editing ? gatewayFixture('tools') : null, async ({ window, closed, saves, toasts }) => {
    await setInputValue(window, document.querySelector<HTMLInputElement>('#display_name')!, 'Slow one')
    if (!editing) await setInputValue(window, document.querySelector<HTMLInputElement>('#url')!, 'https://slow.example/mcp')
    await clickSave()
    await waitFor(() => assert.equal(saves.length, 1))
    assert.equal(buttonNamed('Cancel')?.disabled, true)
    assert.equal(buttonNamed('Close') === undefined, true)
    await pressEscape(window)
    assert.equal(discardDialog() === null, true)
    assert.deepEqual(closed, [])
    await act(async () => { finish() })
    await waitFor(() => assert.deepEqual(closed, [false]))
    assert.deepEqual(toasts, [editing ? 'Server updated successfully' : 'Server created successfully'])
  }, { onSave: () => commit })
})

test('leaving the page during a save still reports the saved server', async () => {
  let finish: () => void = () => {}
  const commit = new Promise<void>((resolve) => { finish = resolve })
  await withGatewayDialog(gatewayFixture('tools'), async ({ closed, saves, toasts, unmount }) => {
    await clickSave()
    await waitFor(() => assert.equal(saves.length, 1))
    await unmount()
    await act(async () => { finish(); await new Promise((resolve) => setTimeout(resolve, 10)) })
    assert.deepEqual(toasts, ['Server updated successfully'])
    assert.deepEqual(closed, [])
  }, { onSave: () => commit })
})

test('a changed form asks before it is discarded and an untouched one closes at once', async () => {
  await withGatewayDialog(null, async ({ window, closed }) => {
    const url = () => document.querySelector<HTMLInputElement>('#url')!
    await setInputValue(window, url(), 'https://typed.example/mcp')
    await pressEscape(window)
    assert.deepEqual(closed, [])
    assert.match(discardDialog()?.textContent ?? '', /Discard/)
    await pressEscape(window)
    assert.equal(discardDialog() === null, true, 'Escape answers the question, not the form behind it')
    assert.equal(url().value, 'https://typed.example/mcp')

    await act(async () => {
      document.body.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event)
      document.body.click()
      await new Promise((resolve) => setTimeout(resolve, 10))
    })
    assert.ok(discardDialog(), 'an outside click asks too')
    await clickNamed('Keep editing', discardDialog()!)
    assert.deepEqual(closed, [])
    assert.equal(url().value, 'https://typed.example/mcp')

    await clickNamed('Cancel')
    await clickNamed('Discard changes', discardDialog()!)
    assert.deepEqual(closed, [false])
  })
  await withGatewayDialog(null, async ({ window, closed }) => {
    await pressEscape(window)
    assert.equal(discardDialog() === null, true)
    assert.deepEqual(closed, [false])
  })
})

test('hydrating a saved server and its route is not an unsaved change, and undoing an edit clears one', async () => {
  const existing = gatewayFixture('tools')
  existing.config.bearer_token_env = 'TOOLS_TOKEN'
  await withGatewayDialog(existing, async ({ window, closed }) => {
    await waitFor(() => assert.equal(document.querySelector<HTMLInputElement>('#protected-public-path')?.value, 'old'))
    const label = document.querySelector<HTMLInputElement>('#display_name')!
    await setInputValue(window, label, 'Renamed')
    await clickNamed('Cancel')
    assert.ok(discardDialog())
    await clickNamed('Keep editing', discardDialog()!)
    await setInputValue(window, label, '')
    await clickNamed('Cancel')
    assert.equal(discardDialog() === null, true)
    assert.deepEqual(closed, [false])
  }, { protectedRoutes: [protectedRouteFixture('old-route', '/old', 'tools')] })
})

async function enterEnvironment(window: Window, value: string) {
  const field = document.querySelector<HTMLTextAreaElement>('textarea[placeholder*="MCP_LOG_LEVEL"]')!
  await setTextareaValue(window, field, value)
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
  return field
}

test('an unfinished line in the environment field asks before it is discarded', async () => {
  await withGatewayDialog(null, async ({ window, closed }) => {
    const field = await enterEnvironment(window, 'API_TOKEN')
    await clickNamed('Cancel')
    assert.deepEqual(closed, [])
    assert.ok(discardDialog())
    await clickNamed('Keep editing', discardDialog()!)
    assert.equal(field.value, 'API_TOKEN')
    await enterEnvironment(window, '')
    await clickNamed('Cancel')
    assert.equal(discardDialog() === null, true)
    assert.deepEqual(closed, [false])
  })
  const local = gatewayFixture('local')
  Object.assign(local, { transport: 'stdio', config: { ...local.config, url: undefined, command: 'npx', args: ['server'], env: { KEY: 'first\nsecond' } } })
  await withGatewayDialog(local, async ({ window, closed }) => {
    await enterEnvironment(window, 'KEY=first\nsecond\nLOG')
    await clickNamed('Cancel')
    assert.ok(discardDialog())
    assert.deepEqual(closed, [])
  })
  await withGatewayDialog(local, async ({ closed }) => {
    await clickNamed('Cancel')
    assert.equal(discardDialog() === null, true, 'a saved value of several lines is not a change')
    assert.deepEqual(closed, [false])
  })
})

test('the form takes no edits while a save it would not include is in progress', async () => {
  let finish: () => void = () => {}
  const commit = new Promise<void>((resolve) => { finish = resolve })
  await withGatewayDialog(gatewayFixture('tools'), async ({ closed, saves }) => {
    const group = () => document.querySelector<HTMLInputElement>('#display_name')!.closest('fieldset')
    await clickNamed('JSON')
    assert.equal(group()?.disabled, false)
    await clickSave()
    await waitFor(() => assert.equal(saves.length, 1))
    assert.equal(group()?.disabled, true)
    assert.equal(document.querySelector('[data-gateway-json-drawer]')!.hasAttribute('inert'), true)
    await act(async () => { finish() })
    await waitFor(() => assert.deepEqual(closed, [false]))
  }, { onSave: () => commit })
})

test('a conflict found after the page was left during a save is still reported', async () => {
  let refuse: (error: Error) => void = () => {}
  const commit = new Promise<void>((_resolve, reject) => { refuse = reject })
  await withGatewayDialog(gatewayFixture('tools'), async ({ saves, toasts, unmount }) => {
    await clickSave()
    await waitFor(() => assert.equal(saves.length, 1))
    await unmount()
    const { GatewayApiError } = await import('../../lib/api/gateway-client-core')
    await act(async () => { refuse(new GatewayApiError('The server changed meanwhile', 409)); await new Promise((resolve) => setTimeout(resolve, 10)) })
    assert.deepEqual(toasts, ['The server changed meanwhile'])
  }, { onSave: () => commit })
})

test('every control in the form has its own id', async () => {
  await withGatewayDialog(null, async () => {
    const ids = [...document.querySelectorAll('[role="dialog"] [id]')].map((element) => element.id)
    assert.deepEqual(ids.filter((id, index) => ids.indexOf(id) !== index), [])
  })
})

test('another authentication mode is a change until it is set back', async () => {
  await withGatewayDialog(gatewayFixture('tools'), async ({ window, closed }) => {
    const choose = async (label: string) => {
      const trigger = [...document.querySelectorAll<HTMLElement>('[role="combobox"]')].find((item) => /No auth|Bearer token/.test(item.textContent ?? ''))!
      await act(async () => { trigger.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event) })
      const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((item) => item.textContent?.trim() === label)!
      await act(async () => { option.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }) as unknown as Event) })
    }
    await choose('Bearer token')
    await clickNamed('Cancel')
    assert.ok(discardDialog())
    await clickNamed('Keep editing', discardDialog()!)
    await choose('No auth')
    await clickNamed('Cancel')
    assert.equal(discardDialog() === null, true)
    assert.deepEqual(closed, [false])
  })
})

test('JSON that could not be read asks before it is discarded', async () => {
  await withGatewayDialog(null, async ({ closed }) => {
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { readText: async () => '{ "tools": ' } })
    await clickNamed('JSON')
    await clickNamed('Paste')
    await clickNamed('Cancel')
    assert.ok(discardDialog())
    assert.deepEqual(closed, [])
  })
})

test('JSON with unsupported headers stays unsynced and is not silently imported', async () => {
  await withGatewayDialog(null, async ({ closed, saves }) => {
    let paste = JSON.stringify({ example: { url: 'https://example.invalid/mcp', headers: { 'X-Example': 'synthetic-value' } } })
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { readText: async () => paste } })
    await clickNamed('JSON')
    await clickNamed('Paste')
    const drawer = () => document.querySelector<HTMLElement>('[data-gateway-json-drawer]')!
    assert.match(drawer().textContent ?? '', /Unsynced/)
    const warning = () => document.querySelector<HTMLElement>('[data-json-headers-warning]')
    assert.match(warning()?.textContent ?? '', /This form cannot import headers/)
    assert.doesNotMatch(warning()?.textContent ?? '', /synthetic-value/)
    assert.equal(buttonNamed('Add server')?.disabled, true)
    assert.match(drawer().textContent ?? '', /X-Example/)
    await clickNamed('JSON')
    assert.equal(buttonNamed('Add server')?.disabled, true)
    await clickNamed('Cancel')
    assert.ok(discardDialog(), 'unimported JSON is not silently discarded when drawer is closed')
    await clickNamed('Keep editing', discardDialog()!)
    await clickNamed('JSON')
    assert.match(drawer().textContent ?? '', /X-Example/, 'the raw draft was not replaced by the form')
    paste = JSON.stringify({ example: { url: 'https://example.invalid/mcp' } })
    await clickNamed('Paste')
    assert.match(drawer().textContent ?? '', /Synced/)
    assert.equal(warning(), null)
    assert.equal(buttonNamed('Add server')?.disabled, false)
    assert.deepEqual(saves, [])
    assert.deepEqual(closed, [])
  })
})

test('a pasted Authorization header fills in the bearer token, and other headers are named until removed', async () => {
  await withGatewayDialog(null, async ({ window, saves }) => {
    let paste = ''
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { readText: async () => paste } })
    const entry = (headers: Record<string, string>, url = 'https://example.invalid/mcp') => JSON.stringify({ mcpServers: { example: { url, headers } } })
    const drawer = () => document.querySelector<HTMLElement>('[data-gateway-json-drawer]')!.textContent ?? ''
    const warning = () => document.querySelector<HTMLElement>('[data-json-headers-warning]')?.textContent ?? ''
    await clickNamed('JSON')
    paste = entry({ Authorization: 'Bearer made-up-token', 'X-Example': 'made-up-value', 'X-Other': 'made-up-value' })
    await clickNamed('Paste')
    assert.match(drawer(), /Unsynced/)
    assert.match(warning(), /Not imported: X-Example, X-Other\./)
    assert.doesNotMatch(warning(), /made-up/)
    assert.equal(buttonNamed('Add server')?.disabled, true)

    paste = entry({ Authorization: 'Bearer made-up-token' })
    await clickNamed('Paste')
    assert.match(drawer(), /Synced/)
    assert.equal(warning(), '')
    await setInputValue(window, document.querySelector<HTMLInputElement>('#display_name')!, 'Example')
    assert.match(drawer(), /Bearer made-up-token/, 'the JSON made from the form keeps the header')
    await clickSave()
    await waitFor(() => assert.equal(saves.length, 1))
    assert.equal(saves[0]?.config?.url, 'https://example.invalid/mcp')
    assert.equal(saves[0]?.config?.bearer_token_value, 'made-up-token')
  })
})

test('a pasted token goes away with the JSON it came in', async () => {
  await withGatewayDialog(null, async ({ saves }) => {
    let paste = JSON.stringify({ first: { url: 'https://first.invalid/mcp', headers: { Authorization: 'Bearer made-up-token' } } })
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { readText: async () => paste } })
    await clickNamed('JSON')
    await clickNamed('Paste')
    paste = JSON.stringify({ second: { url: 'https://second.invalid/mcp' } })
    await clickNamed('Paste')
    await clickSave()
    await waitFor(() => assert.equal(saves.length, 1))
    assert.equal(saves[0]?.name, 'second')
    assert.equal(saves[0]?.config?.bearer_token_value, undefined)
    assert.equal(saves[0]?.config?.bearer_token_env, null)
  })
})

test('a pasted header that names a variable fills in the variable, not a token', async () => {
  await withGatewayDialog(null, async ({ saves }) => {
    const paste = JSON.stringify({ example: { url: 'https://example.invalid/mcp', headers: { Authorization: 'Bearer ${MADE_UP_TOKEN}' } } })
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { readText: async () => paste } })
    await clickNamed('JSON')
    await clickNamed('Paste')
    await clickSave()
    await waitFor(() => assert.equal(saves.length, 1))
    assert.equal(saves[0]?.config?.bearer_token_env, 'MADE_UP_TOKEN')
    assert.equal(saves[0]?.config?.bearer_token_value, undefined)
  })
})
