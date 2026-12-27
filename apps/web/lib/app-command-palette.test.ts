import assert from 'node:assert/strict'
import test from 'node:test'

import {
  buildPaletteActionParams,
  paletteResultText,
  PALETTE_GROUPS,
  buildAddServerInput,
  buildPaletteList,
  detectPaletteAddTransport,
  describeGatewayConnection,
  paletteCatalogSummary,
  paletteConfirmPhrase,
  paletteSpaceMeta,
  parsePaletteEnvPairs,
  parsePaletteQuery,
  type PaletteEntry,
  type PaletteGroup,
} from './app-command-palette'

function entries(group: PaletteGroup, count: number, label = group.toLowerCase()): PaletteEntry[] {
  return Array.from({ length: count }, (_, index) => ({ id: `${group}-${index}`, group, label: `${label} ${index}`, meta: group }))
}

test('the palette lists groups in the prototype order and caps each at four rows without a query', () => {
  assert.deepEqual([...PALETTE_GROUPS], ['Servers', 'Devices', 'Actions', 'Tools', 'Catalog', 'Commands', 'Go to'])
  // Supplied out of order and over the cap.
  const items = [...PALETTE_GROUPS].reverse().flatMap((group) => entries(group, 6))
  const { scope, items: list } = buildPaletteList(items, '')
  assert.equal(scope, 'Everything')
  const groups = list.map((item) => item.group)
  assert.deepEqual([...new Set(groups)], [...PALETTE_GROUPS])
  for (const group of PALETTE_GROUPS) {
    assert.deepEqual(list.filter((item) => item.group === group).map((item) => item.id), [0, 1, 2, 3].map((index) => `${group}-${index}`))
  }
})

test('a query lifts the per-group cap and matches labels, meta lines and keywords', () => {
  const items: PaletteEntry[] = [
    ...entries('Actions', 6, 'gateway.reload'),
    { id: 'srv', group: 'Servers', label: 'github', meta: 'Gateway · 12 tools', keywords: ['https://api.githubcopilot.com/mcp'] },
    { id: 'page', group: 'Go to', label: 'Servers', meta: 'Gateway · ⌘2' },
  ]
  const { items: list } = buildPaletteList(items, '  GATEWAY ')
  assert.deepEqual(list.map((item) => item.id), ['srv', ...entries('Actions', 6).map((item) => item.id), 'page'])
  assert.deepEqual(buildPaletteList(items, 'githubcopilot').items.map((item) => item.id), ['srv'])
  assert.deepEqual(buildPaletteList(items, 'zzzz-no-match').items, [])
})

test('a > prefix narrows the palette to Actions and Commands', () => {
  assert.deepEqual(parsePaletteQuery('> Remove'), { scope: 'Actions', query: 'remove' })
  assert.deepEqual(parsePaletteQuery('  github '), { scope: 'Everything', query: 'github' })
  const items = PALETTE_GROUPS.flatMap((group) => entries(group, 6))
  const narrowed = buildPaletteList(items, '>')
  assert.equal(narrowed.scope, 'Actions')
  assert.deepEqual([...new Set(narrowed.items.map((item) => item.group))], ['Actions', 'Commands'])
  assert.equal(narrowed.items.length, 8, 'the per-group cap still applies without a residual query')
  const searched = buildPaletteList(items, '> commands 5')
  assert.deepEqual(searched.items.map((item) => item.id), ['Commands-5'])
})

test('the footer counts actions and services from the live catalog', () => {
  assert.equal(
    paletteCatalogSummary([{ actions: [1, 2, 3] }, { actions: [1] }]),
    '4 actions · 2 services',
  )
  assert.equal(paletteCatalogSummary([{ actions: [1] }]), '1 action · 1 service')
})

test('Go to rows name the space and its dock shortcut', () => {
  assert.equal(paletteSpaceMeta({ label: 'Gateway', key: '2' }), 'Gateway · ⌘2')
  assert.equal(paletteSpaceMeta({ label: 'Settings', key: ',' }), 'Settings')
})

test('a destructive action confirms against its first required parameter', () => {
  const remove = { action: 'gateway.remove', params: [{ name: 'name', required: true }] }
  assert.equal(paletteConfirmPhrase(remove, { name: ' github ' }), 'github')
  assert.equal(paletteConfirmPhrase(remove, { name: '' }), 'gateway.remove')
  assert.equal(paletteConfirmPhrase({ action: 'doctor.audit.full', params: [] }, {}), 'doctor.audit.full')
  assert.equal(
    paletteConfirmPhrase({ action: 'x.y', params: [{ name: 'opt', required: false }, { name: 'id', required: true }] }, { opt: 'a', id: 'abc' }),
    'abc',
  )
})

test('describeGatewayConnection maps live status to the mock vocabulary', () => {
  assert.deepEqual(
    describeGatewayConnection({ status: { healthy: true, connected: true } }),
    { label: 'healthy', tone: 'success' },
  )
  assert.deepEqual(
    describeGatewayConnection({ enabled: false, status: { healthy: true, connected: true } }),
    { label: 'disabled', tone: 'muted' },
  )
  assert.deepEqual(
    describeGatewayConnection({
      status: { healthy: false, connected: false, last_error: 'Connection refused' },
    }),
    { label: 'disconnected', tone: 'error' },
  )
  assert.deepEqual(
    describeGatewayConnection({
      status: { healthy: false, connected: false, last_error: 'HTTP 401 Unauthorized' },
    }),
    { label: 'needs auth', tone: 'warn' },
  )
  assert.deepEqual(
    describeGatewayConnection({
      status: { healthy: false, connected: true },
      warnings: [{ code: 'DISCOVERY_FAILED', message: 'tools/list timed out' }],
    }),
    { label: 'needs attention', tone: 'warn' },
  )
  assert.deepEqual(
    describeGatewayConnection({
      status: { healthy: false, connected: true, catalog_warming: true },
    }),
    { label: 'discovering', tone: 'info' },
  )
  assert.deepEqual(
    describeGatewayConnection({
      status: { healthy: true, connected: true, likely_stale_count: 1 },
    }),
    { label: 'needs attention', tone: 'warn' },
  )
})


test('detectPaletteAddTransport splits URLs from stdio commands', () => {
  assert.equal(detectPaletteAddTransport('https://mcp.example/mcp'), 'http')
  assert.equal(detectPaletteAddTransport('HTTP://mcp.example/mcp'), 'http')
  assert.equal(detectPaletteAddTransport('uvx my-mcp-server --flag'), 'stdio')
  assert.equal(detectPaletteAddTransport('   '), null)
})

test('parsePaletteEnvPairs drops malformed entries', () => {
  assert.deepEqual(parsePaletteEnvPairs('A=1, B = two ,broken, =nokey'), { A: '1', B: 'two' })
  assert.deepEqual(parsePaletteEnvPairs(''), {})
})

test('buildAddServerInput produces a real CreateGatewayInput', () => {
  const base = {
    name: '',
    auth: 'none' as const,
    tokenEnv: '',
    env: '',
    proxyResources: true,
    proxyPrompts: false,
  }

  assert.deepEqual(
    buildAddServerInput({ ...base, target: 'https://mcp.example/mcp', name: 'example' }),
    {
      name: 'example',
      transport: 'http',
      config: { url: 'https://mcp.example/mcp', proxy_resources: true, proxy_prompts: false },
    },
  )

  assert.deepEqual(
    buildAddServerInput({
      ...base,
      target: 'https://mcp.example/mcp',
      auth: 'bearer',
      tokenEnv: 'EXAMPLE_TOKEN',
    }),
    {
      // Name falls back to the endpoint hostname when left blank.
      name: 'mcp.example',
      transport: 'http',
      config: {
        url: 'https://mcp.example/mcp',
        bearer_token_env: 'EXAMPLE_TOKEN',
        proxy_resources: true,
        proxy_prompts: false,
      },
    },
  )

  assert.deepEqual(
    buildAddServerInput({ ...base, target: 'https://mcp.example/mcp', auth: 'oauth', name: 'x' }),
    {
      name: 'x',
      transport: 'http',
      config: {
        url: 'https://mcp.example/mcp',
        oauth_enabled: true,
        proxy_resources: true,
        proxy_prompts: false,
      },
    },
  )

  assert.deepEqual(
    buildAddServerInput({
      ...base,
      target: 'uvx my-mcp-server --flag',
      env: 'TOKEN=abc',
      proxyPrompts: true,
    }),
    {
      name: 'uvx',
      transport: 'stdio',
      config: {
        command: 'uvx',
        args: ['my-mcp-server', '--flag'],
        env: { TOKEN: 'abc' },
        proxy_resources: true,
        proxy_prompts: true,
      },
    },
  )

  // Quoted args survive because the shared stdio tokenizer does the splitting.
  assert.deepEqual(
    buildAddServerInput({ ...base, target: 'npx -y "my server" --flag', name: 'quoted' })?.config,
    {
      command: 'npx',
      args: ['-y', 'my server', '--flag'],
      proxy_resources: true,
      proxy_prompts: false,
    },
  )

  assert.equal(buildAddServerInput({ ...base, target: '  ' }), null)
  // Unterminated quote is unusable, not silently mangled.
  assert.equal(buildAddServerInput({ ...base, target: 'npx "broken' }), null)
})


const declared = (ty: string, required = false) => [{ name: 'p', ty, required }]
const build = (ty: string, raw: string, required = false) => buildPaletteActionParams(declared(ty, required), [['p', raw]])

test('action form values follow the declared type', () => {
  for (const [ty, raw, value] of [
    ['string', ' keep me ', ' keep me '],
    ['string', '42', '42'],
    ['personal|team', 'team', 'team'],
    ['string|null', 'null', 'null'],
    ['integer', '7', 7],
    ['integer', 'seven', 'seven'],
    ['integer', '9007199254740993', '9007199254740993'],
    ['number', '0.5', 0.5],
    ['integer|null', '7', 7],
    ['boolean', 'True', true],
    ['boolean', '0', false],
    ['boolean', 'maybe', 'maybe'],
    ['json', '{"a":[1]}', { a: [1] }],
    ['object', '{}', {}],
    ['array', '[]', []],
    ['DraftEntry[]', '[{"key":"A"}]', [{ key: 'A' }]],
    ['ProxyPreferences', '{"a":1}', { a: 1 }],
    ['string[]', '["a","b,c"]', ['a', 'b,c']],
    ['string[]', '[]', []],
    ['string[]', 'gateway', ['gateway']],
    ['string[]', 'a, b,, c', ['a', 'b', 'c']],
    ['string[]', '42', ['42']],
  ] as const) {
    assert.deepEqual(build(ty, raw), { params: { p: value }, problems: [] }, `${ty}: ${raw}`)
  }
})

test('blank optional values are omitted, and blank required values and malformed JSON are reported', () => {
  for (const ty of ['string', 'integer', 'boolean', 'json', 'string[]', 'personal|team']) {
    assert.deepEqual(build(ty, '  '), { params: {}, problems: [] }, ty)
    assert.deepEqual(build(ty, '', true), { params: {}, problems: ['p: required'] }, ty)
  }
  assert.deepEqual(buildPaletteActionParams(declared('string', true), []), { params: {}, problems: ['p: required'] })
  for (const ty of ['json', 'object', 'array', 'DraftEntry[]']) {
    assert.deepEqual(build(ty, '{"a":'), { params: {}, problems: ['p: enter valid JSON'] }, ty)
  }
  assert.deepEqual(build('json', `"${'x'.repeat(1999)}"`), { params: {}, problems: ['p: use at most 2000 characters (2001 entered)'] })
  assert.deepEqual(build('string[]', '["a",'), { params: {}, problems: ['p: enter valid JSON'] })
})

test('an action result reads as text unless it carries no data', () => {
  for (const empty of [null, undefined, '', {}]) assert.equal(paletteResultText(empty), null)
  assert.equal(paletteResultText('ok'), 'ok')
  assert.equal(paletteResultText([]), '[]')
  assert.equal(paletteResultText(false), 'false')
  assert.equal(paletteResultText({ a: 1 }), '{\n  "a": 1\n}')
})
