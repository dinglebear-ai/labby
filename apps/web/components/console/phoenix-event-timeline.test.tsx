import assert from 'node:assert/strict'
import test from 'node:test'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { PhoenixEventTimeline, clusterEvents, phoenixContextWindow, phoenixTotalTokens } from './phoenix-event-timeline.tsx'

test('Phoenix activity is an icon-only collapsed graph with grouped tool calls', () => {
  const html = renderToStaticMarkup(<PhoenixEventTimeline events={[
    { method: 'item/completed', params: { item: { id: 'r1', type: 'reasoning', summary: 'Checked gateway health' }, secret: 'do-not-render' } },
    { method: 'item/started', params: { item: { id: 'm1', type: 'mcpToolCall', server: 'labby', tool: 'gateway', status: 'inProgress' } } },
    { method: 'item/completed', params: { item: { id: 'm1', type: 'mcpToolCall', server: 'labby', tool: 'gateway', status: 'completed' } } },
    { method: 'thread/tokenUsage/updated', params: { tokenUsage: { total: { totalTokens: 1242 } } } },
    { method: 'future/unknown', params: { text: 'internal protocol detail' } },
  ]}/> )
  assert.match(html, /aria-label="Phoenix activity"/)
  assert.match(html, /aria-label="labby · gateway\. 2 events"/)
  assert.match(html, /aria-expanded="false"/)
  assert.doesNotMatch(html, />Activity<|>labby · gateway<|Checked gateway health|do-not-render|internal protocol detail/)
})

test('Phoenix preserves reasoning, hooks and subagents behind distinct icon nodes', () => {
  const html = renderToStaticMarkup(<PhoenixEventTimeline events={[
    { method: 'item/reasoning/textDelta', params: { delta: 'private-ish visible reasoning summary' } },
    { method: 'hook/started', params: { run: { name: 'PreToolUse' } } },
    { method: 'item/started', params: { item: { type: 'collabToolCall', receiverThreadId: 'agent-7' } } },
  ]}/> )
  assert.match(html, /aria-label="Reasoning\. 1 event"/)
  assert.match(html, /aria-label="PreToolUse\. 1 event"/)
  assert.match(html, /aria-label="agent-7\. 1 event"/)
  assert.doesNotMatch(html, /private-ish visible reasoning summary/)
})

test('Phoenix context usage reads token usage notifications', () => {
  const events = [{ method: 'thread/tokenUsage/updated', params: { tokenUsage: { total: { totalTokens: 4096 }, modelContextWindow: 200_000 } } }]
  assert.equal(phoenixTotalTokens(events), 4096)
  assert.equal(phoenixContextWindow(events), 200_000)
  assert.equal(phoenixTotalTokens([{ method: 'thread/tokenUsage/updated', params: { tokenUsage: { last: { inputTokens: 1200, outputTokens: 42 } } } }]), 1242)
  assert.equal(phoenixContextWindow([{ method: 'usage', params: { usage: { model_context_window: 128_000 } } }]), 128_000)
})

test('Phoenix tool calls merge started and completed items and prefer the reported duration', async () => {
  const { phoenixToolCalls, formatPhoenixDuration, isPhoenixToolCallEvent } = await import('./phoenix-event-timeline.tsx')
  const calls = phoenixToolCalls([
    { method: 'item/started', received_at_ms: 100, params: { item: { id: 'x', type: 'mcpToolCall', server: 'github', tool: 'search_issues', arguments: { query: 'oauth', limit: 5, nested: { secret: 'hidden' } }, status: 'inProgress' } } },
    { method: 'item/completed', received_at_ms: 160, params: { item: { id: 'x', type: 'mcpToolCall', server: 'github', tool: 'search_issues', arguments: { query: 'oauth', limit: 5, nested: { secret: 'hidden' } }, status: 'completed' } } },
    { method: 'item/started', received_at_ms: 200, params: { item: { id: 'y', type: 'dynamicToolCall', tool: 'lookup', arguments: {}, status: 'inProgress' } } },
    { method: 'item/completed', params: { item: { id: 'z', type: 'agentMessage', text: 'not a call' } } },
  ])
  assert.deepEqual(calls, [
    { id: 'x', name: 'search_issues', args: 'oauth · 5', server: 'github', status: 'completed', durationMs: 60 },
    { id: 'y', name: 'lookup', args: undefined, server: undefined, status: 'inProgress', durationMs: undefined },
  ])
  assert.equal(formatPhoenixDuration(18), '18 ms')
  assert.equal(formatPhoenixDuration(2_000), '2.0 s')
  assert.equal(isPhoenixToolCallEvent({ method: 'item/mcpToolCall/progress', params: { item: { type: 'mcpToolCall' } } }), false)
})

test('Phoenix shows every notice of a group, and only the newest state of a tool call', () => {
  const warning = (message: string) => ({ method: 'warning', params: { message } })
  const status = (message: string) => ({ method: 'status/notification', params: { message } })
  const details = clusterEvents([
    warning('The model is not offered.'), warning('The mode is not offered.'), warning('The model is not offered.'),
    status('Reconnected'), status('Loaded'),
    { method: 'item/started', params: { item: { type: 'commandExecution', text: 'running' } } },
    { method: 'item/completed', params: { item: { type: 'commandExecution', text: 'done' } } },
  ]).map((cluster) => cluster.detail)
  assert.deepEqual(details, ['The model is not offered.\nThe mode is not offered.', 'Reconnected\nLoaded', 'done'])
})
