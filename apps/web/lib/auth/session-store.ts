import { invalidateAuthorityRequests } from './authority-context.ts'
import { MalformedAuthorityResponseError, WorkspaceSelectionError, authorityIdentity, parseAuthoritySnapshot, resetAuthorityOpaqueValues, selectAuthorityWorkspace, type AuthorityOwner, type AuthoritySnapshot } from './authority.ts'
import { __reloadWorkspaceChoiceForTests, forgetWorkspaceChoice, recallWorkspaceChoice, rememberWorkspaceChoice } from './workspace-choice.ts'

export type SessionAuthority = AuthoritySnapshot
export type SessionAuthorityState = 'ready' | 'transport' | 'unprovisioned'
export type { AuthorityOwner, AuthoritySnapshot }

export type BrowserSessionState =
  | { status: 'loading' }
  | {
      status: 'authenticated'
      loginAvailable?: boolean
      bearerLoginAvailable?: boolean
      user: {
        sub: string
        email?: string | null
      }
      expiresAt: number
      csrfToken: string
      authority?: SessionAuthority
      /**
       * Server-declared authority state. `transport` means owner bootstrap is
       * pending; `unprovisioned` means the identity has no memberships yet.
       */
      authorityState?: SessionAuthorityState
      /** Server-provided recovery guidance for the non-ready authority states. */
      remediation?: string
      /**
       * True only when no owner exists yet and the server says this caller may
       * claim ownership. Every other non-ready session gets no bootstrap form.
       */
      ownerBootstrapAvailable?: boolean
      /** Compatibility presentation flag derived only from server-projected capabilities. */
      isAdmin?: boolean
      /**
       * The server accepts this browser session for the operator-only
       * administrator list and allowlist routes: its email is listed in
       * `LABBY_AUTH_ADMIN_EMAIL`. Independent of `isAdmin`, which every
       * allowlist-admitted admin holds. Absent on older servers, which never
       * grants those controls.
       */
      isConfiguredAdmin?: boolean
      projectId?: string
      /** Name of the workspace this tab had chosen, when the server no longer offers it. */
      unavailableWorkspace?: string
    }
  | {
      status: 'unauthenticated'
      loginAvailable?: boolean
      bearerLoginAvailable?: boolean
    }
  | {
      status: 'auth_error'
      /** Sign-in methods the server advertised before this check failed. */
      loginAvailable?: boolean
      bearerLoginAvailable?: boolean
      kind?: string
      message: string
      requestId?: string
    }

type SessionPayload =
  | {
      authenticated: true
      login_available?: boolean
      bearer_login_available?: boolean
      user: {
        sub: string
        email?: string | null
      }
      expires_at: number
      csrf_token: string
      authority_state?: string | null
      remediation?: string | null
      owner_bootstrap_available?: boolean | null
      is_configured_admin?: boolean | null
      project_id?: string | null
      principal_id?: string | null
      active_owner?: { kind?: string; id?: string } | null
      active_team_id?: string | null
      active_project_id?: string | null
      capabilities?: unknown
      authority_generation?: number | null
      owner?: unknown
      organization_id?: unknown
      teams?: unknown
      projects?: unknown
      project?: unknown
    }
  | {
      authenticated: false
      login_available?: boolean
      bearer_login_available?: boolean
    }

type SessionErrorPayload = {
  kind?: string
  message?: string
}

let currentState: BrowserSessionState = { status: 'loading' }
export const AUTHORITY_WORKSPACE_CHANGED_EVENT = 'labby:authority-workspace-changed'
let sessionGeneration = 0
const listeners = new Set<() => void>()

function emit() {
  for (const listener of listeners) {
    listener()
  }
}

function setState(next: BrowserSessionState) {
  const previousIdentity = sessionIdentity(currentState)
  const nextIdentity = sessionIdentity(next)
  if (previousIdentity !== nextIdentity) {
    sessionGeneration += 1
    invalidateAuthorityRequests(sessionGeneration)
  }
  currentState = next
  emit()
}

/**
 * The identity that decides whether a state change changes authority or project context.
 * Transport fields (CSRF token, expiry) are deliberately excluded: a session
 * refresh that only rotates them must neither abort in-flight requests nor
 * defeat the CSRF retry in `performServiceAction`.
 */
function sessionIdentity(state: BrowserSessionState) {
  if (state.status !== 'authenticated') return state.status
  return `authenticated:${state.user.sub}:${authorityIdentity(state.authority)}:${state.projectId ?? ''}`
}

function normalizeAuthority(payload: Extract<SessionPayload, { authenticated: true }>): SessionAuthority | undefined {
  switch (payload.authority_state) {
    // Valid sessions without durable authority: owner bootstrap is pending
    // (`transport`) or the identity has no memberships (`unprovisioned`). The
    // server sends every projection field as JSON null in both states.
    case 'transport':
    case 'unprovisioned':
      return undefined
    case 'ready':
      return parseAuthoritySnapshot(payload as unknown as Record<string, unknown>)
    case undefined:
    case null:
      break
    default:
      throw new MalformedAuthorityResponseError('unsupported authority_state')
  }
  // Servers that predate `authority_state`: a null field is not a projection.
  const hasProjection = [payload.authority_generation, payload.organization_id, payload.owner, payload.active_owner].some((value) => value != null)
  return hasProjection ? parseAuthoritySnapshot(payload as unknown as Record<string, unknown>) : undefined
}

/**
 * The single client-side owner-bootstrap guard. The server decides
 * availability; this only fails closed: bootstrap is offered only before an
 * owner exists (`transport`) and only on an explicit `true`. Used both when a
 * payload is normalized and by the auth gate, so injected or stale state can
 * never surface the form.
 */
export function ownerBootstrapOffered(state: {
  authorityState?: string | null
  ownerBootstrapAvailable?: boolean
}): boolean {
  return state.authorityState === 'transport' && state.ownerBootstrapAvailable === true
}

function normalizePayload(payload: SessionPayload): BrowserSessionState {
  if (!payload.authenticated) {
    return {
      status: 'unauthenticated',
      ...(typeof payload.login_available === 'boolean' ? { loginAvailable: payload.login_available } : {}),
      ...(typeof payload.bearer_login_available === 'boolean' ? { bearerLoginAvailable: payload.bearer_login_available } : {}),
    }
  }
  // Every session identity is keyed on the subject; an answer without one cannot be a session.
  if (typeof payload.user?.sub !== 'string') throw new MalformedAuthorityResponseError('user is missing')
  const authority = normalizeAuthority(payload)
  // normalizeAuthority already rejected unknown states, so any string left is one of ours.
  const authorityState = payload.authority_state ?? undefined
  const projectedProjectId = typeof payload.project_id === 'string'
    ? payload.project_id.trim() || undefined
    : undefined
  return {
    status: 'authenticated',
    ...(typeof payload.login_available === 'boolean' ? { loginAvailable: payload.login_available } : {}),
    ...(typeof payload.bearer_login_available === 'boolean' ? { bearerLoginAvailable: payload.bearer_login_available } : {}),
    user: payload.user,
    expiresAt: payload.expires_at,
    csrfToken: payload.csrf_token,
    authority,
    ...(authorityState ? { authorityState: authorityState as SessionAuthorityState } : {}),
    ...(authorityState !== 'ready' && typeof payload.remediation === 'string' && payload.remediation
      ? { remediation: payload.remediation }
      : {}),
    ownerBootstrapAvailable: ownerBootstrapOffered({
      authorityState,
      ownerBootstrapAvailable: payload.owner_bootstrap_available === true,
    }),
    isAdmin: authority?.capabilities.includes('platform.manage') ?? false,
    isConfiguredAdmin: payload.is_configured_admin === true,
    // Project-bound sessions can carry an explicit server-selected project
    // without the durable authority projection. Preserve that binding without
    // manufacturing authority or choosing from the caller's membership list.
    projectId: authority?.activeProjectId ?? projectedProjectId,
  }
}

export function subscribeToBrowserSession(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function getBrowserSessionState() {
  return currentState
}

export function getBrowserSessionContextIdentity() {
  return sessionIdentity(currentState)
}

export function getSessionCsrfToken() {
  return currentState.status === 'authenticated' ? currentState.csrfToken : undefined
}

/** An authenticated session that carries a project, so project-scoped requests can be issued. */
export type ProjectBoundSession = Extract<BrowserSessionState, { status: 'authenticated' }> & { projectId: string }

/**
 * Whether a session is bound to a project. Project-scoped pages mount their
 * content only for such a session; the server refuses every `artifacts.*`
 * action that arrives without `x-labby-project-id`.
 */
export function isProjectBoundSession(state: BrowserSessionState): state is ProjectBoundSession {
  return state.status === 'authenticated' && typeof state.projectId === 'string' && state.projectId.length > 0
}

export function getSessionProjectId() {
  return isProjectBoundSession(currentState) ? currentState.projectId : undefined
}

/**
 * The session context identity while the session is project-bound, or `''`.
 * A primitive snapshot for `useSyncExternalStore`: project-scoped pages key
 * their content on it, and a transport-only refresh (CSRF token, expiry)
 * leaves it unchanged so nothing re-renders.
 */
export function getProjectBoundSessionScope(): string {
  return isProjectBoundSession(currentState) ? sessionIdentity(currentState) : ''
}

export function getSessionAuthority() {
  return currentState.status === 'authenticated' ? currentState.authority : undefined
}

export function sessionHasCapability(capability: string) {
  return getSessionAuthority()?.capabilities.includes(capability) ?? false
}

/**
 * Whose workspace choice this is. A project the server bound the session to is
 * part of it: a choice made before the session was bound does not carry over.
 */
let workspaceChoiceOwner: string | undefined

function choiceOwner(sub: string, authority: AuthoritySnapshot) {
  return JSON.stringify([sub, authority.principalId, authority.organizationId, authority.activeProjectId ?? null])
}

/**
 * Put a session the server just described back in the workspace this tab chose.
 * The server always answers with its own default, so without this a reload or a
 * session refresh would move the tab to another workspace.
 */
function restoreWorkspaceChoice(state: BrowserSessionState): BrowserSessionState {
  if (state.status !== 'authenticated' || !state.authority) return state
  workspaceChoiceOwner = choiceOwner(state.user.sub, state.authority)
  const choice = recallWorkspaceChoice(workspaceChoiceOwner)
  if (!choice) return state
  try {
    const authority = selectAuthorityWorkspace(state.authority, choice)
    return { ...state, authority, projectId: authority.activeProjectId }
  } catch (error) {
    if (!(error instanceof WorkspaceSelectionError)) throw error
    forgetWorkspaceChoice()
    return { ...state, unavailableWorkspace: choice.name }
  }
}

export function selectSessionWorkspace(selection: { teamId?: string | null; projectId?: string | null }) {
  if (currentState.status !== 'authenticated' || !currentState.authority) throw new WorkspaceSelectionError('Labby does not know what you may do')
  const authority = selectAuthorityWorkspace(currentState.authority, selection)
  const { activeProjectId: projectId, activeTeamId: teamId } = authority
  rememberWorkspaceChoice(workspaceChoiceOwner ?? choiceOwner(currentState.user.sub, currentState.authority), {
    teamId,
    projectId,
    name: authority.projects.find((project) => project.id === projectId)?.name ?? projectId ?? teamId ?? 'Personal',
  })
  setState({ ...currentState, authority, projectId, unavailableWorkspace: undefined })
  if (typeof window !== 'undefined') window.dispatchEvent(new CustomEvent(AUTHORITY_WORKSPACE_CHANGED_EVENT))
  return authority
}

/** Authority-adjacent cache generation. Never expose the subject in cache keys. */
export function getBrowserSessionEpoch() {
  return sessionGeneration
}

/**
 * The sign-in methods the server last advertised. Only a session answer states
 * them, so a refused or failed check and a local sign-out carry them over.
 */
function advertisedSignInMethods() {
  if (currentState.status === 'loading') return {}
  const { loginAvailable, bearerLoginAvailable } = currentState
  return {
    ...(typeof loginAvailable === 'boolean' ? { loginAvailable } : {}),
    ...(typeof bearerLoginAvailable === 'boolean' ? { bearerLoginAvailable } : {}),
  }
}

export async function loadBrowserSession() {
  const generationAtStart = sessionGeneration
  let next: BrowserSessionState

  try {
    const response = await fetch('/auth/session', {
      cache: 'no-store',
      credentials: 'include',
    })

    if (response.ok) {
      const payload = (await response.json()) as SessionPayload
      next = normalizePayload(payload)
    } else if (response.status === 401 || response.status === 403) {
      next = { status: 'unauthenticated', ...advertisedSignInMethods() }
    } else {
      const payload = (await response.json().catch(() => null)) as SessionErrorPayload | null
      next = {
        status: 'auth_error',
        ...advertisedSignInMethods(),
        kind: payload?.kind,
        message: payload?.message || SESSION_ERROR_MESSAGE,
        requestId: response.headers.get('x-request-id') ?? undefined,
      }
    }
  } catch (error) {
    if (error instanceof MalformedAuthorityResponseError) {
      next = { status: 'auth_error', ...advertisedSignInMethods(), kind: 'incompatible_authority', message: error.message }
    } else {
    next = {
      status: 'auth_error',
      ...advertisedSignInMethods(),
      kind: 'network_error',
      message: SESSION_ERROR_MESSAGE,
    }
    }
  }

  if (generationAtStart !== sessionGeneration) {
    return currentState
  }

  next = restoreWorkspaceChoice(next)
  setState(next)
  return next
}

/** The server judged the submitted token and refused it. Every other failure leaves the token unjudged. */
export class BearerTokenRefusedError extends Error {}

export async function exchangeBearerBrowserSession(token: string) {
  const credential = token.trim()
  if (!credential) throw new Error('Enter the access token that Labby made during setup.')
  const response = await fetch('/auth/bearer-session', {
    method: 'POST',
    cache: 'no-store',
    credentials: 'include',
    headers: {
      authorization: `Bearer ${credential}`,
      accept: 'application/json',
    },
  }).catch(() => { throw new Error(SESSION_ERROR_MESSAGE) })
  if (!response.ok) {
    const payload = (await response.json().catch(() => null)) as SessionErrorPayload | null
    if (response.status === 401) throw new BearerTokenRefusedError(payload?.message || 'Labby did not accept that access token.')
    throw new Error(payload?.message || `Labby could not complete the token sign-in (HTTP ${response.status}). Try again.`)
  }
  return loadBrowserSession()
}

/** Consume the installer capability once; never retain it in application state. */
export async function redeemSetupBrowserHandoff(token: string) {
  if (!/^[A-Za-z0-9_-]{43}$/.test(token)) throw new Error('This setup link does not work. Run setup again.')
  const response = await fetch('/auth/setup-handoff/redeem', {
    method: 'POST', cache: 'no-store', credentials: 'include',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify({ token }),
  }).catch(() => { throw new Error(SESSION_ERROR_MESSAGE) })
  if (!response.ok) throw new Error('This local setup link expired or could not be verified. Run setup again.')
  return loadBrowserSession()
}

export class LogoutRevocationError extends Error {
  constructor(public readonly status?: number) {
    super(status === undefined
      ? 'The server could not be reached to revoke the session. Local sign-out completed; the server session may remain active until it expires.'
      : `The server did not confirm sign-out (HTTP ${status}). Local sign-out completed; the server session may remain active until it expires.`)
    this.name = 'LogoutRevocationError'
  }
}

/**
 * Sign the browser out. Local authority state is always cleared, even when the
 * server-side revocation fails: a browser that keeps rendering a workspace it
 * asked to leave is the worse failure. A failed revocation is still reported
 * to the caller as `LogoutRevocationError` so it can be surfaced separately.
 */
export async function logoutBrowserSession() {
  const csrfToken = getSessionCsrfToken()
  const loginMethods = advertisedSignInMethods()
  let failure: LogoutRevocationError | undefined
  try {
    const response = await fetch('/auth/logout', {
      method: 'POST',
      cache: 'no-store',
      credentials: 'include',
      headers: csrfToken
        ? {
            'x-csrf-token': csrfToken,
          }
        : undefined,
    })
    if (!response.ok) failure = new LogoutRevocationError(response.status)
  } catch {
    failure = new LogoutRevocationError()
  } finally {
    sessionGeneration += 1
    resetAuthorityOpaqueValues()
    forgetWorkspaceChoice()
    setState({ status: 'unauthenticated', ...loginMethods })
  }
  if (failure) throw failure
}

export function __setBrowserSessionStateForTests(state: BrowserSessionState) {
  sessionGeneration += 1
  currentState = state
  workspaceChoiceOwner = undefined
  __reloadWorkspaceChoiceForTests()
}
const SESSION_ERROR_MESSAGE = 'The sign-in page could not be reached. Try again.'
