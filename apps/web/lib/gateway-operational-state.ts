import type { CapabilityKind, CapabilityObservation, CapabilityObservationValue } from './types/gateway'

export type GatewayOperationalKind =
  | 'disabled'
  | 'idle'
  | 'disconnected'
  | 'discovering'
  | 'degraded'
  | 'healthy'

export type GatewayOperationalInput = {
  enabled?: boolean
  status: {
    connected: boolean
    healthy: boolean
    catalog_warming?: boolean
    last_error?: string
    likely_stale_count?: number
    capability_observation?: Pick<CapabilityObservation, 'scope'> & Partial<Record<CapabilityKind, Pick<CapabilityObservationValue, 'state' | 'error'>>>
  }
  warnings?: ReadonlyArray<{ code: string; message: string }>
}

export type GatewayOperationalState = {
  kind: GatewayOperationalKind
  label: 'Disabled' | 'Disconnected' | 'Discovering' | 'Needs attention' | 'Healthy' | 'Not checked' | 'Idle'
  connectionLabel: 'Disabled' | 'Disconnected' | 'Connected' | 'Not checked' | 'Idle'
  connected: boolean
  needsAttention: boolean
  reason: string
}

function firstWarningMessage(gateway: GatewayOperationalInput): string | undefined {
  return gateway.warnings?.find((warning) => warning.message.trim().length > 0)?.message.trim()
}

function capabilityFailureReason(gateway: GatewayOperationalInput): string | undefined {
  const observation = gateway.status.capability_observation
  if (!observation) return undefined
  for (const kind of ['tools', 'resources', 'prompts', 'skills'] as const) {
    const family = observation[kind]
    if (family?.error?.trim()) return family.error.trim()
    if (family?.state === 'failed') {
      return kind[0].toUpperCase() + kind.slice(1) + ' capability discovery failed; refresh to retry.'
    }
  }
  return undefined
}

function degradedReason(gateway: GatewayOperationalInput): string {
  const warning = firstWarningMessage(gateway)
  if (warning) return warning

  const staleCount = gateway.status.likely_stale_count ?? 0
  if (staleCount > 0) {
    return String(staleCount) + ' likely stale runtime process' + (staleCount === 1 ? '' : 'es') + '.'
  }

  if (gateway.status.last_error?.trim()) return gateway.status.last_error.trim()
  const capabilityFailure = capabilityFailureReason(gateway)
  if (capabilityFailure) return capabilityFailure
  return 'Connected, but one or more health checks need attention.'
}

/**
 * Presentation model for the gateway's two independent dimensions:
 * connectivity and operator health.
 *
 * A connected server may still need attention because capability discovery or
 * runtime cleanup is degraded. Keeping that distinction explicit prevents the
 * UI from treating "connected" and "healthy" as interchangeable states.
 */
export function describeGatewayOperationalState(
  gateway: GatewayOperationalInput,
): GatewayOperationalState {
  const enabled = gateway.enabled !== false
  if (!enabled) {
    return {
      kind: 'disabled',
      label: 'Disabled',
      connectionLabel: 'Disabled',
      connected: false,
      needsAttention: false,
      reason: 'Server is disabled.',
    }
  }

  if (!gateway.status.connected) {
    const observation = gateway.status.capability_observation
    const families = observation ? [observation.tools, observation.resources, observation.prompts, observation.skills] : []
    const hasObservedFailure = gateway.status.last_error?.trim()
      || (gateway.warnings?.length ?? 0) > 0
      || (gateway.status.likely_stale_count ?? 0) > 0
      || capabilityFailureReason(gateway)
    // Credential-scoped status is cache-only: absence or idle expiry is not a
    // failed connection attempt and must not become an outage incident.
    if (observation?.scope === 'credential' && !hasObservedFailure) {
      const label = families.some((family) => family && family.state !== 'unknown') ? 'Idle' : 'Not checked'
      return {
        kind: 'idle', label, connectionLabel: label, connected: false, needsAttention: false,
        reason: label === 'Idle'
          ? 'No active connection for your credentials. Test this server to check its current status.'
          : 'This server has not been checked with your credentials. Test it to check its status.',
      }
    }
    return {
      kind: 'disconnected',
      label: 'Disconnected',
      connectionLabel: 'Disconnected',
      connected: false,
      needsAttention: true,
      reason:
        gateway.status.last_error?.trim()
        || firstWarningMessage(gateway)
        || 'Server is not connected.',
    }
  }

  const hasWarnings = (gateway.warnings?.length ?? 0) > 0
  const hasStaleRuntime = (gateway.status.likely_stale_count ?? 0) > 0
  const hasLastError = Boolean(gateway.status.last_error?.trim())
  const hasCapabilityFailure = Boolean(capabilityFailureReason(gateway))
  const hasNonWarmingHealthFailure =
    !gateway.status.healthy && gateway.status.catalog_warming !== true

  if (hasWarnings || hasStaleRuntime || hasLastError || hasCapabilityFailure || hasNonWarmingHealthFailure) {
    return {
      kind: 'degraded',
      label: 'Needs attention',
      connectionLabel: 'Connected',
      connected: true,
      needsAttention: true,
      reason: degradedReason(gateway),
    }
  }

  if (gateway.status.catalog_warming) {
    return {
      kind: 'discovering',
      label: 'Discovering',
      connectionLabel: 'Connected',
      connected: true,
      needsAttention: false,
      reason: 'Connected; capability discovery is still being populated.',
    }
  }

  return {
    kind: 'healthy',
    label: 'Healthy',
    connectionLabel: 'Connected',
    connected: true,
    needsAttention: false,
    reason: 'Connected and healthy.',
  }
}

export function gatewayNeedsAttention(gateway: GatewayOperationalInput): boolean {
  return describeGatewayOperationalState(gateway).needsAttention
}

const AUTHENTICATION = /\b401\b|unauthorized|invalid[_ ]token|authentication is required/i
const ACCESS = /\b403\b|forbidden/i
const TIMEOUT = /timeout|timed out/i
const CAUSES = [AUTHENTICATION, ACCESS, TIMEOUT]
const CAUSE_WORD = /^(?:401|403|unauthorized|invalid[_ ]token|authentication is required|forbidden|timeout|timed out)$/i

/** A URL, or an IP address or localhost with its port. */
const ADDRESS = /\b[a-z][a-z0-9+.-]{0,20}:\/\/[^\s'"`<>]+|(?:\b\d{1,3}(?:\.\d{1,3}){3}|\blocalhost|\[[\da-f:.]{2,45}\]|::):\d+\b/gi
/** An absolute, home or relative file path, or a scoped package such as `@scope/name`. */
const PATH = /(?<![\w@.~\\/-])(?:~|\.{1,2}|[a-z]:|@[\w.-]+)?[\\/][^\s'"`:<>]*/gi
/** The name of a missing credential, as the gateway words it. */
const CREDENTIAL = /\b(credential|env var|client_secret_env|environment secret) (?:`[^`]*`|'[^']*')/gi
/** What follows a package name or an option in one argument, as in `name@1.2`, `name==1.2` or `--name=30`. */
const VALUE = /(?<=\w)(?:@|[=<>~!]=)[^@/]*$|(?<=\w)=[\s\S]*$/

/** What the operator called the server, where it is and the command it runs. */
type GatewayLabels = { name?: string; config?: { url?: string; command?: string; args?: ReadonlyArray<string> } }

function hostOf(url: string | undefined): string[] {
  try {
    const { host, hostname } = new URL(url ?? '')
    return [host, hostname]
  } catch {
    return []
  }
}

/** What the gateway says of an upstream right after its unquoted name. */
const UPSTREAM_NAMED = '(?:stdio|HTTP|WebSocket|Unix|extension|has|is|does|must|requires|uses|declares|replied)\\b'
/** Longer ones are scripts given as an argument. They are left out as one text. */
const MAX_NAME = 500

/**
 * The part of an error that says what went wrong. Addresses, file paths, credential names and the server's own
 * name, host, command and arguments can hold any word or number, such as port 403 or a server named `srv-403`.
 */
function causeOf(reason: string, server: GatewayLabels): string {
  let cause = reason.replace(ADDRESS, '').replace(CREDENTIAL, '$1')
  const labels = [server.name, ...hostOf(server.config?.url), server.config?.command, ...(server.config?.args ?? [])]
    .map((label) => label?.trim() ?? '')
    .flatMap((label) => [label, label.replace(VALUE, '')])
    .filter((label) => CAUSES.some((pattern) => pattern.test(label)))
    .sort((left, right) => right.length - left.length)
  for (const label of new Set(labels)) {
    if (label.length > MAX_NAME) {
      cause = cause.replaceAll(label, '')
      continue
    }
    const literal = label.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    // A server may be named exactly `timeout`: that word is its name only where the message names the server, not
    // in "upstream timeout after 30s" or in a quoted value such as {"error":"timeout"}.
    const named = CAUSE_WORD.test(label)
      ? `(?<=\\b(?:executable|command for|unavailable for)\\s)${literal}(?![\\w-])|(?<=\\bupstream\\s)${literal}(?=\\s${UPSTREAM_NAMED})|(?<!":\\s?)([\`'"])${literal}\\1`
      : `(?<![\\w-])${literal}(?![\\w-])`
    cause = cause.replace(new RegExp(named, 'g'), '')
  }
  return cause.replace(PATH, '')
}

/** Calm recovery copy; raw backend diagnostics stay available in the inspector. */
export function gatewayRecoverySummary(state: GatewayOperationalState, server: GatewayLabels = {}): string {
  if (!state.needsAttention) return state.reason
  const cause = causeOf(state.reason, server)
  if (AUTHENTICATION.test(cause)) {
    return 'Upstream authentication failed. Review the credentials, then test the connection.'
  }
  if (ACCESS.test(cause)) {
    return 'Upstream access was denied. Review the account permissions, then test the connection.'
  }
  if (TIMEOUT.test(cause)) {
    return 'The upstream did not respond in time. Check its availability, then test the connection.'
  }
  return 'The server needs attention. Review its connection settings and technical diagnostics.'
}
