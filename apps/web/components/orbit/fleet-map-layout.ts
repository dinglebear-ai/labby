import type { FleetAgent, FleetDevice, FleetModel, FleetServer } from '@/lib/fleet/fleet-model'
import { pickMapServers } from './gateway-map-layout'
import { clientArc, core, donutArcs, orbRadius, orbitRadius, orbitScale, polar, serverAngles, type Point } from './map-geometry'

export type FleetLayers = { devices: boolean; agents: boolean; servers: boolean }

export type FleetEdge = {
  id: string
  kind: 'device' | 'agent' | 'server'
  from: Point
  to: Point
  /** Endpoint ids, used to dim edges outside the highlighted path. */
  ends: { device?: string; agent?: string; server?: string }
  weight: number
}

export const MAX_FLEET_DEVICES = 10
export const MAX_FLEET_AGENTS = 12
/** Devices orbit the core on this ring, to its left. */
export const DEVICE_ORBIT = 400
/** Each device's agents orbit it on this ring, three times as fast as devices turn. */
export const AGENT_MOON_ORBIT = 78
const AGENT_SPIN = 3

/** `drift` (degrees) turns the servers about the core, as on the gateway map. */
export function layoutFleetMap(model: FleetModel, options: { width: number; height: number; layers: FleetLayers; drift?: number }) {
  const { width, height, layers } = options
  const center = core(width, height, 0.55, 0.49)
  const scale = orbitScale(height, center.y, 90)
  const deviceList = layers.devices ? model.devices.slice(0, MAX_FLEET_DEVICES) : []
  const agentList = layers.agents ? model.agents.slice(0, MAX_FLEET_AGENTS) : []
  const picked = layers.servers ? pickMapServers(model.servers) : { shown: [], hidden: 0 }
  const serverList = [...picked.shown].sort((a, b) => a.name.localeCompare(b.name))

  const drift = options.drift ?? 0
  const moonRadius = AGENT_MOON_ORBIT * scale
  // Devices fan out around 180° (left of the core), at most 30° apart.
  const spread = deviceList.length > 1 ? Math.min(30, 120 / (deviceList.length - 1)) : 0
  const devicePositions = deviceList.map((_, index) => polar(center, DEVICE_ORBIT * scale, 180 + drift + ((deviceList.length - 1) / 2 - index) * spread))
  const deviceAt = new Map(deviceList.map((device, index) => [device.id, devicePositions[index]]))
  // Agents ride their device's moon orbit; agents without a shown device sit on the client arc.
  const loose = agentList.filter((agent) => !deviceAt.has(agent.deviceId))
  const looseAt = clientArc(loose.length, center, 250 * scale, drift)
  const agentPositions = agentList.map((agent) => {
    const device = deviceAt.get(agent.deviceId)
    if (!device) return looseAt[loose.indexOf(agent)]
    const siblings = agentList.filter((candidate) => candidate.deviceId === agent.deviceId)
    const slot = siblings.indexOf(agent)
    return polar(device, moonRadius, 90 + (360 / siblings.length) * slot + drift * AGENT_SPIN)
  })
  const maxDevice = deviceList.reduce((max, device) => Math.max(max, device.calls), 0)
  const maxAgent = agentList.reduce((max, agent) => Math.max(max, agent.calls), 0)
  const maxServer = serverList.reduce((max, server) => Math.max(max, server.calls), 0)
  const angles = serverAngles(serverList.map((server) => server.name))

  const devices = deviceList.map((device, index): FleetDevice & Point & { glow: number } => ({
    ...device,
    ...devicePositions[index],
    glow: maxDevice > 0 ? device.calls / maxDevice : 0,
  }))
  const agents = agentList.map((agent, index): FleetAgent & Point & { r: number } => ({
    ...agent,
    ...agentPositions[index],
    // Agent orbs stay small, as the prototype's client orbs (9 + 3 per session) do.
    r: 5 + 3 * Math.sqrt(maxAgent > 0 ? Math.min(1, agent.calls / maxAgent) : 0),
  }))
  const servers = serverList.map((server): FleetServer & Point & { r: number; orbit: number; angle: number } => {
    const angle = (angles.get(server.name) ?? 0) + (options.drift ?? 0)
    const orbit = orbitRadius(server.avgMs, server.connected) * scale
    return { ...server, ...polar(center, orbit, angle), r: orbRadius(server.calls, maxServer), orbit, angle }
  })

  const deviceById = new Map(devices.map((device) => [device.id, device]))
  const agentById = new Map(agents.map((agent) => [agent.id, agent]))
  const edges: FleetEdge[] = []
  if (layers.devices && layers.agents) {
    for (const agent of agents) {
      const device = deviceById.get(agent.deviceId)
      if (device) edges.push({ id: `d:${agent.id}`, kind: 'device', from: device, to: agent, ends: { device: device.id, agent: agent.id }, weight: agent.calls })
    }
  } else if (layers.devices) {
    for (const device of devices) edges.push({ id: `d:${device.id}`, kind: 'device', from: device, to: center, ends: { device: device.id }, weight: device.calls })
  }
  for (const agent of agents) {
    const known = agentById.get(agent.id)
    if (known) edges.push({ id: `a:${agent.id}`, kind: 'agent', from: known, to: center, ends: { agent: agent.id, device: agent.deviceId }, weight: agent.calls })
  }
  for (const server of servers) {
    edges.push({ id: `s:${server.id}`, kind: 'server', from: center, to: server, ends: { server: server.id }, weight: server.calls })
  }

  return {
    core: center,
    scale,
    moonRadius,
    /** Servers left off the map (idle in the window) when there are many. */
    hiddenServers: picked.hidden,
    devices,
    agents,
    servers,
    edges,
    donut: donutArcs(agents.map((agent) => ({ id: agent.id, calls: agent.calls }))),
    deviceOverflow: layers.devices ? Math.max(0, model.devices.length - deviceList.length) : 0,
    agentOverflow: layers.agents ? Math.max(0, model.agents.length - agentList.length) : 0,
  }
}
