'use client'

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import { Check, CircleAlert, Copy, Loader2, Plus } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitButton } from '@/components/orbit/orbit-page'
import { SETTINGS_CONTROL_STYLE, SettingsCard, SettingsRow, SettingsToggle } from '@/components/settings/SettingsChrome'
import { setupApi } from '@/lib/api/setup-client'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Input } from '@/components/ui/input'
import {
  OauthRelayApiError,
  addRelay,
  checkRelay,
  listRelays,
  removeRelay,
  turnRelay,
  updateRelay,
  type RelayCheck,
  type RelayList,
  type RelayMachine,
} from '@/lib/api/oauth-relay-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { forgetKeptDraft, mayKeepText, readKeptDraft, useKeptDraft } from '@/lib/hooks/use-kept-draft'
import { getErrorMessage } from '@/lib/utils'
import { SettingsPageHead } from './settings-nav'

/** What is typed for a new relay. */
interface RelayDraft { name: string; target: string; note: string }
const DRAFT_KEY = 'settings:oauth-relay'
const EMPTY: RelayDraft = { name: '', target: '', note: '' }

/** A check of one machine: under way, done, or refused. */
type CheckState = 'checking' | RelayCheck | { error: string }

/** The same name can be set in both places. */
const keyOf = (relay: Pick<RelayMachine, 'machine_id' | 'source'>): string => `${relay.source}:${relay.machine_id}`

/** `100.99.0.1` for a stored target, which is all of it that can differ. */
const addressOf = (relay: RelayMachine): string => relay.target.slice(relay.machine_id.length + 1)

function Problem({ children }: { children: React.ReactNode }): React.ReactElement {
  return <p role="alert" className="hs-result" style={{ paddingTop: 14, overflowWrap: 'anywhere' }}><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{children}</p>
}

/** What the last check of a machine found, in the server's words. */
function CheckResult({ check }: { check: CheckState }): React.ReactElement {
  const [icon, text] = check === 'checking'
    ? [<Loader2 key="i" className="size-4 text-aurora-accent-primary motion-safe:animate-spin" />, 'Checking…']
    : 'error' in check
      ? [<CircleAlert key="i" className="size-4 text-aurora-error" />, check.error]
      : check.status === 'answering'
        ? [<Check key="i" className="size-4 text-aurora-success" />, check.message]
        : [<CircleAlert key="i" className={`size-4 ${check.status === 'not_listening' ? 'text-aurora-warn' : 'text-aurora-error'}`} />, check.message]
  return <p className="flex items-start gap-2 text-xs text-aurora-text-primary [overflow-wrap:anywhere]"><span aria-hidden="true" className="shrink-0">{icon}</span>{text}</p>
}

/** Settings › OAuth relay: the machines a sign-in callback can be passed on to. */
export function RelaySettingsPage(): React.ReactElement {
  const [machines, setMachines] = useState<Awaited<ReturnType<typeof setupApi.suggest>>>()
  const [list, setList] = useState<RelayList>()
  const [loadError, setLoadError] = useState<string>()
  const [checks, setChecks] = useState<Record<string, CheckState>>({})
  // The machine whose change is under way, and why the last one failed.
  const [changing, setChanging] = useState<string>()
  const [changeError, setChangeError] = useState<{ name: string; text: string }>()
  const [restored] = useState(() => readKeptDraft<RelayDraft>(DRAFT_KEY))
  const [draft, setDraft] = useState<RelayDraft>(restored ?? EMPTY)
  // The machine in the form, or none while a new one is typed.
  const [editing, setEditing] = useState<{ relay: RelayMachine; target: string; note: string }>()
  const kept = useMemo(() => (draft.name.trim() || draft.target.trim() || draft.note.trim()) && mayKeepText(draft.name, draft.target, draft.note) ? draft : null, [draft])
  useKeptDraft(DRAFT_KEY, kept)
  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<string>()
  const [removing, setRemoving] = useState<RelayMachine>()
  const [removeBusy, setRemoveBusy] = useState(false)
  const [removeError, setRemoveError] = useState<string>()
  const [notice, setNotice] = useState<string>()
  const targetInput = useRef<HTMLInputElement>(null)
  const listed = useRef<HTMLDivElement>(null)

  const load = useCallback(async (signal?: AbortSignal): Promise<void> => {
    try {
      const next = await listRelays(signal)
      if (signal?.aborted) return
      setList(next)
      setLoadError(undefined)
    } catch (reason) {
      if (signal?.aborted || isAbortError(reason)) return
      setLoadError(reason instanceof OauthRelayApiError && reason.status === 404
        ? 'Relays can be managed here only once this gateway asks people to sign in. If sign-in is already enabled, this page needs a newer Labby.'
        : getErrorMessage(reason, 'Could not load the relays.'))
    }
  }, [])

  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    void setupApi.suggest('oauth_relay.target', undefined, controller.signal).then(
      answer => { if (!controller.signal.aborted) setMachines(answer) },
      reason => { if (!controller.signal.aborted) setMachines({ choices: [], more: false, problem: reason.message }) },
    )
    return () => controller.abort()
  }, [load])

  const forgetCheck = (relay: RelayMachine): void => setChecks((all) => Object.fromEntries(Object.entries(all).filter(([key]) => key !== keyOf(relay))))

  /** A changed list, and what to say about it. */
  function apply(next: RelayList, said: string): void {
    setList(next)
    setLoadError(undefined)
    setNotice(next.restart_required ? `${said} This gateway uses the change once it is restarted.` : said)
  }

  async function check(relay: RelayMachine): Promise<void> {
    const key = keyOf(relay)
    setChecks((all) => ({ ...all, [key]: 'checking' }))
    let found: CheckState
    try {
      found = await checkRelay(relay)
    } catch (reason) {
      found = { error: getErrorMessage(reason, 'The check did not finish. Try again.') }
    }
    // An edit made meanwhile has let go of this check: its answer is about the old target.
    setChecks((all) => all[key] === 'checking' ? { ...all, [key]: found } : all)
  }

  async function turn(relay: RelayMachine, on: boolean): Promise<void> {
    if (changing) return
    setChanging(relay.machine_id)
    setChangeError(undefined)
    try {
      apply(await turnRelay(relay.machine_id, on), `${relay.machine_id} is ${on ? 'on' : 'off'}.`)
    } catch (reason) {
      if (!isAbortError(reason)) setChangeError({ name: relay.machine_id, text: getErrorMessage(reason, `Could not turn it ${on ? 'on' : 'off'}. Try again.`) })
    } finally {
      setChanging(undefined)
    }
  }

  async function save(): Promise<void> {
    if (saving) return
    setSaving(true)
    setSaveError(undefined)
    try {
      if (editing) {
        const { relay, target, note } = editing
        const moved = target.trim() !== addressOf(relay)
        apply(await updateRelay(relay.machine_id, { ...(moved ? { target: target.trim() } : {}), description: note.trim() }), `${relay.machine_id} is saved.`)
        if (moved) forgetCheck(relay)
        setEditing(undefined)
      } else {
        const name = draft.name.trim()
        apply(await addRelay(name, draft.target.trim(), draft.note.trim()), `${name} is added.`)
        forgetKeptDraft(DRAFT_KEY, kept)
        setDraft(EMPTY)
      }
      // What was pressed is gone; the result is in the list.
      listed.current?.focus()
    } catch (reason) {
      if (!isAbortError(reason)) setSaveError(getErrorMessage(reason, 'Could not save the relay.'))
    } finally {
      setSaving(false)
    }
  }

  async function remove(): Promise<void> {
    if (!removing || removeBusy) return
    setRemoveBusy(true)
    setRemoveError(undefined)
    try {
      apply(await removeRelay(removing.machine_id), `${removing.machine_id} is removed.`)
      forgetCheck(removing)
      if (editing?.relay.machine_id === removing.machine_id) setEditing(undefined)
      setRemoving(undefined)
      listed.current?.focus()
    } catch (reason) {
      setRemoveError(getErrorMessage(reason, 'Could not remove the relay. Try again.'))
    } finally {
      setRemoveBusy(false)
    }
  }

  async function copy(address: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(address)
      setNotice('Copied.')
    } catch {
      setNotice('Could not copy. Select the address and copy it instead.')
    }
  }

  function edit(relay: RelayMachine): void {
    flushSync(() => {
      setSaveError(undefined)
      setEditing({ relay, target: addressOf(relay), note: relay.description ?? '' })
    })
    targetInput.current?.focus()
  }

  const row = (relay: RelayMachine): React.ReactElement => {
    const { machine_id: name, source, target_url: target, callback_url: callback } = relay
    const found = checks[keyOf(relay)]
    const registered = source === 'registry'
    const problem = registered && changeError?.name === name ? changeError.text : undefined
    return (
      <SettingsRow
        key={name}
        label={<span className="[overflow-wrap:anywhere]">{name} {registered ? <OrbitBadge tone={relay.disabled ? 'neutral' : 'success'}>{relay.disabled ? 'Off' : 'On'}</OrbitBadge> : null}</span>}
        description={relay.description ? <span className="[overflow-wrap:anywhere]">{relay.description}</span> : undefined}
        meta={
          <div className="grid gap-2">
            <dl className="grid gap-1 text-xs text-aurora-text-muted sm:grid-cols-[auto_minmax(0,1fr)] sm:gap-x-3">
              {callback ? (
                <>
                  <dt>Callback address</dt>
                  <dd className="flex items-start gap-1.5">
                    <code className="hs-value">{callback}</code>
                    <button type="button" aria-label={`Copy the callback address of ${name}`} className="shrink-0 rounded-sm hover:text-aurora-text-primary focus-visible:outline-2 focus-visible:outline-aurora-accent-primary" onClick={() => void copy(callback)}><Copy aria-hidden="true" className="size-3.5" /></button>
                  </dd>
                </>
              ) : null}
              <dt>Goes to</dt>
              <dd>{target ? <code className="hs-value">{target}</code> : 'Its target is not a usable address.'}</dd>
            </dl>
            {found ? <CheckResult check={found} /> : null}
            {problem ? <p role="alert" className="flex items-start gap-2 text-xs text-aurora-text-primary [overflow-wrap:anywhere]"><CircleAlert aria-hidden="true" className="size-4 shrink-0 text-aurora-error" />{problem}</p> : null}
          </div>
        }
        control={
          <>
            {target ? <OrbitButton aria-label={`Check ${name}`} disabled={found === 'checking'} onClick={() => void check(relay)}>Check</OrbitButton> : null}
            {registered ? (
              <>
                <OrbitButton aria-label={`Edit ${name}`} disabled={saving} onClick={() => edit(relay)}>Edit</OrbitButton>
                <OrbitButton aria-label={`Remove ${name}`} onClick={() => setRemoving(relay)}>Remove</OrbitButton>
                <SettingsToggle label={`${name} is on`} checked={!relay.disabled} disabled={changing !== undefined} onChange={(on) => void turn(relay, on)} />
              </>
            ) : null}
          </>
        }
      />
    )
  }

  const registered = list?.machines.filter((relay) => relay.source === 'registry')
  const configured = list?.machines.filter((relay) => relay.source === 'config') ?? []
  const target = editing ? editing.target : draft.target
  const note = editing ? editing.note : draft.note
  const change = (next: Partial<RelayDraft>): void => {
    setSaveError(undefined)
    if (editing) setEditing({ ...editing, ...next })
    else setDraft({ ...draft, ...next })
  }
  const complete = Boolean(target.trim() && (editing || draft.name.trim()))

  return (
    <>
      <SettingsPageHead />
      <p role="status" className="sr-only">
        {notice}
        {Object.entries(checks).map(([key, found]) => typeof found === 'object' && 'message' in found ? <span key={key}>{` ${found.machine_id}: ${found.message}`}</span> : null)}
      </p>
      <div ref={listed} tabIndex={-1} className="hs-stack outline-none">
        <SettingsCard title="Public relays" action={notice ? <span aria-hidden="true" className="text-xs text-aurora-text-muted">{notice}</span> : undefined}>
          {loadError ? <Problem>{loadError}</Problem> : null}
          {!list && !loadError ? <p className="hs-card-desc" style={{ paddingBottom: 14 }}>Loading the relays…</p> : null}
          {registered?.length === 0 ? (
            <p className="hs-card-desc" style={{ paddingBottom: 14 }}>
              No relays yet. A relay finishes a sign-in for a program that runs on another machine than your browser, such as one you use over SSH. You need none for servers you sign in to here in Labby, or when the browser and the program are on the same machine.
            </p>
          ) : null}
          {registered?.map(row)}
          {list?.config_unreadable ? <Problem>This gateway could not read its config.toml, so relays set there are not listed.</Problem> : null}
        </SettingsCard>
        {configured.length ? (
          <SettingsCard title="Set in config.toml" description={<>Targets that <code>labby auth relay local</code> can pass a callback on to. Change them under <code>[oauth.machines]</code> in config.toml.</>}>
            {configured.map(row)}
          </SettingsCard>
        ) : null}
      </div>

      {list ? (
        <form onSubmit={(event) => { event.preventDefault(); if (complete) void save() }}>
          <SettingsCard title={editing ? `Edit ${editing.relay.machine_id}` : 'Add a relay'}>
            <SettingsRow label="Machine" layout="stacked"
              description={machines?.problem ?? 'Pick a machine to fill in its Tailscale IP and a suggested name.'}
              control={<Select disabled={saving || !machines?.choices?.length} value="" onValueChange={index => {
                const machine = machines?.choices[Number(index)]
                if (machine) change({ target: String(machine.value), ...(!editing && { name: machine.label.replace(/[^a-zA-Z0-9_-]/g, '-').slice(0, 64) }) })
              }}>
                <SelectTrigger aria-label="Choose relay machine" style={SETTINGS_CONTROL_STYLE}>
                  <SelectValue placeholder={!machines ? 'Looking for machines…' : machines.choices?.length ? 'Choose a machine' : 'No machines found'} />
                </SelectTrigger>
                <SelectContent>{machines?.choices?.map((machine, index) =>
                  <SelectItem key={index} value={String(index)}>{machine.label} · {machine.value}</SelectItem>
                )}</SelectContent>
              </Select>} />
            {editing ? null : (
              <SettingsRow
                layout="stacked"
                label="Name"
                htmlFor="relay-name"
                description="It becomes the end of the callback address. Letters, digits, - and _."
                control={<Input id="relay-name" style={SETTINGS_CONTROL_STYLE} value={draft.name} placeholder="devhost" maxLength={64} autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={saving} onChange={(event) => change({ name: event.target.value })} />}
              />
            )}
            <SettingsRow
              layout="stacked"
              label="Tailscale IP"
              htmlFor="relay-target"
              description="The machine the program runs on. It has to wait for its callback on port 38935."
              control={<Input ref={targetInput} id="relay-target" style={SETTINGS_CONTROL_STYLE} value={target} placeholder="100.99.0.1" autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={saving} onChange={(event) => change({ target: event.target.value })} />}
            />
            <SettingsRow
              layout="stacked"
              label="Note (optional)"
              htmlFor="relay-note"
              control={<Input id="relay-note" list="relay-notes" placeholder="Choose or write a note" style={SETTINGS_CONTROL_STYLE} value={note} maxLength={200} autoComplete="off" disabled={saving} onChange={(event) => change({ note: event.target.value })} />}
            />
            <SettingsRow
              control={
                <>
                  {editing ? <OrbitButton disabled={saving} onClick={() => { setEditing(undefined); setSaveError(undefined); listed.current?.focus() }}>Cancel</OrbitButton> : null}
                  <OrbitButton type="submit" tone="primary" disabled={saving || !complete} icon={saving ? <Loader2 className="motion-safe:animate-spin" /> : editing ? undefined : <Plus aria-hidden="true" />}>{saving ? 'Saving…' : editing ? 'Save' : 'Add relay'}</OrbitButton>
                </>
              }
            />
            {saveError ? <Problem>{saveError}</Problem> : null}
            <datalist id="relay-notes"><option value="Development machine" /><option value="SSH session" /></datalist>
          </SettingsCard>
        </form>
      ) : null}

      <ActionConfirmationDialog
        open={removing !== undefined}
        title={`Remove ${removing?.machine_id ?? 'this relay'}?`}
        description="Sign-ins that use its callback address stop working. To pause it instead, turn it off."
        confirmLabel="Remove relay"
        busy={removeBusy}
        error={removeError ? { title: 'That did not work', detail: removeError } : undefined}
        onOpenChange={(next) => { if (!next) { setRemoving(undefined); setRemoveError(undefined) } }}
        onConfirm={() => void remove()}
      />
    </>
  )
}
