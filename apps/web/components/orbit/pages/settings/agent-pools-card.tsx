import { useCallback, useEffect, useRef, useState } from 'react'
import { CircleAlert, Loader2 } from 'lucide-react'

import { OrbitButton } from '@/components/orbit/orbit-page'
import { SETTINGS_CONTROL_STYLE, SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import {
  createAgentPool,
  listAgentPools,
  removeAgentPool,
  updateAgentPool,
  type AgentAccount,
  type AgentPool,
  type AgentProvider,
} from '@/lib/api/agent-accounts-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { getErrorMessage } from '@/lib/utils'

/** A pool being made, or changed when it has an id. */
interface Draft {
  id?: string
  provider: AgentProvider
  label: string
  accounts: string[]
}

/** The caller's pools: accounts of one agent, one of which new sessions run under. */
export function AgentPoolsCard({ accounts, providerNames }: { accounts: AgentAccount[]; providerNames: Record<AgentProvider, string> }): React.ReactElement {
  const [pools, setPools] = useState<AgentPool[]>()
  const [draft, setDraft] = useState<Draft>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string>()
  // Only the newest list counts, so a slow older one never undoes a change.
  const latestLoad = useRef(0)

  const load = useCallback(async (signal?: AbortSignal): Promise<void> => {
    const turn = ++latestLoad.current
    try {
      const listed = await listAgentPools(signal)
      if (signal?.aborted || turn !== latestLoad.current) return
      setPools(listed)
    } catch (reason) {
      if (signal?.aborted || turn !== latestLoad.current || isAbortError(reason)) return
      setError(getErrorMessage(reason, 'Could not load your pools.'))
    }
  }, [])

  // Again when the accounts change, since one that was removed leaves its pool.
  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load, accounts])

  const nameOf = (id: string): string => accounts.find((account) => account.id === id)?.label ?? id
  const named = (pool: AgentPool): string => `${providerNames[pool.provider]} pool ${pool.label}`

  async function run(work: () => Promise<unknown>): Promise<void> {
    setBusy(true)
    setError(undefined)
    try {
      await work()
      setDraft(undefined)
      await load()
    } catch (reason) {
      setError(getErrorMessage(reason, 'That did not work. Try again.'))
    } finally {
      setBusy(false)
    }
  }

  function save(event: React.FormEvent): void {
    event.preventDefault()
    if (busy || !draft?.label.trim() || draft.accounts.length === 0) return
    const { id, accounts: account_ids } = draft
    const label = draft.label.trim()
    void run(() => id ? updateAgentPool(id, { label, account_ids }) : createAgentPool(label, account_ids))
  }

  const choices = draft ? accounts.filter((account) => account.provider === draft.provider) : []
  return (
    <SettingsCard title="Pools">
      <p className="hs-card-desc" style={{ paddingBottom: 14 }}>A pool groups accounts of one agent. Pick the pool instead of an account when you start a session, and it runs under the pool’s active account. Sessions that already run keep their account.</p>
      {pools?.map((pool) => (
        <SettingsRow
          key={pool.id}
          label={pool.label}
          description={`${providerNames[pool.provider]} · ${pool.accounts.length ? pool.accounts.map(nameOf).join(', ') : 'no accounts left'}`}
          control={
            <>
              {pool.active ? (
                <Select value={pool.active} disabled={busy} onValueChange={(active) => void run(() => updateAgentPool(pool.id, { active }))}>
                  <SelectTrigger aria-label={`Active account of ${named(pool)}`} className="w-[180px]" style={SETTINGS_CONTROL_STYLE}><SelectValue>{nameOf(pool.active)}</SelectValue></SelectTrigger>
                  <SelectContent>
                    {pool.accounts.map((id) => <SelectItem key={id} value={id}>{nameOf(id)}</SelectItem>)}
                  </SelectContent>
                </Select>
              ) : null}
              <OrbitButton aria-label={`Edit ${named(pool)}`} disabled={busy} onClick={() => { setError(undefined); setDraft({ id: pool.id, provider: pool.provider, label: pool.label, accounts: pool.accounts }) }}>Edit</OrbitButton>
              <OrbitButton aria-label={`Remove ${named(pool)}`} disabled={busy} onClick={() => void run(() => removeAgentPool(pool.id))}>Remove</OrbitButton>
            </>
          }
        />
      ))}
      {draft ? (
        <form aria-label={draft.id ? 'Edit pool' : 'New pool'} onSubmit={save}>
          {draft.id ? null : (
            <SettingsRow
              label="Agent"
              htmlFor="agent-pool-provider"
              control={
                <Select value={draft.provider} disabled={busy} onValueChange={(provider) => setDraft({ ...draft, provider: provider as AgentProvider, accounts: [] })}>
                  <SelectTrigger id="agent-pool-provider" className="w-[180px]" style={SETTINGS_CONTROL_STYLE}><SelectValue>{providerNames[draft.provider]}</SelectValue></SelectTrigger>
                  <SelectContent>
                    <SelectItem value="claude">{providerNames.claude}</SelectItem>
                    <SelectItem value="codex">{providerNames.codex}</SelectItem>
                  </SelectContent>
                </Select>
              }
            />
          )}
          <SettingsRow
            layout="stacked"
            label="Pool name"
            htmlFor="agent-pool-label"
            control={<Input id="agent-pool-label" style={SETTINGS_CONTROL_STYLE} value={draft.label} maxLength={64} autoComplete="off" disabled={busy} onChange={(event) => setDraft({ ...draft, label: event.target.value })} />}
          />
          <SettingsRow layout="stacked" label="Accounts" description={choices.length ? undefined : `You have no ${providerNames[draft.provider]} accounts yet.`}>
            {choices.map((account) => {
              const other = pools?.find((pool) => pool.id !== draft.id && pool.accounts.includes(account.id))
              return (
                <label key={account.id} htmlFor={`agent-pool-${account.id}`} className="flex items-center gap-2 text-sm text-aurora-text-primary">
                  <Checkbox
                    id={`agent-pool-${account.id}`}
                    checked={draft.accounts.includes(account.id)}
                    disabled={busy || other !== undefined}
                    onCheckedChange={(checked) => setDraft({ ...draft, accounts: checked === true ? [...draft.accounts, account.id] : draft.accounts.filter((id) => id !== account.id) })}
                  />
                  {account.label}{other ? ` (in ${other.label})` : ''}
                </label>
              )
            })}
          </SettingsRow>
          <SettingsRow
            control={
              <>
                <OrbitButton tone="ghost" disabled={busy} onClick={() => { setDraft(undefined); setError(undefined) }}>Cancel</OrbitButton>
                <OrbitButton type="submit" tone="primary" disabled={busy || !draft.label.trim() || draft.accounts.length === 0} icon={busy ? <Loader2 className="animate-spin" /> : undefined}>{draft.id ? 'Save pool' : 'Create pool'}</OrbitButton>
              </>
            }
          />
        </form>
      ) : pools ? (
        <SettingsRow control={<OrbitButton disabled={busy} onClick={() => { setError(undefined); setDraft({ provider: accounts[0]?.provider ?? 'claude', label: '', accounts: [] }) }}>New pool</OrbitButton>} />
      ) : null}
      {error ? <p role="alert" className="hs-result"><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{error}</p> : null}
    </SettingsCard>
  )
}
