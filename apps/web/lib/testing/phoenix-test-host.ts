// A stand-in for Phoenix's agent host whose calls go through `fetch`, so panel
// tests can answer, delay or fail each one by its action name.
import { performServiceAction } from '../api/service-action-client.ts'
import { PhoenixApiError } from '../api/phoenix-client.ts'
import type { PhoenixSessionSummary } from '../api/phoenix-client.ts'
import { __setPhoenixHostForTests, type PhoenixHost } from '../api/phoenix-agent-host.ts'

function call<T>(action: string, params: object = {}) {
  return performServiceAction<T, PhoenixApiError>({
    action,
    params,
    serviceLabel: 'Phoenix',
    url: '/test/phoenix',
    source: 'phoenix',
    createError: (message, status, code) => new PhoenixApiError(status, message, code),
  })
}

const NO_SUMMARIES: ReadonlyMap<string, PhoenixSessionSummary> = new Map()

/** Methods can be replaced by a test, which then restores them. */
export const phoenixTestHost: PhoenixHost = {
  status: () => call('phoenix.status'),
  models: () => call('phoenix.models.list'),
  list: () => call('phoenix.session.list'),
  start: (model) => call('phoenix.session.start', { model }),
  read: (sessionId) => call('phoenix.session.read', { session_id: sessionId }),
  rename: (sessionId, title) => call('phoenix.session.rename', { session_id: sessionId, title }),
  close: (sessionId) => call('phoenix.session.close', { session_id: sessionId }),
  send: (sessionId, input, attachments = []) => call('phoenix.turn.send', { session_id: sessionId, input, attachments }),
  interrupt: (sessionId) => call('phoenix.turn.interrupt', { session_id: sessionId }),
  steer: (sessionId, input, attachments = []) => call('phoenix.turn.steer', { session_id: sessionId, input, attachments }),
  summaries: () => NO_SUMMARIES,
  release: async () => undefined,
  confirm: async () => undefined,
  answerInput: async () => undefined,
  // Agent settings have tests of their own; this host's agents offer none.
  agentOf: () => undefined,
  titleOf: () => undefined,
  settings: () => undefined,
  offered: async () => [],
  configure: async () => undefined,
  completions: async () => [],
  completionTriggers: () => ['/', '@'],
  // Nothing changes by itself here; phoenix-live-chat.test.tsx has a host that does.
  watched: () => undefined,
  onChange: () => () => undefined,
  moves: async () => [],
  online: () => true,
  fileChanges: () => undefined,
  followChanges: () => () => undefined,
  readContent: async () => ({ kind: 'text', text: '' }),
  discardChange: async () => undefined,
}

export function installPhoenixTestHost(): void {
  __setPhoenixHostForTests(phoenixTestHost)
}
