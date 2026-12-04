'use client'

import { useEffect, useState } from 'react'
import { Bot, ChevronDown, Pause, Play, Plus } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import {
  createAgent, deleteAgent, listAgentModels, listAgents, runAgent, suspendAgent, updateAgent,
  type AgentRunResult, type AgentView, type OwnerKind,
} from '@/lib/agent-tasks/client'
import { agentOwnerChoices, listTeamNames } from '@/lib/agent-tasks/owners'
import {
  DELETE_AGENT_CONFIRM_LABEL, DELETE_AGENT_TITLE, actionRequiresConfirmation, deleteAgentDescription,
} from '@/lib/agent-tasks/confirmation'
import { useCommandCatalog } from '@/lib/hooks/use-command-catalog'
import { authorityIdentity, useBrowserSession } from '@/lib/auth/session'
import { listProjects } from '@/lib/projects/client'

type AgentChip = 'all' | 'active' | 'suspended'

function stateTone(state: string): OrbitTone {
  return state === 'active' ? 'success' : state === 'suspended' ? 'warn' : 'neutral'
}

function stateLabel(state: string) {
  return state ? state[0]!.toUpperCase() + state.slice(1) : 'Unknown'
}

/**
 * The prototype's Workspace › Definitions page: Agent definitions in a table
 * with the New agent flow. A row opens the Agent sheet to run, revise,
 * suspend or delete it.
 */
export function DefinitionsPage() {
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const [agents, setAgents] = useState<AgentView[]>([])
  const [loaded, setLoaded] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [selected, setSelected] = useState<AgentView | null>(null)
  const [creating, setCreating] = useState(false)
  const [agentId, setAgentId] = useState('')
  const [ownerSelection, setOwnerSelection] = useState('personal')
  const [instructions, setInstructions] = useState('')
  const [model, setModel] = useState('')
  const [models, setModels] = useState<string[]>([])
  const [modelError, setModelError] = useState<string | null>(null)
  const [modelsLoading, setModelsLoading] = useState(false)
  const [providerModelCount, setProviderModelCount] = useState<number | null>(null)
  const [teamNames, setTeamNames] = useState<ReadonlyMap<string, string>>(new Map())
  const [projectNames, setProjectNames] = useState<ReadonlyMap<string, string>>(new Map())
  const [mutating, setMutating] = useState(false)
  const [starterTest, setStarterTest] = useState<{ agentId: string; message: string; passed: boolean | null } | null>(null)
  const [search, setSearch] = useState('')
  const [chip, setChip] = useState<AgentChip>('all')

  const ownerChoices = agentOwnerChoices(authority, teamNames, projectNames)
  const selectedOwner = ownerChoices.find((choice) => choice.key === ownerSelection) ?? ownerChoices[0]
  const selectedOwnerKind = selectedOwner?.kind
  const selectedOwnerId = selectedOwner?.id
  const principalId = authority?.principalId
  const ownerAuthorityId = authorityIdentity(authority)

  useEffect(() => {
    if (!principalId) return
    const controller = new AbortController()
    setTeamNames(new Map())
    setProjectNames(new Map())
    void listTeamNames(controller.signal).then((names) => {
      if (!controller.signal.aborted) setTeamNames(names)
    }).catch(() => undefined)
    void listProjects(controller.signal).then((projects) => {
      if (!controller.signal.aborted) setProjectNames(new Map(projects.map((project) => [project.project_id, project.name])))
    }).catch(() => undefined)
    return () => controller.abort()
  }, [principalId, ownerAuthorityId])

  useEffect(() => {
    if (!principalId) return
    const controller = new AbortController()
    setProviderModelCount(null)
    void listAgentModels('personal', principalId, controller.signal)
      .then((available) => { if (!controller.signal.aborted) setProviderModelCount(available.length) })
      .catch(() => { if (!controller.signal.aborted) setProviderModelCount(0) })
    return () => controller.abort()
  }, [principalId, ownerAuthorityId])

  const applyAgents = (items: AgentView[]) => {
    setAgents(items)
    setLoaded(true)
    setLoadError(null)
    setSelected((current) => current ? items.find((item) => item.agent_id === current.agent_id) ?? null : null)
  }
  const refresh = async () => {
    try { applyAgents(await listAgents()) }
    catch (error) { setLoadError(errorMessage(error, 'Agent service unavailable')) }
  }
  useEffect(() => {
    const controller = new AbortController()
    void listAgents(controller.signal).then(applyAgents).catch((error) => {
      if (!controller.signal.aborted) setLoadError(errorMessage(error, 'Agent service unavailable'))
    })
    return () => controller.abort()
  }, [])

  useEffect(() => {
    if (!creating || !selectedOwnerKind || !selectedOwnerId) return
    const controller = new AbortController()
    setModelsLoading(true)
    setModelError(null)
    setModels([])
    setModel('')
    void listAgentModels(selectedOwnerKind, selectedOwnerId, controller.signal)
      .then((available) => {
        if (controller.signal.aborted) return
        setModels(available)
        setModel(available[0] ?? '')
        if (available.length === 0) setModelError('The configured Agent provider returned no models. Check its model access on the Labby server.')
      })
      .catch((error) => { if (!controller.signal.aborted) setModelError(errorMessage(error, 'Could not list Agent provider models')) })
      .finally(() => { if (!controller.signal.aborted) setModelsLoading(false) })
    return () => controller.abort()
  }, [creating, selectedOwnerKind, selectedOwnerId])

  const create = async (testRun: boolean) => {
    setMutating(true)
    setLoadError(null)
    try {
      if (!selectedOwner || !models.includes(model)) throw new Error('Choose an available Agent model and workspace.')
      const created = await createAgent({ agentId: agentId.trim(), ownerKind: selectedOwner.kind, ownerId: selectedOwner.id, instructions, model })
      setCreating(false)
      setSelected(testRun ? null : created)
      setAgentId('')
      setInstructions('')
      await refresh()
      if (testRun) {
        setStarterTest({ agentId: created.agent_id, passed: null, message: 'Running the first Agent test…' })
        try {
          const result = await runAgent(created.agent_id, 'Reply with one short sentence confirming that this Agent can respond.')
          const passed = result.status === 'completed' && Boolean(result.output?.trim())
          setStarterTest({
            agentId: created.agent_id,
            passed,
            message: passed
              ? `Agent test completed. Response: ${result.output!.slice(0, 400)}`
              : `Agent test returned ${result.status} without a usable response. Open the Agent to retry.`,
          })
        } catch (error) {
          setStarterTest({ agentId: created.agent_id, passed: false, message: errorMessage(error, 'Agent test failed. Open the Agent to retry.') })
        }
      }
    } catch (error) {
      setLoadError(errorMessage(error, 'Unable to create Agent'))
    } finally {
      setMutating(false)
    }
  }

  const openStarter = () => {
    setAgentId('starter-agent')
    setOwnerSelection('personal')
    setInstructions('You are a concise personal assistant. Follow the user’s request and state clearly when you cannot complete it.')
    setCreating(true)
  }
  const needle = search.trim().toLowerCase()
  const shown = agents.filter((agent) => (chip === 'all' || agent.state === chip) && (!needle || `${agent.agent_id} ${agent.owner_kind}:${agent.owner_id}`.toLowerCase().includes(needle)))
  const columns: OrbitColumn<AgentView>[] = [
    { id: 'agent', label: 'Agent', width: '1.4fr', render: (agent) => <OrbitCellName icon={<Bot />} tone="pink" mono>{agent.agent_id}</OrbitCellName> },
    { id: 'owner', label: 'Owner', width: '1fr', render: (agent) => <span className="orbit-muted">{agent.owner_kind}:{agent.owner_id}</span> },
    { id: 'catalog', label: 'Catalog', width: '1fr', render: (agent) => <span className="orbit-mono">{agent.catalog_generation}</span> },
    { id: 'revision', label: 'Revision', width: '.8fr', render: (agent) => `v${agent.version}` },
    { id: 'state', label: 'State', width: '.8fr', render: (agent) => <OrbitBadge tone={stateTone(agent.state)}>{stateLabel(agent.state)}</OrbitBadge> },
  ]

  return <>
    <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Definitions' }]} />
    <div className="orbit-page" data-workspace-page="definitions">
      <OrbitPageHead
        eyebrow="Workspace"
        title="Definitions"
        sub="Agents you can run on demand or on a schedule, each pinned to a provider model and a tool catalog."
        actions={<OrbitButton tone="primary" icon={<Plus />} onClick={() => setCreating(true)} disabled={ownerChoices.length === 0}>New agent</OrbitButton>}
      />
      {providerModelCount === 0 ? <OrbitBanner title="Agent provider not verified.">The provider configured on the Labby server returned no models, so runs may fail.</OrbitBanner> : null}
      {loadError ? <div role="alert" className="orbit-banner ws-alert"><span><b>Agents unavailable.</b> <span className="orbit-muted">{loadError}</span></span></div> : null}
      {starterTest ? <div role="status" className={`orbit-banner${starterTest.passed === false ? ' ws-alert' : ''}`}><span><b>{starterTest.agentId}:</b> <span className="orbit-muted">{starterTest.message}</span></span></div> : null}
      <OrbitToolbar
        search={search}
        onSearch={setSearch}
        placeholder="Filter agents"
        chips={[
          { id: 'all', label: 'All', count: agents.length },
          { id: 'active', label: 'Active', count: agents.filter((agent) => agent.state === 'active').length },
          { id: 'suspended', label: 'Suspended', count: agents.filter((agent) => agent.state === 'suspended').length },
        ]}
        active={chip}
        onChip={(id) => setChip(id as AgentChip)}
      />
      <OrbitTable
        columns={columns}
        rows={shown}
        rowKey={(agent) => agent.agent_id}
        rowLabel={(agent) => `${agent.agent_id}, ${agent.state}`}
        onOpen={setSelected}
        minWidth={680}
        empty={agents.length ? 'No Agent definitions match this filter.' : <>
          {loaded ? 'No Agent definitions yet.' : loadError ? 'Agent definitions unavailable.' : 'Loading Agent definitions…'}
          {loaded && ownerChoices.length > 0 ? <div style={{ marginTop: 12 }}><OrbitButton onClick={openStarter}>Create a starter Agent</OrbitButton></div> : null}
        </>}
      />
    </div>
    <AgentSheet agent={selected} onOpenChange={(open) => !open && setSelected(null)} onChanged={refresh} />
    <Dialog open={creating} onOpenChange={setCreating}>
      <DialogContent className="border-aurora-border-strong bg-aurora-panel-medium">
        <DialogTitle>New Agent</DialogTitle>
        <DialogDescription>Choose where this Agent belongs, select a model offered by your connected provider, and describe what it should do.</DialogDescription>
        <label className="text-xs font-semibold text-aurora-text-muted">Agent ID<input autoFocus value={agentId} onChange={(event) => setAgentId(event.target.value)} className="mt-2 h-10 w-full rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface px-3 text-sm text-aurora-text-primary" placeholder="release-reviewer" /></label>
        <SelectField label="Workspace" value={selectedOwner?.key ?? ''} onChange={setOwnerSelection}>
          {ownerChoices.map((choice) => <option key={choice.key} value={choice.key}>{choice.label}</option>)}
        </SelectField>
        {ownerChoices.length === 0 ? <p role="alert" className="text-xs text-aurora-error">This session cannot create Agents in an available workspace.</p> : null}
        <SelectField label="Agent model" value={model} onChange={setModel}>
          <option value="">{modelsLoading ? 'Checking provider models…' : 'Select a model'}</option>
          {models.map((available) => <option key={available} value={available}>{available}</option>)}
        </SelectField>
        {modelError ? <p role="alert" className="text-xs text-aurora-error">{modelError}</p> : null}
        <label className="text-xs font-semibold text-aurora-text-muted">Instructions<textarea value={instructions} onChange={(event) => setInstructions(event.target.value)} rows={7} className="mt-2 w-full resize-y rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface p-3 text-sm text-aurora-text-primary" placeholder="Describe the Agent’s role, constraints, and expected output." /></label>
        <p className="text-xs text-aurora-text-muted">The test sends one short prompt to your provider and may incur a charge. A saved definition alone does not verify Agent execution.</p>
        <div className="flex flex-wrap gap-2">
          <Button onClick={() => void create(true)} disabled={mutating || modelsLoading || !selectedOwner || !model || !agentId.trim() || !instructions.trim()}><Play />{mutating ? 'Working…' : 'Create and test Agent'}</Button>
          <Button variant="outline" onClick={() => void create(false)} disabled={mutating || modelsLoading || !selectedOwner || !model || !agentId.trim() || !instructions.trim()}>Create without test</Button>
        </div>
      </DialogContent>
    </Dialog>
  </>
}

function AgentSheet(props: { agent: AgentView | null; onOpenChange: (open: boolean) => void; onChanged: () => Promise<void> }) {
  if (!props.agent) return null
  return <AgentSheetContent agent={props.agent} onOpenChange={props.onOpenChange} onChanged={props.onChanged} />
}

function AgentSheetContent({ agent, onOpenChange, onChanged }: { agent: AgentView; onOpenChange: (open: boolean) => void; onChanged: () => Promise<void> }) {
  const [input, setInput] = useState('')
  const [revisionInstructions, setRevisionInstructions] = useState('')
  const [revisionModel, setRevisionModel] = useState('')
  const [revisionModels, setRevisionModels] = useState<string[]>([])
  const [revisionModelsError, setRevisionModelsError] = useState<string | null>(null)
  const [result, setResult] = useState<AgentRunResult | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [confirmDelete, setConfirmDelete] = useState(false)
  // The confirmation is derived from the shared action catalog's destructive
  // flag, the same metadata that drives MCP elicitation and CLI prompts.
  const { data: catalog } = useCommandCatalog()
  const deleteRequiresConfirmation = actionRequiresConfirmation(catalog, 'agents', 'agents.delete')

  useEffect(() => {
    setInput('')
    setRevisionInstructions('')
    setRevisionModel('')
    setResult(null)
    setError(null)
    setConfirmDelete(false)
  }, [agent.agent_id, agent.version])

  useEffect(() => {
    const controller = new AbortController()
    setRevisionModels([])
    setRevisionModelsError(null)
    void listAgentModels(agent.owner_kind as OwnerKind, agent.owner_id, controller.signal)
      .then((available) => { if (!controller.signal.aborted) setRevisionModels(available) })
      .catch((failure) => { if (!controller.signal.aborted) setRevisionModelsError(errorMessage(failure, 'Could not list provider models')) })
    return () => controller.abort()
  }, [agent.owner_kind, agent.owner_id])

  const run = async () => {
    setBusy(true); setError(null); setResult(null)
    try { setResult(await runAgent(agent.agent_id, input)) }
    catch (failure) { setError(errorMessage(failure, 'Agent run failed')) }
    finally { setBusy(false) }
  }
  const publishRevision = async () => {
    setBusy(true); setError(null)
    try {
      if (revisionModel && !revisionModels.includes(revisionModel)) throw new Error('Choose a model offered by the connected provider.')
      await updateAgent({ agentId: agent.agent_id, instructions: revisionInstructions || undefined, model: revisionModel || undefined })
      setRevisionInstructions(''); setRevisionModel('')
      await onChanged()
    } catch (failure) { setError(errorMessage(failure, 'Agent revision update failed')) }
    finally { setBusy(false) }
  }
  const suspend = async () => {
    setBusy(true); setError(null)
    try { await suspendAgent(agent.agent_id); await onChanged(); onOpenChange(false) }
    catch (failure) { setError(errorMessage(failure, 'Unable to suspend Agent')) }
    finally { setBusy(false) }
  }
  const remove = async () => {
    setBusy(true); setError(null)
    try { await deleteAgent(agent.agent_id); setConfirmDelete(false); onOpenChange(false); await onChanged() }
    catch (failure) { setConfirmDelete(false); setError(errorMessage(failure, 'Unable to delete Agent')) }
    finally { setBusy(false) }
  }

  return <>
    <Sheet open onOpenChange={onOpenChange}>
      <SheetContent className="!w-[min(96vw,760px)] border-aurora-border-strong bg-aurora-panel-medium p-0 sm:!max-w-[760px]">
        <SheetHeader className="border-b border-aurora-border-subtle bg-aurora-panel-strong px-6 py-5">
          <SheetTitle className="text-xl text-aurora-text-primary">{agent.agent_id}</SheetTitle>
          <SheetDescription className="text-aurora-text-muted">Run the pinned definition or publish a new immutable revision.</SheetDescription>
        </SheetHeader>
        <div className="grid grid-cols-2 border-b border-aurora-border-subtle bg-aurora-panel-low sm:grid-cols-4">
          {[
            ['Owner', agent.owner_kind + ':' + agent.owner_id],
            ['Revision', 'v' + agent.version],
            ['Runtime', 'Assistant LLM'],
            ['State', agent.state],
          ].map(([label, value]) => <div key={label} className="border-r border-aurora-border-subtle px-5 py-4 last:border-r-0"><span className="block text-[9px] font-bold uppercase tracking-[.14em] text-aurora-text-muted">{label}</span><strong className="mt-1 block truncate text-xs text-aurora-text-primary">{value}</strong></div>)}
        </div>
        <div className="space-y-5 overflow-y-auto px-6 py-5">
          {error ? <div role="alert" className="rounded-aurora-1 border border-aurora-error/30 bg-aurora-error/5 p-3 text-sm text-aurora-error">{error}</div> : null}
          <section className="space-y-3">
            <div><h3 className="text-sm font-semibold text-aurora-text-primary">Run Agent</h3><p className="text-xs text-aurora-text-muted">Input is bound to this run; the immutable Agent instructions remain pinned to revision {agent.version}.</p></div>
            <textarea value={input} onChange={(event) => setInput(event.target.value)} rows={5} className="w-full resize-y rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface p-3 text-sm text-aurora-text-primary" placeholder="Optional run input…" />
            <Button onClick={() => void run()} disabled={busy || agent.state !== 'active'}><Play />{busy ? 'Running…' : 'Run Agent'}</Button>
            {result ? <div className="rounded-aurora-1 border border-aurora-border-subtle bg-aurora-panel-low p-4"><div className="mb-2 text-xs text-aurora-text-muted">Session {result.session_id} · {result.status} · {result.output_digest}{result.output_truncated ? ' · inline output truncated' : ''}</div><pre className="max-h-72 overflow-auto whitespace-pre-wrap break-words text-sm text-aurora-text-primary">{result.output ?? 'The provider returned no materialized text output.'}</pre></div> : null}
          </section>
          <section className="space-y-3 border-t border-aurora-border-subtle pt-5">
            <div><h3 className="text-sm font-semibold text-aurora-text-primary">Publish revision</h3><p className="text-xs text-aurora-text-muted">Provide new instructions, a new model, or both. Omitted values inherit from the prior revision.</p></div>
            <SelectField label="New provider model" value={revisionModel} onChange={setRevisionModel}>
              <option value="">Keep the current model</option>
              {revisionModels.map((available) => <option key={available} value={available}>{available}</option>)}
            </SelectField>
            {revisionModelsError ? <p role="alert" className="text-xs text-aurora-error">{revisionModelsError}</p> : null}
            <textarea value={revisionInstructions} onChange={(event) => setRevisionInstructions(event.target.value)} rows={5} className="w-full resize-y rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface p-3 text-sm text-aurora-text-primary" placeholder="New instructions (optional)" />
            <Button variant="outline" onClick={() => void publishRevision()} disabled={busy || (!revisionInstructions.trim() && !revisionModel.trim())}>Publish new revision</Button>
          </section>
          <section className="flex flex-wrap gap-2 border-t border-aurora-border-subtle pt-5">
            {agent.state === 'active' ? <Button variant="outline" onClick={() => void suspend()} disabled={busy}><Pause />Suspend</Button> : null}
            <Button variant="outline" onClick={() => { if (deleteRequiresConfirmation) setConfirmDelete(true); else void remove() }} disabled={busy}>Delete Agent</Button>
          </section>
        </div>
      </SheetContent>
    </Sheet>
    <ActionConfirmationDialog
      open={confirmDelete}
      title={DELETE_AGENT_TITLE}
      description={deleteAgentDescription(agent.agent_id)}
      confirmLabel={DELETE_AGENT_CONFIRM_LABEL}
      busy={busy}
      onOpenChange={setConfirmDelete}
      onConfirm={() => void remove()}
    />
  </>
}

function SelectField({ label, value, onChange, children }: { label: string; value: string; onChange: (value: string) => void; children: React.ReactNode }) {
  return <label className="text-xs text-aurora-text-muted">{label}<span className="relative mt-2 block"><select value={value} onChange={(event) => onChange(event.target.value)} className="h-10 w-full appearance-none rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface pl-3 pr-10 text-sm text-aurora-text-primary">{children}</select><ChevronDown className="pointer-events-none absolute right-3 top-1/2 size-4 -translate-y-1/2 text-aurora-text-muted" /></span></label>
}

function errorMessage(error: unknown, fallback: string) {
  return error instanceof Error && error.message ? error.message : fallback
}
