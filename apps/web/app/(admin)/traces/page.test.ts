import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const route = readFileSync(new URL('./page.tsx', import.meta.url), 'utf8')
const source = readFileSync(new URL('../../../components/orbit/pages/observe/traces-page.tsx', import.meta.url), 'utf8')

test('the /traces route renders the Orbit Traces page', () => {
  assert.match(route, /<TracesPage \/>/)
})

test('Traces follows the prototype head, toolbar chips and waterfall table', () => {
  assert.match(source, /eyebrow="Observe"\s+title="Traces"\s+sub="Correlated request flows from client to server and back, with every span\."/)
  assert.match(source, /placeholder="Filter traces"/)
  assert.match(source, /\{ id: 'slow', label: 'Slow'/)
  assert.match(source, /\{ id: 'errors', label: 'Errors'/)
  for (const header of ['Trace', 'Surface', 'Waterfall', 'Events', 'Duration']) assert.match(source, new RegExp(`<span role="columnheader">${header}</span>`))
  assert.match(source, /<TraceWaterfall trace=\{trace\} scaleMs=\{scaleMs\} \/>/)
  assert.doesNotMatch(source, /ConsoleHero|DashboardPanel/)
})

test('Traces keeps the bounded collection contract, URL handoff and native row expansion', () => {
  assert.match(source, /limit: TRACE_QUERY_LIMIT/)
  assert.match(source, /stop_after_limit: true,\s+correlated_only: true/)
  assert.match(source, /refreshInterval: 30_000, revalidateOnFocus: false/)
  assert.match(source, /const initialSearch = params\.get\('search'\) \?\? ''/)
  assert.match(source, /<TracesExplorer key=\{initialSearch\} initialSearch=\{initialSearch\} \/>/)
  assert.match(source, /trace\.upstreams\.join\(' '\)/)
  assert.match(source, /<details key=\{trace\.id\} role="row">/)
  assert.match(source, /<summary className="orbit-tr"/)
  assert.match(source, /trace\.events\.map\(\(event, index\)/)
  assert.match(source, /Retained traces require the lab:admin scope\./)
})
