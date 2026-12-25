import { agentHostAction } from './agent-accounts-client.ts'

/** What Labby is doing on a device, in this order. */
export const DEVICE_STEPS = ['checking', 'labby', 'node', 'adapters', 'service', 'starting'] as const

/** One of the caller's machines that Labby reaches over SSH. */
export interface AgentDevice {
  name: string
  ssh: string
  state: 'installing' | 'ready' | 'removing' | 'failed'
  step?: string
  error?: { kind: string; message: string }
  /** Only when it is ready and was tried once. */
  online?: boolean
  version?: string
}

export interface SshCheck {
  host_key: { known: boolean; type?: string; fingerprint?: string }
  /** False while the host key is not known: Labby does not try. */
  signed_in: boolean
  os?: string
  arch?: string
  user?: string
}

const mocked = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

export async function listAgentDevices(signal?: AbortSignal): Promise<AgentDevice[]> {
  if (mocked) return [{ name: 'workstation', ssh: 'workstation', state: 'ready', online: true, version: '3.0.0' }]
  return (await agentHostAction<{ devices: AgentDevice[] }>('devices.list', {}, { signal })).devices
}

/** Whether Labby can sign in to a host, and its key if that is new. */
export function checkSshHost(ssh: string, signal?: AbortSignal): Promise<SshCheck> {
  return agentHostAction('devices.check', { ssh }, { signal })
}

/** Start installing Labby there. `fingerprint` is the new host key the person confirmed. */
export function addAgentDevice(ssh: string, name: string, fingerprint?: string): Promise<AgentDevice> {
  return agentHostAction('devices.add', { ssh, name, ...(fingerprint ? { host_key_fingerprint: fingerprint } : {}) })
}

/** Take Labby off the device, or with `forget` only off the list. */
export function removeAgentDevice(name: string, forget: boolean): Promise<unknown> {
  return agentHostAction('devices.remove', forget ? { name, forget } : { name })
}
