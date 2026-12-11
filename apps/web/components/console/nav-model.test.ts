import test from 'node:test'
import assert from 'node:assert/strict'
import { readdirSync, statSync } from 'node:fs'
import { join, relative, sep } from 'node:path'

import { allowsProjectBoundSessionFallback, capabilityForPath, consoleNavItems, consoleSpaces, spaceForPath, visibleSpaces } from './nav-model'

const ADMIN_APP_ROOT = new URL('../../app/(admin)/', import.meta.url).pathname

/** Every `page.tsx` under `app/(admin)`, converted to the pathname `usePathname` reports for it. */
function shippedAdminRoutes(dir = ADMIN_APP_ROOT): string[] {
  return readdirSync(dir).flatMap((entry) => {
    const path = join(dir, entry)
    if (statSync(path).isDirectory()) return shippedAdminRoutes(path)
    if (entry !== 'page.tsx') return []
    const segments = relative(ADMIN_APP_ROOT, dir).split(sep).filter(Boolean)
      // A dynamic segment stands in for any concrete value the router accepts.
      .map((segment) => (segment.startsWith('[') && segment.endsWith(']') ? 'example' : segment))
    return [`/${segments.join('/')}`]
  }).sort()
}

/** Routes whose pages configure the installation itself; they must never be open to every principal. */
const ADMIN_ROUTE_PREFIXES = ['/administration', '/browsers', '/design-system', '/docs', '/gateway', '/logs', '/settings']

test('spaces carry keys 1-5 in dock order', () => {
  assert.deepEqual(consoleSpaces.map((space) => [space.id, space.key]), [
    ['home', '1'],
    ['gateway', '2'],
    ['catalog', '3'],
    ['workspace', '4'],
    ['observe', '5'],
  ])
})

test('every nav item belongs to exactly one space, matching the Orbit information architecture', () => {
  const bySpace = Object.fromEntries(consoleSpaces.map((space) => [space.id, space.items.map((item) => item.label)]))
  assert.deepEqual(bySpace, {
    home: ['Map', 'Needs attention', 'Agent requests'],
    gateway: ['Servers', 'Skills', 'Import queue', 'Browsers', 'Clients', 'Capabilities', 'Loadouts', 'Routes', 'Virtual servers', 'Code Mode'],
    catalog: ['Discover', 'Create', 'Skills', 'Artifacts', 'Snippets', 'Bundles', 'Sources', 'Publishing', 'Jobs', 'Uploads'],
    workspace: ['Devices', 'Sessions', 'Definitions', 'Tasks', 'Projects', 'Dev containers', 'Stash', 'Files'],
    observe: ['Activity', 'Logs', 'Traces', 'Host'],
  })
  assert.deepEqual(consoleNavItems.map((item) => item.id), consoleSpaces.flatMap((space) => space.items.map((item) => item.id)))
  assert.equal(new Set(consoleNavItems.map((item) => item.id)).size, consoleNavItems.length)
})

test('browser bridge is a real control-plane destination', () => {
  const browsers = consoleNavItems.find((item) => item.id === 'Browsers')
  assert.ok(browsers)
  assert.equal(browsers.href, '/browsers')
})

test('visibleSpaces drops denied items and hides a space left empty', () => {
  const member = visibleSpaces(['scope.read', 'scope.operate'], true, false)
  const ids = member.flatMap((space) => space.items.map((item) => item.id))
  assert.ok(ids.includes('Sessions'))
  assert.ok(ids.includes('Artifacts'))
  assert.ok(!ids.includes('Logs'))
  assert.ok(!ids.includes('Create'))
  const readOnly = visibleSpaces(['scope.read'], true, false)
  assert.equal(readOnly.some((space) => space.id === 'observe'), false)
  assert.equal(readOnly.find((space) => space.id === 'catalog')?.key, '3')
})

test('visibleSpaces returns every space unfiltered in mock mode', () => {
  assert.equal(visibleSpaces([], false, true), consoleSpaces)
})

test('spaceForPath maps pill routes and space-only routes, and leaves settings spaceless', () => {
  assert.equal(spaceForPath('/'), 'home')
  assert.equal(spaceForPath('/gateways'), 'gateway')
  assert.equal(spaceForPath('/gateway'), 'gateway')
  assert.equal(spaceForPath('/tools'), 'gateway')
  assert.equal(spaceForPath('/skills'), 'catalog')
  assert.equal(spaceForPath('/loadouts'), 'gateway')
  assert.equal(spaceForPath('/devices'), 'workspace')
  assert.equal(spaceForPath('/projects'), 'workspace')
  assert.equal(spaceForPath('/usage'), 'observe')
  assert.equal(spaceForPath('/settings/core'), null)
  assert.equal(spaceForPath('/docs'), null)
  assert.equal(spaceForPath('/design-system'), null)
})

test('direct route manifest fails closed for unknown routes and gates known ones', () => {
  assert.equal(capabilityForPath('/settings/core'), 'platform.manage')
  assert.equal(capabilityForPath('/dev-containers'), 'scope.operate')
  assert.equal(capabilityForPath('/depot'), 'scope.read')
  assert.equal(capabilityForPath('/administration'), 'platform.manage')
  assert.equal(capabilityForPath('/projects'), 'scope.read')
  assert.equal(capabilityForPath('/stash'), 'scope.read')
  assert.equal(capabilityForPath('/gateway'), 'platform.manage')
  assert.equal(capabilityForPath('/not-a-product-route'), undefined)
})

test('only Skills admits a project-bound session without a durable authority projection', () => {
  assert.equal(allowsProjectBoundSessionFallback('/skills'), true)
  assert.equal(allowsProjectBoundSessionFallback('/skills/example'), true)
  assert.equal(allowsProjectBoundSessionFallback('/library'), false)
  assert.equal(allowsProjectBoundSessionFallback('/depot'), false)
})

test('every shipped app/(admin) route resolves to a capability instead of locking itself out', () => {
  const routes = shippedAdminRoutes()
  assert.ok(routes.includes('/projects') && routes.includes('/stash') && routes.includes('/settings/services') && !routes.includes('/settings/services/example'), `route enumeration must read the real app tree, saw: ${routes.join(', ')}`)
  const unresolved = routes.filter((route) => capabilityForPath(route) === undefined)
  assert.deepEqual(unresolved, [], 'a shipped route with no manifest entry is unreachable for every principal')
  const open = routes.filter((route) => capabilityForPath(route) === null)
  assert.deepEqual(open, [], 'every shipped route requires a server-projected capability')
  for (const route of routes) {
    if (ADMIN_ROUTE_PREFIXES.some((prefix) => route === prefix || route.startsWith(`${prefix}/`))) {
      assert.equal(capabilityForPath(route), 'platform.manage', `${route} configures the installation and must require platform.manage`)
    }
  }
})

test('workspace routes stay reachable for a plain member and admin routes do not', () => {
  const member = ['scope.read', 'scope.operate']
  const reachable = shippedAdminRoutes().filter((route) => { const required = capabilityForPath(route); return required !== null && required !== undefined && member.includes(required) })
  for (const route of ['/', '/projects', '/stash', '/depot', '/library', '/agents', '/tasks', '/dev-containers']) assert.ok(reachable.includes(route), `${route} must be reachable for a member`)
  for (const route of ['/administration', '/settings', '/logs', '/browsers']) assert.ok(!reachable.includes(route), `${route} must not be reachable for a member`)
})

test('the gateway space excludes the redundant Labby settings shortcut', () => {
  const gateway = consoleSpaces.find((space) => space.id === 'gateway')
  assert.deepEqual(gateway?.items.map((item) => item.href), ['/gateways', '/skill-sources', '/imports', '/browsers', '/clients', '/tools', '/loadouts', '/routes', '/virtual-servers', '/code-mode'])
  assert.equal(consoleNavItems.some((item) => item.id === 'Labby'), false)
  assert.equal(consoleNavItems.some((item) => item.href === '/settings/surfaces'), false)
})

test('an explicitly unsupported Stash service is omitted without hiding other routes', () => {
  const items = visibleSpaces(['scope.read'], false, false).flatMap((space) => space.items)
  assert.equal(items.some((item) => item.id === 'Stash'), false)
  assert.equal(items.some((item) => item.id === 'Overview'), true)
})

test('each space opens on its map page where the prototype has one', async () => {
  const { mapKindForPath, mapHrefForSpace } = await import('./nav-model.ts')
  assert.equal(mapKindForPath('/'), 'gateway')
  assert.equal(mapKindForPath('/devices'), 'fleet')
  assert.equal(mapKindForPath('/usage'), 'gateway')
  assert.equal(mapKindForPath('/depot'), 'galaxy')
  assert.equal(mapKindForPath('/gateways'), null)
  assert.equal(mapHrefForSpace('workspace'), '/devices')
  assert.equal(mapHrefForSpace('gateway'), '/')
  for (const space of consoleSpaces) {
    const first = space.items[0]
    if (space.id !== 'gateway') assert.ok(first.map, `${space.id} opens on its map page`)
  }
})
