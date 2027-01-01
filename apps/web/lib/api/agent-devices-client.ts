import { agentHostAction } from './agent-accounts-client.ts'
import type { AgentLoan } from './agent-relay-client.ts'

/** What Labby is doing on a device, in this order. */
export const DEVICE_STEPS = ['checking', 'downloads', 'sending', 'labby', 'node', 'adapters', 'service', 'starting'] as const

/** One of the caller's machines that Labby reaches over SSH. */
export interface AgentDevice {
  name: string
  ssh: string
  state: 'installing' | 'ready' | 'removing' | 'failed'
  /** Where the setup is, or stopped when it failed. */
  step?: string
  error?: { kind: string; message: string }
  /** Why the device downloads something itself, while it is set up. */
  note?: string
  /** Only when it is ready and was tried once. */
  online?: boolean
  version?: string
  /** There when it can borrow the accounts shared here. */
  sharing?: { connected: boolean; seen_at: string; loans: AgentLoan[] }
}

export interface SshCheck {
  host_key: { known: boolean; type?: string; fingerprint?: string }
  /** False while the host key is not known: Labby does not try. */
  signed_in: boolean
  /** There when the machine is no new one: this Labby's own, a linked Labby's, or a device. */
  already?: { as: 'this' | 'linked' | 'device'; name?: string }
}

/** What this Labby keeps to set devices up with. */
export interface DeviceDownloads { bytes: number; limit_bytes: number }

const mocked = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

/** The devices, and with them what this Labby keeps for setting them up. */
export async function loadAgentDevices(signal?: AbortSignal): Promise<{ devices: AgentDevice[]; downloads?: DeviceDownloads }> {
  if (mocked) return { devices: [{ name: 'workstation', ssh: 'workstation', state: 'ready', online: true, version: '3.0.0' }], downloads: { bytes: 405_686_354, limit_bytes: 2 ** 31 } }
  return agentHostAction('devices.list', {}, { signal })
}

export async function listAgentDevices(signal?: AbortSignal): Promise<AgentDevice[]> {
  return (await loadAgentDevices(signal)).devices
}

/** The hosts in this Labby's SSH configuration that it does not have yet. */
export async function listNewDeviceHosts(signal?: AbortSignal): Promise<string[]> {
  if (mocked) return ['buildbox']
  return (await agentHostAction<{ hosts: string[] }>('devices.hosts', {}, { signal })).hosts
}

/** Whether Labby can sign in to a host, and its key if that is new. */
export function checkSshHost(ssh: string): Promise<SshCheck> {
  return agentHostAction('devices.check', { ssh })
}

/** Start installing Labby there. `fingerprint` is the new host key the person confirmed. */
export function addAgentDevice(ssh: string, name: string, fingerprint?: string): Promise<AgentDevice> {
  return agentHostAction('devices.add', { ssh, name, ...(fingerprint ? { host_key_fingerprint: fingerprint } : {}) })
}

/** Let the device borrow the accounts shared here, or end that at once. */
export function shareWithDevice(name: string, shared: boolean): Promise<unknown> {
  return agentHostAction('devices.share', { name, shared })
}

/** Take Labby off the device, or with `forget` only off the list. */
export function removeAgentDevice(name: string, forget: boolean): Promise<unknown> {
  return agentHostAction('devices.remove', forget ? { name, forget } : { name })
}
