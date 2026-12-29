import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { CircleAlert, Loader2 } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitButton } from '@/components/orbit/orbit-page'
import { SETTINGS_CONTROL_STYLE, SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import {
  createAgentPool,
  listAgentPools,
  removeAgentPool,
  updateAgentPool,
  type AgentAccount,
  type AgentPool,
  type AgentProvider,
} from '@/lib/api/agent-accounts-client'
import { shareWithMachines } from '@/lib/api/agent-relay-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { forgetKeptDraft, mayKeepText, readKeptDraft, useKeptDraft } from '@/lib/hooks/use-kept-draft'
import { getErrorMessage } from '@/lib/utils'

/** A pool being made, or changed when it is `of` one. */
interface Draft {
  of?: AgentPool
  provider: AgentProvider
  label: string
  accounts: string[]
  switchAtLimit: boolean
}

const DRAFT_KEY = 'settings:agent-pool'

/** Whether the form holds more than what it opened with. */
function isTyped({ of, label, accounts, switchAtLimit }: Draft): boolean {
  if (!of) return label.trim() !== '' || accounts.length > 0
  return label !== of.label || accounts.join() !== of.accounts.join() || switchAtLimit !== of.switch_at_limit
}

/** The button that opens the form for a new pool, or for the pool `id`. */
const openerId = (id = 'new'): string => `agent-pool-open-${id}`

/** The caller's pools: accounts of one agent, one of which new sessions run under. */
export function AgentPoolsCard({ accounts, providerNames, reloadAccounts }: {
  accounts: AgentAccount[]
  providerNames: Record<AgentProvider, string>
  reloadAccounts: () => Promise<void>
}): React.ReactElement | null {
  const [pools, setPools] = useState<AgentPool[]>()
  const [restored] = useState(() => readKeptDraft<Draft>(DRAFT_KEY))
  const [draft, setDraft] = useState(restored)
  const kept = useMemo(() => draft && isTyped(draft) && mayKeepText(draft.label) ? draft : null, [draft])
  useKeptDraft(DRAFT_KEY, kept)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string>()
  const [removing, setRemoving] = useState<AgentPool>()
  const [loadError, setLoadError] = useState<string>()
  // Only the newest list counts, so a slow older one never undoes a change.
  const latestLoad = useRef(0)
  // What opened the form, to give the focus back to.
  const opener = useRef<string>(null)

  const load = useCallback(async (signal?: AbortSignal): Promise<void> => {
    const turn = ++latestLoad.current
    try {
      const listed = await listAgentPools(signal)
      if (signal?.aborted || turn !== latestLoad.current) return
      setPools(listed)
      setLoadError(undefined)
    } catch (reason) {
      if (signal?.aborted || turn !== latestLoad.current || isAbortError(reason)) return
      setLoadError(getErrorMessage(reason, 'Could not load your pools.'))
    }
  }, [])

  // Again when the accounts change, since one that was removed leaves its pool.
  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load, accounts])

  useEffect(() => {
    if (draft || busy || !opener.current) return
    // Not when the person has gone on to something else meanwhile.
    if (document.activeElement === document.body) document.getElementById(opener.current)?.focus()
    opener.current = null
  }, [draft, busy])

  const nameOf = (id: string): string => accounts.find((account) => account.id === id)?.label ?? 'an account not in this list'
  const named = (pool: AgentPool): string => `${providerNames[pool.provider]} pool ${pool.label}`

  async function run(work: () => Promise<unknown>): Promise<void> {
    setBusy(true)
    setError(undefined)
    try {
      await work()
    } catch (reason) {
      setError(getErrorMessage(reason, 'That did not work. Try again.'))
    }
    // After a failure too, which can come from a change made elsewhere. The
    // accounts first: a pool can hold one that this page does not know yet.
    await reloadAccounts()
    await load()
    setBusy(false)
  }

  function open(next: Draft): void {
    opener.current = openerId(next.of?.id)
    setError(undefined)
    setDraft(next)
  }

  const choices = draft ? accounts.filter((account) => account.provider === draft.provider) : []
  // One that was removed while the form is open is no longer there to untick.
  const chosen = draft?.accounts.filter((id) => choices.some((account) => account.id === id)) ?? []
  // A pool whose accounts are all gone can still get another name.
  const incomplete = !draft?.label.trim() || (chosen.length === 0 && draft.of?.accounts.length !== 0)

  function save(event: React.FormEvent): void {
    event.preventDefault()
    const label = draft?.label.trim()
    if (busy || !draft || !label || incomplete) return
    const { of, switchAtLimit } = draft
    // Sent only when changed here, so a rename undoes no change made elsewhere.
    const changed = chosen.join() !== of?.accounts.join()
    void run(async () => {
      await (of ? updateAgentPool(of.id, { label, ...(changed ? { account_ids: chosen } : {}), ...(switchAtLimit !== of.switch_at_limit ? { switch_at_limit: switchAtLimit } : {}) }) : createAgentPool(label, chosen))
      forgetKeptDraft(DRAFT_KEY, kept)
      setDraft(undefined)
    })
  }

  async function remove(pool: AgentPool): Promise<void> {
    await removeAgentPool(pool.id)
    if (draft?.of?.id === pool.id) setDraft(undefined)
  }

  if (accounts.length === 0 && pools?.length === 0 && !loadError) return null

  return (
    <SettingsCard title="Pools">
      <p className="hs-card-desc" style={{ paddingBottom: 14 }}>A pool groups accounts of one agent. Pick the pool instead of an account when you start a session, and it runs under the pool’s active account. Sessions that already run keep their account. A pool can also move a chat to its next account when one reaches its limit: edit the pool to turn that on.</p>
      {!pools && !loadError ? <p role="status" className="hs-card-desc">Loading your pools…</p> : null}
      {pools?.map((pool) => (
        <SettingsRow
          key={pool.id}
          label={pool.label}
          description={`${providerNames[pool.provider]} · ${pool.accounts.length ? pool.accounts.map(nameOf).join(', ') : 'no accounts left'}${pool.switch_at_limit ? ' · moves chats at a limit' : ''}${pool.accounts.length && !pool.active ? ' · pick an account; until then no new session starts with this pool' : ''}${pool.shared ? ' · shared with your machines' : ''}${pool.borrowed_from ? ` · borrowed from ${pool.borrowed_from}` : ''}`}
          control={pool.borrowed_from ? undefined : (
            <>
              {pool.accounts.length ? (
                <Select value={pool.active ?? ''} disabled={busy} onValueChange={(active) => void run(() => updateAgentPool(pool.id, { active }))}>
                  <SelectTrigger aria-label={`Active account of ${named(pool)}`} className="w-[180px]" style={SETTINGS_CONTROL_STYLE}><SelectValue placeholder="Pick one">{pool.active ? nameOf(pool.active) : null}</SelectValue></SelectTrigger>
                  <SelectContent>
                    {pool.accounts.map((id) => <SelectItem key={id} value={id}>{nameOf(id)}</SelectItem>)}
                  </SelectContent>
                </Select>
              ) : null}
              <OrbitButton id={openerId(pool.id)} aria-label={`Edit ${named(pool)}`} disabled={busy || draft !== undefined} onClick={() => open({ of: pool, provider: pool.provider, label: pool.label, accounts: pool.accounts, switchAtLimit: pool.switch_at_limit })}>Edit</OrbitButton>
              <OrbitButton aria-label={pool.shared ? `Stop sharing ${named(pool)}` : `Share ${named(pool)} with your machines`} disabled={busy} onClick={() => void run(() => shareWithMachines(pool.id, !pool.shared))}>{pool.shared ? 'Stop sharing' : 'Share'}</OrbitButton>
              <OrbitButton aria-label={`Remove ${named(pool)}`} disabled={busy} onClick={() => setRemoving(pool)}>Remove</OrbitButton>
            </>
          )}
        />
      ))}
      {draft ? (
        <form aria-label={draft.of ? 'Edit pool' : 'New pool'} onSubmit={save}>
          {draft.of ? <SettingsRow label={`Edit ${named(draft.of)}`} /> : (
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
            control={<><Input list="agent-pool-label-choices" id="agent-pool-label" autoFocus={draft !== restored} style={SETTINGS_CONTROL_STYLE} value={draft.label} maxLength={64} autoComplete="off" disabled={busy} onChange={(event) => setDraft({ ...draft, label: event.target.value })} /><datalist id="agent-pool-label-choices"><option value={providerNames[draft.provider]} /><option value="Work" /><option value="Personal" /></datalist></>}
          />
          <SettingsRow layout="stacked" label="Accounts" description={choices.length ? `Chats move on in the order you tick the accounts.${draft.of ? '' : ' The first one is the active one at the start.'}` : `You have no ${providerNames[draft.provider]} accounts yet.`}>
            <div role="group" aria-label="Accounts in the pool">
              {choices.map((account) => {
                const other = pools?.find((pool) => pool.id !== draft.of?.id && pool.accounts.includes(account.id))
                return (
                  <label key={account.id} htmlFor={`agent-pool-${account.id}`} className="flex items-center gap-2 text-sm text-aurora-text-primary">
                    <Checkbox
                      id={`agent-pool-${account.id}`}
                      checked={chosen.includes(account.id)}
                      disabled={busy || other !== undefined}
                      onCheckedChange={(checked) => setDraft({ ...draft, accounts: checked === true ? [...chosen, account.id] : chosen.filter((id) => id !== account.id) })}
                    />
                    {account.label}{other ? ` (in ${other.label})` : ''}
                  </label>
                )
              })}
            </div>
          </SettingsRow>
          {draft.of ? (
            <SettingsRow
              label="Move chats at a limit"
              htmlFor="agent-pool-switch"
              description="A chat whose account reaches its limit goes on under another account of the pool that has some left, and says so. New sessions use that account too. Chats never move to the machine’s own login."
              control={<Switch id="agent-pool-switch" checked={draft.switchAtLimit} disabled={busy} onCheckedChange={(switchAtLimit) => setDraft({ ...draft, switchAtLimit })} />}
            />
          ) : null}
          <SettingsRow
            control={
              <>
                <OrbitButton tone="ghost" disabled={busy} onClick={() => { setDraft(undefined); setError(undefined) }}>Cancel</OrbitButton>
                <OrbitButton type="submit" tone="primary" disabled={busy || incomplete} icon={busy ? <Loader2 className="animate-spin" /> : undefined}>{draft.of ? 'Save pool' : 'Create pool'}</OrbitButton>
              </>
            }
          />
        </form>
      ) : pools && accounts.length ? (
        <SettingsRow control={<OrbitButton id={openerId()} disabled={busy} onClick={() => open({ provider: accounts[0].provider, label: '', accounts: [], switchAtLimit: false })}>New pool</OrbitButton>} />
      ) : null}
      {[loadError, error].map((text, index) => text ? <p key={index} role="alert" className="hs-result"><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{text}</p> : null)}
      <ActionConfirmationDialog
        open={removing !== undefined}
        title={`Remove ${removing ? named(removing) : 'this pool'}?`}
        description="Its accounts stay, and running sessions keep theirs. The pool’s name, order and settings are gone."
        confirmLabel="Remove pool"
        busy={busy}
        onOpenChange={(open) => { if (!open) setRemoving(undefined) }}
        onConfirm={() => { if (removing) void run(() => remove(removing)).finally(() => setRemoving(undefined)) }}
      />
    </SettingsCard>
  )
}
