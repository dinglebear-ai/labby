import test from 'node:test'
import assert from 'node:assert/strict'

import type { BrowserSessionState } from '@/lib/auth/session-store'
import { activeSettingsPage, SETTINGS_PAGES, settingsPagesFor } from './settings-nav'

function authenticated(flags: { isAdmin?: boolean; isConfiguredAdmin?: boolean }): BrowserSessionState {
  return { status: 'authenticated', user: { sub: 'user' }, expiresAt: 1, csrfToken: 'csrf', authorityState: 'ready', ...flags }
}

test('settings pages follow the prototype groups in order', () => {
  const listed = SETTINGS_PAGES.filter((page) => !page.unlisted)
  assert.deepEqual([...new Set(listed.map((page) => page.group))], ['Gateway', 'Access', 'Health', 'Connections', 'Running Labby'])
  assert.deepEqual(listed.map((page) => page.label), [
    'Overview', 'Core', 'Ways to connect', 'Features', 'Advanced',
    'People and admins', 'Teams', 'Keys and passwords', 'Sign-in providers', 'Agent accounts', 'Approvals',
    'Doctor', 'Notifications',
    'Agent devices', 'Sign-in helper', 'Extract',
    'Setup', 'Service and updates', 'Backup and restore', 'Design system',
  ])
  assert.equal(new Set(SETTINGS_PAGES.map((page) => page.href)).size, SETTINGS_PAGES.length)
})

test('settings offers People and admins only to a configured admin', () => {
  const labels = (session: BrowserSessionState) => settingsPagesFor(session).map((page) => page.label)
  assert.equal(labels({ status: 'unauthenticated' }).includes('People and admins'), false)
  assert.equal(labels(authenticated({ isAdmin: false })).includes('Notifications'), false)
  assert.equal(labels(authenticated({ isAdmin: false })).includes('Agent accounts'), false)
  assert.equal(labels(authenticated({ isAdmin: false })).includes('Approvals'), false)
  assert.equal(labels(authenticated({ isAdmin: false })).includes('Agent devices'), false)
  assert.equal(labels(authenticated({ isAdmin: false })).includes('Sign-in helper'), false)
  // platform.manage alone: the server refuses the page's writes and its allowlist reads.
  const platformAdmin = labels(authenticated({ isAdmin: true, isConfiguredAdmin: false }))
  assert.equal(platformAdmin.includes('People and admins'), false)
  assert.equal(platformAdmin.includes('Notifications'), true)
  assert.equal(platformAdmin.includes('Extract'), true)
  assert.equal(platformAdmin.includes('Agent accounts'), true)
  const configuredAdmin = labels(authenticated({ isAdmin: true, isConfiguredAdmin: true }))
  assert.equal(configuredAdmin.includes('People and admins'), true)
})

test('settings selects one page for the overview and nested routes', () => {
  const pages = settingsPagesFor(authenticated({ isAdmin: true }))
  assert.equal(activeSettingsPage('/settings/', pages)?.id, 's-overview')
  assert.equal(activeSettingsPage('/settings', pages)?.id, 's-overview')
  assert.equal(activeSettingsPage('/settings/core', pages)?.id, 's-core')
  assert.equal(activeSettingsPage('/settings/core/', pages)?.id, 's-core')
  assert.equal(activeSettingsPage('/settings/services/', pages)?.label, 'MCP servers')
})
