import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { projectAgentHostChat } from '../../lib/api/phoenix-agent-host-projection.ts'
import { PhoenixConversation } from './phoenix-conversation.tsx'

const noop = () => undefined

test('a new turn does not claim a previous turn\'s unfinished stream', () => {
  const html = renderToStaticMarkup(<PhoenixConversation
    messages={[
      { role: 'user', text: 'First question', created_at_ms: 100, turn_id: 'first' },
      { role: 'user', text: 'New question', created_at_ms: 300, turn_id: 'second' },
      { role: 'assistant', text: 'Second answer', created_at_ms: 500, turn_id: 'second' },
    ]}
    events={[{ method: 'item/agentMessage/delta', received_at_ms: 200, params: { turnId: 'first', delta: 'Unfinished first answer' } }]}
    onCopy={noop} onRetry={noop} onEdit={noop}
  />)
  assert.match(html, /Unfinished first answer/)
  assert.match(html, /Second answer/)
})

test('a turn from a sender whose clock is behind shows below the turns before it, with the time it came with', () => {
  const turn = (id: string, startedAt: string) => ({ id, startedAt, state: 'complete', message: { text: `${id} question` }, responseParts: [{ kind: 'markdown', content: `${id} answer` }] })
  const { messages, events } = projectAgentHostChat({ resource: 'ahp-chat:/c1', turns: [turn('First', '2026-12-19T10:05:00.000Z'), turn('Second', '2026-12-19T10:00:00.000Z')] })
  const html = renderToStaticMarkup(<PhoenixConversation messages={messages} events={events} onCopy={noop} onRetry={noop} onEdit={noop}/>)
  assert.deepEqual(html.match(/(First|Second) (question|answer)/g), ['First question', 'First answer', 'Second question', 'Second answer'])
  assert.deepEqual([...html.matchAll(/dateTime="([^"]+?):\d\d\.\d+Z"/g)].map((match) => match[1]), ['2026-12-19T10:05', '2026-12-19T10:05', '2026-12-19T10:00', '2026-12-19T10:00'])
})

for (const suffix of ['second', 'partial']) {
  test(`same-turn steering reconciles preceding deltas: ${suffix}`, () => {
    const html = renderToStaticMarkup(<PhoenixConversation
      messages={[
        { role: 'user', text: 'Question', created_at_ms: 100, turn_id: 'first' },
        { role: 'user', text: 'Steer', created_at_ms: 300, turn_id: 'first' },
        { role: 'assistant', text: 'First second', created_at_ms: 500, turn_id: 'first' },
      ]}
      events={[
        { method: 'item/agentMessage/delta', received_at_ms: 200, params: { turnId: 'first', delta: 'First ' } },
        { method: 'item/agentMessage/delta', received_at_ms: 400, params: { turnId: 'first', delta: suffix } },
      ]}
      onCopy={noop} onRetry={noop} onEdit={noop}
    />)
    assert.equal((html.match(/First /g) ?? []).length, 1, 'steering must not leave a duplicated prefix')
    assert.equal((html.match(/aria-label="Copy answer"/g) ?? []).length, 1)
    assert.match(html, /Steer/)
    if (suffix === 'partial') {
      assert.match(html, /First second/)
      assert.doesNotMatch(html, /partial/)
    } else {
      assert.ok(html.indexOf('First ') < html.indexOf('Steer'))
      assert.ok(html.indexOf('Steer') < html.indexOf('second'))
    }
  })
}

test('each completed streamed turn keeps its own copy and regenerate controls', async () => {
  const { installTestDom, renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  installTestDom()
  const copied: Array<[string, number]> = []
  const retried: number[] = []
  const view = await renderClient(<PhoenixConversation
    messages={[
      { role: 'user', text: 'First question', created_at_ms: 100 },
      { role: 'assistant', text: 'First answer', created_at_ms: 300 },
      { role: 'user', text: 'Second question', created_at_ms: 400 },
      { role: 'assistant', text: 'Second answer', created_at_ms: 600 },
    ]}
    events={[
      { method: 'item/agentMessage/delta', received_at_ms: 200, params: { turnId: 'first', delta: 'First answer' } },
      { method: 'item/agentMessage/delta', received_at_ms: 500, params: { turnId: 'second', delta: 'Second answer' } },
    ]}
    onCopy={(text, index) => copied.push([text, index])} onRetry={index => retried.push(index)} onEdit={noop}
  />)
  try {
    const copies = [...view.container.querySelectorAll<HTMLButtonElement>('button[aria-label="Copy answer"]')]
    const retries = [...view.container.querySelectorAll<HTMLButtonElement>('button[aria-label="Copy preceding prompt to new conversation"]')]
    assert.equal(copies.length, 2)
    assert.equal(retries.length, 2)
    await act(async () => { copies.forEach(button => button.click()); retries.forEach(button => button.click()) })
    assert.deepEqual(copied, [['First answer', 1], ['Second answer', 3]])
    assert.deepEqual(retried, [1, 3])
  } finally { await view.unmount() }
})

for (const delta of ['First ', 'Earlier answer']) {
  test(`completed assistant text survives an incomplete or revised stream: ${delta}`, () => {
    const html = renderToStaticMarkup(<PhoenixConversation
      messages={[
        { role: 'user', text: 'Question', created_at_ms: 100 },
        { role: 'assistant', text: 'First second', created_at_ms: 300 },
      ]}
      events={[{ method: 'item/agentMessage/delta', received_at_ms: 200, params: { turnId: 'first', delta } }]}
      onCopy={noop} onRetry={noop} onEdit={noop}
    />)
    assert.match(html, /First second/)
    assert.equal((html.match(/aria-label="Copy answer"/g) ?? []).length, 1)
    assert.equal((html.match(/data-phoenix-message="assistant-stream"/g) ?? []).length, 0, 'completed text replaces an incomplete stream')
  })
}

test('Phoenix interleaves streamed assistant text and tool activity running in is order', () => {
  const html = renderToStaticMarkup(<PhoenixConversation
    messages={[
      { role: 'user', text: 'Investigate it', created_at_ms: 100 },
      { role: 'assistant', text: 'First chunk second chunk', created_at_ms: 500 },
    ]}
    events={[
      { method: 'item/agentMessage/delta', received_at_ms: 200, sequence: 1, params: { turnId: 't1', delta: 'First chunk ' } },
      { method: 'item/started', received_at_ms: 300, sequence: 2, params: { turnId: 't1', item: { id: 'tool-1', type: 'mcpToolCall', server: 'labby', tool: 'gateway.status' } } },
      { method: 'item/completed', received_at_ms: 350, sequence: 3, params: { turnId: 't1', item: { id: 'tool-1', type: 'mcpToolCall', server: 'labby', tool: 'gateway.status', status: 'completed' } } },
      { method: 'item/agentMessage/delta', received_at_ms: 400, sequence: 4, params: { turnId: 't1', delta: 'second chunk' } },
    ]}
    copiedIndex={undefined} onRetry={noop} onCopy={noop} onEdit={noop}
  />)
  const first = html.indexOf('First chunk')
  const tool = html.indexOf('labby · gateway.status')
  const second = html.indexOf('second chunk')
  assert.ok(first >= 0 && tool > first && second > tool, html)
  assert.equal((html.match(/First chunk second chunk/g) ?? []).length, 0, 'final persisted assistant message must not duplicate streamed text')
})

test('Phoenix keeps reasoning collapsed while preserving its chronological slot', () => {
  const html = renderToStaticMarkup(<PhoenixConversation
    messages={[{ role: 'user', text: 'Go', created_at_ms: 10 }]}
    events={[
      { method: 'item/agentMessage/delta', received_at_ms: 20, sequence: 1, params: { turnId: 't2', delta: 'Before ' } },
      { method: 'item/reasoning/textDelta', received_at_ms: 30, sequence: 2, params: { turnId: 't2', delta: 'hidden reasoning details' } },
      { method: 'item/agentMessage/delta', received_at_ms: 40, sequence: 3, params: { turnId: 't2', delta: 'after' } },
    ]}
    copiedIndex={undefined} onRetry={noop} onCopy={noop} onEdit={noop}
  />)
  assert.ok(html.indexOf('Before') < html.indexOf('aria-label="Reasoning. 1 event"'))
  assert.ok(html.indexOf('aria-label="Reasoning. 1 event"') < html.indexOf('after'))
  assert.doesNotMatch(html, /hidden reasoning details/)
})

test('tool calls render as one card with monospace calls and durations, not in the icon rail', () => {
  const html = renderToStaticMarkup(<PhoenixConversation
    messages={[
      { role: 'user', text: 'Why is youtube slow?', created_at_ms: 100 },
      { role: 'assistant', text: 'youtube is rate limited.', created_at_ms: 900 },
    ]}
    events={[
      { method: 'item/started', received_at_ms: 200, sequence: 1, params: { item: { id: 'a', type: 'mcpToolCall', server: 'labby', tool: 'gateway', arguments: { action: 'server.get', params: { name: 'youtube' } }, status: 'inProgress' } } },
      { method: 'item/completed', received_at_ms: 230, sequence: 2, params: { item: { id: 'a', type: 'mcpToolCall', server: 'labby', tool: 'gateway', arguments: { action: 'server.get', params: { name: 'youtube' } }, status: 'completed', durationMs: 18 } } },
      { method: 'item/started', received_at_ms: 300, sequence: 3, params: { item: { id: 'b', type: 'mcpToolCall', server: 'labby', tool: 'server_logs', arguments: { action: 'query', params: { server: 'youtube', level: 'warn' } }, status: 'inProgress' } } },
      { method: 'item/completed', received_at_ms: 800, sequence: 4, params: { item: { id: 'b', type: 'mcpToolCall', server: 'labby', tool: 'server_logs', arguments: { action: 'query', params: { server: 'youtube', level: 'warn' } }, status: 'failed' } } },
      { method: 'item/completed', received_at_ms: 400, sequence: 5, params: { item: { id: 'r', type: 'reasoning', summary: 'thinking' } } },
    ]}
    copiedIndex={undefined} onRetry={noop} onCopy={noop} onEdit={noop}
  />)
  assert.match(html, /aria-label="Phoenix tool calls"/)
  assert.match(html, />2 CALLS</)
  assert.match(html, /gateway\.server\.get youtube<\/span><span class="phoenix-meta">18 ms</)
  assert.match(html, /server_logs\.query youtube · warn<\/span><span class="phoenix-meta">failed · 500 ms</)
  assert.match(html, /orbit-dot orbit-dot-error/)
  assert.doesNotMatch(html, /aria-label="labby · gateway/, 'calls leave the icon rail')
  assert.match(html, /aria-label="Reasoning\. 1 event"/, 'other activity stays in the rail')
  assert.ok(html.indexOf('Why is youtube slow?') < html.indexOf('2 CALLS'))
  assert.ok(html.indexOf('2 CALLS') < html.indexOf('youtube is rate limited.'))
})
