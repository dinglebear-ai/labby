import test from 'node:test'
import assert from 'node:assert/strict'

import type { GatewayLoadout } from '../../../../lib/types/gateway.ts'
import { filterLoadouts } from './loadouts-page.tsx'

const loadouts: GatewayLoadout[] = [
  {
    name: 'research-workbench',
    description: 'Documentation and catalog research',
    upstreams: ['context7', 'axon'],
    services: [],
    expose_code_mode: true,
    expose_tools: true,
    expose_resources: true,
    expose_prompts: true,
    expose_skills: true,
  },
  {
    name: 'operator-console',
    description: 'Infrastructure operations',
    upstreams: ['dozzle'],
    services: ['setup-primary'],
    expose_code_mode: true,
    expose_tools: true,
    expose_resources: false,
    expose_prompts: false,
    expose_skills: false,
  },
]

test('filterLoadouts searches names, descriptions, upstreams, and services', () => {
  assert.deepEqual(filterLoadouts(loadouts, 'RESEARCH'), [loadouts[0]])
  assert.deepEqual(filterLoadouts(loadouts, 'catalog'), [loadouts[0]])
  assert.deepEqual(filterLoadouts(loadouts, 'dozzle'), [loadouts[1]])
  assert.deepEqual(filterLoadouts(loadouts, 'setup-primary'), [loadouts[1]])
})

test('filterLoadouts returns all Loadouts for a blank query', () => {
  assert.equal(filterLoadouts(loadouts, '   '), loadouts)
})

test('stored app pages show static components in tree order and list required tools', async () => {
  const { createElement } = await import('react')
  const { renderToStaticMarkup } = await import('react-dom/server')
  const { LoadoutPages } = await import('./loadouts-page.tsx')
  const html = renderToStaticMarkup(createElement(LoadoutPages, { app: {
    theme: 'ocean', icon: 'box', skills: [], agents: [], servers: [{id: 'tracker', connect: 'oauth'}],
    pages: [{tools: ['tracker::queue'], a2ui: [{version: '1.0', createSurface: {
      surfaceId: 'issues', catalogId: 'urn:labby:desktop:v1',
      components: [
        {component: 'Row', id: 'root', children: ['a', 'b']},
        {component: 'Text', id: 'b', text: 'Second'},
        {component: 'Text', id: 'a', text: 'First'},
      ],
    }}]}],
  }}))
  assert.match(html, /issues.*First.*Second.*tracker::queue/)
})

test('unsupported pages fail visibly without rendering their payload or hiding a static sibling', async () => {
  const { createElement } = await import('react')
  const { renderToStaticMarkup } = await import('react-dom/server')
  const { LoadoutPages } = await import('./loadouts-page.tsx')
  const pages = [
    { component: 'Text', id: 'root', text: 'Hello, reader!' },
    { component: 'Button', id: 'root', text: 'Hidden' },
    { component: 'Text', id: 'root', text: 'Hidden', action: {} },
    { component: 'Stack', id: 'root', children: ['root'] },
  ].map((node, index) => ({ tools: [], a2ui: [{ version: '1.0', createSurface: {
    surfaceId: 'page' + index, catalogId: 'urn:labby:desktop:v1', components: [node],
  } }] }))
  const html = renderToStaticMarkup(createElement(LoadoutPages, { app: {
    theme: 'light', icon: 'book', skills: [], agents: [], servers: [],
    pages: JSON.parse(JSON.stringify(pages)),
  }}))
  assert.match(html, /Hello, reader!/)
  assert.doesNotMatch(html, /Hidden/)
  assert.equal(html.match(/Unsupported page/g)?.length, 3)
})
