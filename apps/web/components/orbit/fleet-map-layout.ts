import type { FleetAgent, FleetDevice, FleetModel, FleetServer } from '@/lib/fleet/fleet-model'
import { column, core, donutArcs, orbRadius, orbitRadius, orbitScale, polar, serverAngles, type Point } from './map-geometry'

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

export function layoutFleetMap(model: FleetModel, options: { width: number; height: number; layers: FleetLayers }) {
  const { width, height, layers } = options
  const center = core(width, height, 0.55, 0.49)
  const scale = orbitScale(height, center.y, 90)
  const deviceList = layers.devices ? model.devices.slice(0, MAX_FLEET_DEVICES) : []
  const agentList = layers.agents ? model.agents.slice(0, MAX_FLEET_AGENTS) : []
  const serverList = layers.servers ? [...model.servers].sort((a, b) => a.name.localeCompare(b.name)) : []

  const devicePositions = column(deviceList.length, width * 0.25, center.y, 92)
  const agentPositions = column(agentList.length, width * 0.42, center.y, 62)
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
    r: orbRadius(agent.calls, maxAgent),
  }))
  const servers = serverList.map((server): FleetServer & Point & { r: number; orbit: number; angle: number } => {
    const angle = angles.get(server.name) ?? 0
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
    devices,
    agents,
    servers,
    edges,
    donut: donutArcs(agents.map((agent) => ({ id: agent.id, calls: agent.calls }))),
    deviceOverflow: layers.devices ? Math.max(0, model.devices.length - deviceList.length) : 0,
    agentOverflow: layers.agents ? Math.max(0, model.agents.length - agentList.length) : 0,
  }
}
