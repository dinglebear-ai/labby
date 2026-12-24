import { performServiceAction, type ServiceActionError } from '@/lib/api/service-action-client'
import { setupActionUrl } from '@/lib/api/gateway-config'
import type { OperationProperty } from '@/components/gateway/tool-input-form'
import type { Gateway } from '@/lib/types/gateway'

/** The endpoint the server accepts for a first tool check, or undefined when this server cannot take one. */
export function firstToolCheckEndpoint(gateway: Pick<Gateway, 'enabled' | 'source' | 'config'>): string | undefined {
  const { url, command, oauth_enabled: oauth } = gateway.config
  if (!url || command || oauth || gateway.source === 'in_process' || gateway.enabled === false) return undefined
  try {
    const parsed = new URL(url)
    return parsed.protocol === 'https:' && !parsed.username && !parsed.password && !parsed.search && !parsed.hash ? url : undefined
  } catch { return undefined }
}

export type FirstUseTool = { name: string; description: string; reviewFingerprint: string; inputSchema: { properties?: Record<string, OperationProperty>; required?: string[] } }
export async function listFirstUseTools(name: string, expectedUrl: string, signal?: AbortSignal): Promise<FirstUseTool[]> {
  const result = await verificationAction<{ tools: FirstUseTool[] }>('mcp.verification.tools', { name, expected_url: expectedUrl }, signal)
  if (!Array.isArray(result.tools) || result.tools.length > 20 || result.tools.some(tool => typeof tool.name !== 'string' || typeof tool.description !== 'string' || typeof tool.reviewFingerprint !== 'string' || !/^[a-f0-9]{64}$/.test(tool.reviewFingerprint))) throw new Error('Labby returned an invalid verification tool list.')
  return result.tools
}
export async function verifyFirstUseTool(name: string, expectedUrl: string, tool: string, fingerprint: string, arguments_: Record<string, unknown> = {}) {
  const result = await verificationAction<{ verified: boolean; server: string; tool: string }>('mcp.verification.call', { name, expected_url: expectedUrl, tool, expected_fingerprint: fingerprint, arguments: arguments_, approved: true })
  if (result.verified !== true || result.server !== name || result.tool !== tool) throw new Error('The tool call did not return verified first-use evidence.')
  return result
}

function verificationAction<T>(action: string, params: object, signal?: AbortSignal) {
  return performServiceAction<T, ServiceActionError>({
    serviceLabel: 'MCP verification', url: setupActionUrl(), action, params, signal,
    createError: (message, status, code, param) => Object.assign(new Error(message), { status, code, param }),
  })
}
