import type { Gateway } from '@/lib/types/gateway'
export type GatewayBatchResult = { ok: true } | { ok: false; error: string }
export type GatewayBatchAction = 'enable' | 'disable' | 'reload'
export type GatewayBatchTarget = { id: string; name: string }
/** Skipped and failed outcomes always carry the reason; completed ones never do. */
export type GatewayBatchReport = GatewayBatchTarget & ({ outcome: 'completed'; detail?: undefined } | { outcome: 'skipped' | 'failed'; detail: string })
export type GatewayBatchCallbacks = {
  onBatchSetEnabled?: (gateway: Gateway, enabled: boolean) => Promise<GatewayBatchResult>
  onBatchReload?: (gateway: Gateway) => Promise<GatewayBatchResult>
}

export async function runGatewayBatch(action: GatewayBatchAction, targets: GatewayBatchTarget[], current: () => Gateway[], callbacks: GatewayBatchCallbacks, isCurrent: () => boolean): Promise<GatewayBatchReport[]> {
  const reports: GatewayBatchReport[] = []
  for (const target of targets) {
    if (!isCurrent()) { reports.push({ ...target, outcome: 'failed', detail: 'You signed in as someone else, so nothing was sent.' }); continue }
    const gateway = current().find(item => item.id === target.id)
    if (!gateway || gateway.name !== target.name) { reports.push({ ...target, outcome: 'skipped', detail: 'The server is gone.' }); continue }
    if (action !== 'reload' && (gateway.enabled ?? true) === (action === 'enable')) { reports.push({ ...target, outcome: 'skipped', detail: 'The server was like that already.' }); continue }
    try {
      const result = action === 'reload' ? await callbacks.onBatchReload?.(gateway) : await callbacks.onBatchSetEnabled?.(gateway, action === 'enable')
      if (!result) reports.push({ ...target, outcome: 'failed', detail: 'This is not possible right now.' })
      else if (result.ok) reports.push({ ...target, outcome: 'completed' })
      else reports.push({ ...target, outcome: 'failed', detail: result.error })
    } catch (error) { reports.push({ ...target, outcome: 'failed', detail: error instanceof Error ? error.message : 'It did not work.' }) }
  }
  return reports
}
