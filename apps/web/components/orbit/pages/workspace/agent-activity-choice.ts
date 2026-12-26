import type { ActivityDimension, ActivityQuery } from '@/lib/api/agent-activity-client'

/** One value that sessions are narrowed to. */
export interface SessionFilter { by: ActivityDimension; key: string | null; name: string }

/** What the reader picked. */
export interface ActivityChoice {
  /** Whole days before today. */
  days: number
  /** One bar of the chart, in place of `days`. */
  span?: { since: string; until: string; label: string }
  everyone: boolean
  linked: boolean
  filters: SessionFilter[]
  tool?: string
  /** Only sessions with recorded turns, as the numbers of the overview count. */
  recorded: boolean
}

export interface OpenSession { session: string; labby: string | null }

export function filtersToQuery(filters: SessionFilter[], tool: string | undefined): Pick<ActivityQuery, 'only' | 'tool'> {
  return { only: Object.fromEntries(filters.map((filter) => [filter.by, filter.key])), ...(tool === undefined ? {} : { tool }) }
}

export type View = 'overview' | 'sessions' | 'tokens'

/** Where on the page the reader is. The address holds it, so that it can be sent and gone back to. */
export interface Place { view: View; open?: OpenSession; everyone: boolean; linked: boolean }

export function placeOf(search: string): Place {
  const params = new URLSearchParams(search)
  const view = params.get('view')
  const session = params.get('session')
  return {
    view: session || view === 'sessions' ? 'sessions' : view === 'tokens' ? 'tokens' : 'overview',
    ...(session ? { open: { session, labby: params.get('labby') } } : {}),
    everyone: params.get('whose') === 'everyone',
    linked: params.get('where') === 'linked',
  }
}

export function addressOf(place: Place): string {
  const params = new URLSearchParams()
  if (place.view !== 'overview') params.set('view', place.view)
  if (place.open) params.set('session', place.open.session)
  if (place.open?.labby) params.set('labby', place.open.labby)
  if (place.everyone) params.set('whose', 'everyone')
  if (place.linked) params.set('where', 'linked')
  return params.size ? `?${params}` : ''
}
