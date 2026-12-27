import assert from 'node:assert/strict'
import test from 'node:test'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import type { ActivityBucket } from '@/lib/api/agent-activity-client'
import type { UsageBucket } from '@/lib/api/agent-usage-client'
import { AgentActivityChart } from './agent-activity-chart'
import { AgentUsageChart } from './agent-usage-chart'

const start = '2026-12-26T00:00:00Z'
const activity: ActivityBucket = {
  start, turns: 7, running: 1, complete: 2, cancelled: 1, failed: 1, interrupted: 2, retried: 0, recovered: 0,
  subagent_turns: 0, subagent_failed: 0, ran_ms: null, ran_unknown: 0, waited_ms: null, waited_unknown: 0,
  questions: 0, tools: 0, tools_failed: 0, tools_denied: 0, tool_ms: null, tool_unknown: 0,
}
const usage: UsageBucket = {
  start, turns: 2, turns_running: 0, turns_unknown: 1, turns_partial: 0, input_tokens: null, cache_read_tokens: 9,
  cache_write_tokens: null, output_tokens: 0, total_tokens: 9, cost_usd: null, turns_without_cost: 2,
}

// Recharts needs a measured browser container to render geometry. Inspect the actual product composition,
// then render its tooltip with synthetic payloads without starting a browser or gateway.
const propsOf = (element: React.ReactElement): Record<string, unknown> => element.props as Record<string, unknown>
function chartOf(element: React.ReactElement) {
  assert.equal(typeof element.type, 'function')
  const frame = (element.type as (props: unknown) => React.ReactElement)(element.props)
  const chart = propsOf(frame).children as React.ReactElement
  const children = React.Children.toArray(propsOf(chart).children as React.ReactNode).filter(React.isValidElement)
  const bars = children.map(propsOf).filter((props) => props.stackId)
  const tooltip = children.map(propsOf).find((props) => props.content)?.content as React.ReactElement<{ active?: boolean; payload?: Array<{ payload: unknown }> }>
  assert.ok(tooltip)
  const data = propsOf(chart).data as unknown[]
  return {
    frame: propsOf(frame), chart: propsOf(chart), data, bars,
    readout: (index: number, active = true) => renderToStaticMarkup(React.cloneElement(tooltip, { active, payload: [{ payload: data[index] }] })),
  }
}

test('turn chart keeps original buckets and routes a bar click by its original index', () => {
  const picked: number[] = []
  const empty = { ...activity, start: '2026-12-25T00:00:00Z', turns: 0, running: 0, complete: 0, cancelled: 0, failed: 0, interrupted: 0 }
  const chart = chartOf(AgentActivityChart({ series: [empty, activity], size: 'day', onPick: (index) => picked.push(index) }))
  assert.match(String(chart.frame.className), /h-\[220px\]/)
  assert.equal(chart.chart.maxBarSize, 24)
  assert.equal(chart.chart.accessibilityLayer, false)
  assert.deepEqual(chart.bars.map((bar) => bar.dataKey), ['finished', 'stopped', 'failed'])
  assert.deepEqual(chart.bars.map((bar) => bar.radius), [undefined, undefined, [4, 4, 0, 0]])
  assert.deepEqual(chart.data, [
    { bucket: empty, start: empty.start, finished: 0, stopped: 0, failed: 0 },
    { bucket: activity, start, finished: 2, stopped: 1, failed: 3 },
  ])
  const pick = chart.bars[2].onClick as (datum: unknown, index: number) => void
  pick(chart.data[1], 1)
  assert.deepEqual(picked, [1])
  const tip = chart.readout(1)
  assert.match(tip, /backdrop-blur-md/)
  assert.match(tip, />3<.*Failed/)
  assert.match(tip, /1 still run/)
  assert.equal(chart.readout(1, false), '')
})

test('token chart keeps null payloads, hides only chart series and reads zero correctly', () => {
  const empty = { ...usage, start: '2026-12-25T00:00:00Z', turns: 0, turns_unknown: 0, cache_read_tokens: null, output_tokens: null }
  const chart = chartOf(AgentUsageChart({ series: [empty, usage], size: 'hour', shown: new Set(['input', 'output']) }))
  assert.match(String(chart.frame.className), /h-\[240px\]/)
  assert.equal(chart.chart.maxBarSize, 48)
  assert.equal(chart.chart.accessibilityLayer, undefined)
  assert.deepEqual(chart.bars.map((bar) => bar.dataKey), ['input', 'output'])
  assert.deepEqual(chart.bars.map((bar) => bar.radius), [undefined, [4, 4, 0, 0]])
  assert.ok(chart.bars.every((bar) => !bar.onClick))
  assert.deepEqual(chart.data[1], { bucket: usage, start, input: null, cached: 9, output: 0 })
  const tip = chart.readout(1)
  assert.match(tip, />unknown<.*New input/)
  assert.match(tip, />0<.*Output/)
  assert.match(tip, /1 of 2 turns unknown/)
  assert.doesNotMatch(tip, /Cached input|backdrop-blur-md/)
  const zero = chart.readout(0)
  assert.match(zero, />0<.*New input/)
  assert.doesNotMatch(zero, /unknown/)
})
