import { memoryActionUrl } from './gateway-config.ts'
import { performServiceAction, type ServiceActionError } from './service-action-client.ts'

/** One thing that Labby remembers for the signed-in person. */
export interface Fact {
  id: string
  text: string
  /** When it was saved or last edited. */
  at: string
}

export interface FactPage {
  facts: Fact[]
  /** Gets the next, older page. `null` on the last one. */
  next_before: string | null
}

export interface MemorySettings {
  on: boolean
  facts: number
  max_facts: number
  /** Why facts are found by their words alone, when they are. */
  problem?: string
}

export class MemoryApiError extends Error implements ServiceActionError {
  status: number
  code?: string
  param?: string

  constructor(message: string, status: number, code?: string, param?: string) {
    super(message)
    this.name = 'MemoryApiError'
    this.status = status
    this.code = code
    this.param = param
  }
}

const mocked = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

const MOCK_FACTS: Fact[] = [
  { id: '3', text: 'Use pnpm, never npm, in every web project', at: '2026-12-30T16:20:00.000Z' },
  { id: '2', text: 'For Atlas, run the slow tests on the build server and not on the laptop', at: '2026-12-22T09:05:00.000Z' },
  { id: '1', text: 'Billing questions go to Riley', at: '2026-11-02T10:00:00.000Z' },
]

function call<T>(action: string, params: object = {}, signal?: AbortSignal): Promise<T> {
  return performServiceAction<T, MemoryApiError>({
    action,
    params,
    signal,
    serviceLabel: 'Memory',
    url: memoryActionUrl(),
    createError: (message, status, code, param) => new MemoryApiError(message, status, code, param),
  })
}

export async function listFacts(before?: string, signal?: AbortSignal): Promise<FactPage> {
  if (mocked) return { facts: MOCK_FACTS, next_before: null }
  return call('memory.list', before ? { before } : {}, signal)
}

/** What a fact says now, or nothing once it is forgotten. */
export async function readFact(id: string): Promise<Fact | undefined> {
  // Ids count up, and a page starts with the newest fact before the one it is asked for.
  const page = await listFacts(String(Number(id) + 1))
  return page.facts.find((fact) => fact.id === id)
}

/** By words and by meaning, the best first. */
export async function searchFacts(query: string, signal?: AbortSignal): Promise<Fact[]> {
  if (mocked) return MOCK_FACTS.filter((fact) => fact.text.toLowerCase().includes(query.toLowerCase()))
  return (await call<{ facts: Fact[] }>('memory.search', { query, limit: 10 }, signal)).facts
}

/** `saved` is false when the fact was there already. */
export function saveFact(text: string): Promise<{ saved: boolean; fact: Fact }> {
  return call('memory.save', { text })
}

/** Fails when the fact no longer reads as `fact` does, so that a newer text is not lost. */
export async function editFact(fact: Fact, text: string): Promise<Fact> {
  return (await call<{ fact: Fact }>('memory.edit', { id: fact.id, text, previous_text: fact.text })).fact
}

export function forgetFact(fact: Fact): Promise<{ forgotten: boolean }> {
  return call('memory.forget', { id: fact.id, previous_text: fact.text })
}

export async function readMemorySettings(signal?: AbortSignal): Promise<MemorySettings> {
  if (mocked) return { on: true, facts: MOCK_FACTS.length, max_facts: 2000 }
  return call('memory.settings', {}, signal)
}

export function turnMemory(on: boolean): Promise<MemorySettings> {
  return call('memory.settings', { on })
}
