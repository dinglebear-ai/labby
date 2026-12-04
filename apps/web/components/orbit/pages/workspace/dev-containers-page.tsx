'use client'

import { useCallback, useEffect, useState } from 'react'
import { Container, MoreHorizontal, Plus, RefreshCw } from 'lucide-react'
import { AppHeader } from '@/components/app-header'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitButton, OrbitCard, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { isAbortError } from '@/lib/api/service-action-client'
import { authorityIdentity, useBrowserSession } from '@/lib/auth/session'
import * as api from '@/lib/dev-containers/client'
import type { DevContainer } from '@/lib/dev-containers/client'

type ContainerChip = 'all' | 'running' | 'pending'

function observedTone(state: string): OrbitTone {
  return state === 'running' ? 'success' : state === 'stopped' ? 'neutral' : 'warn'
}

function stateLabel(state: string) {
  return state ? state[0]!.toUpperCase() + state.slice(1) : 'Unknown'
}

/**
 * The prototype's Workspace › Dev containers table. Template and uptime are
 * not reported by the Dev Containers service, so the table shows the owner and
 * the desired state next to the observed status instead.
 */
export function DevContainersPage() {
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const workspaceIdentity = authorityIdentity(authority)
  const capabilities = new Set(authority?.capabilities ?? [])
  const [instances, setInstances] = useState<DevContainer[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string>()
  const [creating, setCreating] = useState(false)
  const [instanceId, setInstanceId] = useState('')
  const [templateId, setTemplateId] = useState('')
  const [busy, setBusy] = useState<string>()
  const [destroyTarget, setDestroyTarget] = useState<DevContainer>()
  const [search, setSearch] = useState('')
  const [chip, setChip] = useState<ContainerChip>('all')
  const load = useCallback(async (signal?: AbortSignal) => {
    setLoading(true); setError(undefined); setInstances([])
    try { setInstances(await api.listDevContainers(signal)) }
    catch (reason) { if (!isAbortError(reason)) setError(reason instanceof Error ? reason.message : 'Dev Containers are unavailable.') }
    finally { if (!signal?.aborted) setLoading(false) }
  }, [])
  useEffect(() => { const controller = new AbortController(); void load(controller.signal); return () => controller.abort() }, [load, workspaceIdentity])
  const operate = async (item: DevContainer, operation: 'start' | 'stop' | 'destroy' | 'reconcile') => {
    setBusy(item.instance_id); setError(undefined)
    try { await api.operateDevContainer(item.instance_id, operation); setDestroyTarget(undefined); await load() }
    catch (reason) { if (!isAbortError(reason)) setError(reason instanceof Error ? reason.message : 'The operation failed.') }
    finally { setBusy(undefined) }
  }
  const create = async () => {
    if (!instanceId.trim() || !templateId.trim()) return
    setBusy('create'); setError(undefined)
    try { await api.createDevContainer(instanceId.trim(), templateId.trim()); setInstanceId(''); setTemplateId(''); setCreating(false); await load() }
    catch (reason) { if (!isAbortError(reason)) setError(reason instanceof Error ? reason.message : 'Container creation failed.') }
    finally { setBusy(undefined) }
  }
  const reconcileAll = async (items: DevContainer[]) => {
    setBusy('reconcile-all'); setError(undefined)
    try { for (const item of items) await api.operateDevContainer(item.instance_id, 'reconcile'); await load() }
    catch (reason) { if (!isAbortError(reason)) setError(reason instanceof Error ? reason.message : 'Reconcile failed.') }
    finally { setBusy(undefined) }
  }
  const count = (state: string) => instances.filter(item => item.observed_state === state).length
  const needle = search.trim().toLowerCase()
  const shown = instances.filter(item => (chip === 'all' || item.observed_state === chip) && (!needle || `${item.instance_id} ${item.owner_kind} ${item.owner_id}`.toLowerCase().includes(needle)))
  const canOperate = capabilities.has('scope.operate')
  const canDelete = capabilities.has('scope.delete')
  const canCreate = capabilities.has('scope.create')

  const columns: OrbitColumn<DevContainer>[] = [
    { id: 'container', label: 'Container', width: '1.4fr', render: item => <OrbitCellName icon={<Container />} mono>{item.instance_id}</OrbitCellName> },
    { id: 'owner', label: 'Owner', width: '1fr', render: item => <span className="orbit-muted">{item.owner_kind} · {item.owner_id}</span> },
    { id: 'status', label: 'Status', width: '1fr', render: item => <OrbitBadge tone={observedTone(item.observed_state)} pulse={item.observed_state === 'pending'}>{stateLabel(item.observed_state)}</OrbitBadge> },
    { id: 'desired', label: 'Desired', width: '.8fr', render: item => <span className="orbit-muted">{item.desired_state}</span> },
  ]

  return <>
    <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Dev Containers' }]} />
    <div className="orbit-page" data-workspace-page="dev-containers">
    <OrbitPageHead
      eyebrow="Workspace"
      title="Dev containers"
      sub="Incus sandboxes agents build and test in, from approved templates. Desired versus observed state."
      actions={<>
        <span title={canOperate ? 'Reconcile every listed container' : 'This workspace does not grant container operations'}><OrbitButton icon={<RefreshCw />} onClick={() => void reconcileAll(shown)} disabled={!canOperate || loading || Boolean(busy) || shown.length === 0}>Reconcile</OrbitButton></span>
        <span title={canCreate ? undefined : 'This workspace does not grant container creation'}><OrbitButton tone="primary" icon={<Plus />} disabled={!canCreate} onClick={() => setCreating(true)}>Create</OrbitButton></span>
      </>}
    />
    {error ? <div role="alert" className="orbit-banner ws-alert"><span><b>Dev Containers request failed.</b> <span className="orbit-muted">{error}</span></span></div> : null}
    <OrbitToolbar
      search={search}
      onSearch={setSearch}
      placeholder="Filter containers"
      chips={[
        { id: 'all', label: 'All', count: instances.length },
        { id: 'running', label: 'Running', count: count('running') },
        { id: 'pending', label: 'Pending', count: count('pending') },
      ]}
      active={chip}
      onChip={id => setChip(id as ContainerChip)}
    />
    {loading ? <OrbitCard><p role="status" className="orbit-empty">Loading container inventory…</p></OrbitCard>
      : !instances.length ? <OrbitCard><div className="orbit-empty"><b style={{ color: 'var(--aurora-text-primary)' }}>{error ? 'Container inventory unavailable.' : 'No containers in this workspace.'}</b><br />Create a container from an approved template to get started.</div></OrbitCard>
      : <OrbitTable
        columns={columns}
        rows={shown}
        rowKey={item => item.instance_id}
        rowLabel={item => `${item.instance_id}, ${item.observed_state}`}
        minWidth={640}
        trailing={item => {
          const running = item.observed_state === 'running'
          const itemBusy = busy === item.instance_id
          if (!canOperate && !canDelete) return null
          return <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${item.instance_id}`} disabled={itemBusy}><MoreHorizontal size={16} aria-hidden="true" /></button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {canOperate ? <>
                <DropdownMenuItem aria-label={`${running ? 'Stop' : 'Start'} ${item.instance_id}`} onClick={() => void operate(item, running ? 'stop' : 'start')}>{running ? 'Stop' : 'Start'}</DropdownMenuItem>
                <DropdownMenuItem aria-label={`Reconcile ${item.instance_id}`} onClick={() => void operate(item, 'reconcile')}>Reconcile</DropdownMenuItem>
              </> : null}
              {canDelete ? <>
                {canOperate ? <DropdownMenuSeparator /> : null}
                <DropdownMenuItem variant="destructive" aria-label={`Destroy ${item.instance_id}`} onClick={() => setDestroyTarget(item)}>Destroy</DropdownMenuItem>
              </> : null}
            </DropdownMenuContent>
          </DropdownMenu>
        }}
      />}
    </div>
    <Dialog open={creating} onOpenChange={setCreating}><DialogContent><DialogHeader><DialogTitle>New Container</DialogTitle><DialogDescription>Create from an administrator-approved template. Template discovery is not available on this server; enter its exact identifier.</DialogDescription></DialogHeader><label className="text-xs text-aurora-text-muted">Container ID<Input className="mt-1.5" value={instanceId} onChange={event => setInstanceId(event.target.value)} /></label><label className="text-xs text-aurora-text-muted">Approved template ID<Input className="mt-1.5" value={templateId} onChange={event => setTemplateId(event.target.value)} /></label>{error ? <p role="alert" className="text-xs text-aurora-error">{error}</p> : null}<Button onClick={() => void create()} disabled={busy === 'create' || !instanceId.trim() || !templateId.trim()}>Create container</Button></DialogContent></Dialog>
    <ActionConfirmationDialog open={Boolean(destroyTarget)} onOpenChange={open => { if (!open) setDestroyTarget(undefined) }} title="Destroy this container?" description={`This permanently destroys ${destroyTarget?.instance_id ?? 'the selected container'} and cannot be undone.`} confirmLabel="Destroy container" busy={busy === destroyTarget?.instance_id} onConfirm={() => destroyTarget ? void operate(destroyTarget, 'destroy') : undefined} />
  </>
}
