import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const route = readFileSync(new URL('./page.tsx', import.meta.url), 'utf8')
const source = readFileSync(new URL('../../../components/orbit/pages/observe/activity-page.tsx', import.meta.url), 'utf8')

test('the /usage route renders the Orbit Activity page inside Suspense for search params', () => {
  assert.match(route, /<Suspense fallback=\{null\}>\s*<ActivityPage \/>\s*<\/Suspense>/)
})

test('Activity follows the prototype head, tool table columns and Export action', () => {
  assert.match(source, /eyebrow="Observe"\s+title="Activity"\s+sub="Calls, response times, tokens and results, by server, tool, caller, permission and IP address."/)
  assert.match(source, />Export<\/OrbitButton>/)
  for (const label of ['Tool', 'Server', 'Calls', 'Avg', 'Share']) assert.match(source, new RegExp(`label: '${label}'`))
  assert.doesNotMatch(source, /ConsoleHero|observe-tiles/)
  assert.match(source, /onOpen=\{\(row\) => \{ setTool\(row\.name\); resetPaging\(\) \}\}/)
})

test('Activity keeps drill-downs, URL-scoped filters, call inspector and bounded cursor pagination', () => {
  assert.match(source, /<b>Metric drill-down:<\/b>/)
  assert.match(source, /if \(focus\) next\.set\('focus', focus\)/)
  assert.match(source, /if \(focusPercentile\) next\.set\('percentile', focusPercentile\)/)
  assert.match(source, /if \(outcome !== ALL\) next\.set\('outcome', outcome\)/)
  assert.match(source, /router\.replace\(query \? `\/usage\/\?\$\{query\}` : '\/usage\/', \{ scroll: false \}\)/)
  assert.match(source, /placeholder="Search calls"/)
  assert.match(source, /aria-label="Server"/)
  assert.match(source, /\{ id: 'failed', label: 'Failed' \}/)
  assert.match(source, /<SelectValue placeholder="Caller"/)
  assert.match(source, /const PAGE_SIZE = 50/)
  assert.match(source, /limit: PAGE_SIZE,\s+cursor,/)
  assert.match(source, /disabled=\{!data\?\.next_cursor\}/)
  assert.match(source, /<UsageCallCards calls=\{data\?\.calls\}/)
  assert.match(source, /<UsageCallDetail/)
  assert.match(source, /onOpen=\{\(call\) => setSelectedCall\(call\)\}/)
  assert.match(source, /rowLabel=\{\(call\) => `Details of call \$\{callTarget\(call\)\} from \$\{formatRelativeTime\(call\.ts\)\}`\}/)
  assert.match(source, /call\.subject_scoped \? 'Signed-in account' : 'Shared'/)
  assert.match(source, /showSurfaces \? \[\{ id: 'surface'/)
  assert.match(source, /showTokens \? \[\{ id: 'tokens'/)
})
