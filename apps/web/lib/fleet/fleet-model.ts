import type { ConnectedClient } from '@/lib/types/gateway'
import type { ClientEdge } from '@/lib/types/metrics'

/**
 * The fleet view joins two admin-only sources by the redacted actor tag:
 * `gateway.clients.list` rows (registry `subject`) and usage `client_edges`
 * (`inbound_actor`). A device is a network origin; an agent is one client
 * identity on one origin. HTTP MCP is stateless, so there is no per-session
 * agent, and MCP carries no hostname, so devices are named by origin.
 */

export type FleetServer = { id: string; name: string; connected: boolean; healthy: boolean; calls: number; failed: number; avgMs?: number; p50Ms?: number }

export type FleetDevice = {
  id: string
  label: string
  origin: string
  userAgents: string[]
  calls: number
  agentIds: string[]
}

export type FleetAgent = {
  id: string
  deviceId: string
  label: string
  version?: string
  subjectTag?: string
  authorizedClientId?: string
  lastSeenAt?: string
  calls: number
  servers: Array<{ upstream: string; calls: number }>
}

export type FleetLink = { agentId: string; upstream: string; calls: number }

export type FleetModel = {
  devices: FleetDevice[]
  agents: FleetAgent[]
  servers: FleetServer[]
  links: FleetLink[]
}

export type FleetSelection = { kind: 'device' | 'agent' | 'server'; id: string }

export type FleetHighlight = { devices: Set<string>; agents: Set<string>; servers: Set<string> }

const UNKNOWN_ORIGIN = 'unknown'

type Identity = { subject?: string | null; clientName?: string | null; clientVersion?: string | null; authorizedClientId?: string | null; origin?: string | null }

export function agentKey(identity: Identity): string {
  return [identity.subject ?? '', identity.clientName ?? '', identity.clientVersion ?? '', identity.authorizedClientId ?? '', identity.origin || UNKNOWN_ORIGIN].join('|')
}

/** A short platform name from self-declared user agents, if any says one. */
export function devicePlatform(userAgents: readonly string[]): string | null {
  const joined = userAgents.join(' ')
  if (/Macintosh|Mac OS|darwin/i.test(joined)) return 'macOS'
  if (/Windows/i.test(joined)) return 'Windows'
  if (/Linux|X11/i.test(joined)) return 'Linux'
  return null
}

export function deviceLabel(origin: string): string {
  if (origin === 'local') return 'Gateway host'
  if (origin === UNKNOWN_ORIGIN) return 'Unknown origin'
  return origin
}

export function buildFleetModel(input: { clients: readonly ConnectedClient[]; edges: readonly ClientEdge[]; servers: readonly FleetServer[] }): FleetModel {
  const agents = new Map<string, FleetAgent>()
  const userAgents = new Map<string, Set<string>>()

  const ensureAgent = (identity: Identity, label: string): FleetAgent => {
    const id = agentKey(identity)
    let agent = agents.get(id)
    if (!agent) {
      agent = {
        id,
        deviceId: identity.origin || UNKNOWN_ORIGIN,
        label,
        ...(identity.clientVersion ? { version: identity.clientVersion } : {}),
        ...(identity.subject ? { subjectTag: identity.subject } : {}),
        ...(identity.authorizedClientId ? { authorizedClientId: identity.authorizedClientId } : {}),
        calls: 0,
        servers: [],
      }
      agents.set(id, agent)
    }
    return agent
  }

  for (const client of input.clients) {
    const agent = ensureAgent(
      { subject: client.subject, clientName: client.client_name, clientVersion: client.client_version, authorizedClientId: client.authorized_client_id, origin: client.network_origin },
      client.client_name ?? 'Unknown client',
    )
    const seen = client.last_seen_at ?? client.connected_at
    if (!agent.lastSeenAt || agent.lastSeenAt < seen) agent.lastSeenAt = seen
    if (client.user_agent) {
      const set = userAgents.get(agent.deviceId) ?? new Set<string>()
      set.add(client.user_agent)
      userAgents.set(agent.deviceId, set)
    }
  }

  const known = new Set(input.servers.map((server) => server.name))
  const links: FleetLink[] = []
  for (const edge of input.edges) {
    // A usage row whose client the in-memory registry no longer holds (for
    // example after a restart) still becomes an agent.
    const agent = ensureAgent(
      { subject: edge.inboundActor, clientName: edge.clientName, clientVersion: edge.clientVersion, authorizedClientId: edge.authorizedClientId, origin: edge.networkOrigin },
      edge.clientName ?? edge.agentId ?? 'Unknown client',
    )
    agent.calls += edge.calls
    if (!known.has(edge.upstream)) continue
    const existing = agent.servers.find((server) => server.upstream === edge.upstream)
    if (existing) existing.calls += edge.calls
    else agent.servers.push({ upstream: edge.upstream, calls: edge.calls })
    const link = links.find((candidate) => candidate.agentId === agent.id && candidate.upstream === edge.upstream)
    if (link) link.calls += edge.calls
    else links.push({ agentId: agent.id, upstream: edge.upstream, calls: edge.calls })
  }

  const devices = new Map<string, FleetDevice>()
  for (const agent of agents.values()) {
    agent.servers.sort((a, b) => b.calls - a.calls)
    const device = devices.get(agent.deviceId) ?? {
      id: agent.deviceId,
      label: deviceLabel(agent.deviceId),
      origin: agent.deviceId,
      userAgents: [...(userAgents.get(agent.deviceId) ?? [])].sort(),
      calls: 0,
      agentIds: [],
    }
    device.calls += agent.calls
    device.agentIds.push(agent.id)
    devices.set(agent.deviceId, device)
  }

  const byCalls = <T extends { calls: number; id: string }>(a: T, b: T) => b.calls - a.calls || a.id.localeCompare(b.id)
  return {
    devices: [...devices.values()].sort(byCalls),
    agents: [...agents.values()].sort(byCalls),
    servers: [...input.servers],
    links,
  }
}

/** Everything connected to the selection, traced in both directions. */
export function fleetHighlight(model: FleetModel, selection: FleetSelection | null): FleetHighlight | null {
  if (!selection) return null
  const agents = new Set<string>()
  if (selection.kind === 'device') {
    for (const agent of model.agents) if (agent.deviceId === selection.id) agents.add(agent.id)
  } else if (selection.kind === 'agent') {
    agents.add(selection.id)
  } else {
    const server = model.servers.find((candidate) => candidate.id === selection.id)
    for (const link of model.links) if (server && link.upstream === server.name) agents.add(link.agentId)
  }
  const devices = new Set<string>()
  const upstreams = new Set<string>()
  for (const agent of model.agents) {
    if (!agents.has(agent.id)) continue
    devices.add(agent.deviceId)
    for (const server of agent.servers) upstreams.add(server.upstream)
  }
  if (selection.kind === 'device') devices.add(selection.id)
  const servers = new Set(model.servers.filter((server) => upstreams.has(server.name)).map((server) => server.id))
  if (selection.kind === 'server') servers.add(selection.id)
  return { devices, agents, servers }
}
