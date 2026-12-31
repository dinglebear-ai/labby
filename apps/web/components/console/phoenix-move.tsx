'use client'

import { useCallback, useEffect, useRef, useState, type RefObject } from 'react'
import Link from 'next/link'
import * as ToggleGroup from '@radix-ui/react-toggle-group'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Progress } from '@/components/ui/progress'
import type { PhoenixHost } from '@/lib/api/phoenix-agent-host'
import { accountChoices, accountToPick, forgetAgentSessionMove, listMoveMachines, moveAgentSession, type AccountToPick, type AgentSessionMove, type WantedMove } from '@/lib/api/agent-moves-client'
import { getErrorMessage } from '@/lib/utils'

const POLL_MS = 1_000
// Another tab or program can move a chat too.
const IDLE_POLL_MS = 30_000

/** A move that this page has to show: it goes on, or waits for the person. */
const isOpen = (move: AgentSessionMove): boolean => move.state === 'moving' || move.state === 'unfinished'

/** The other machine of a move. */
const placeOf = ({ to, from }: { to?: string; from?: string }): string => to ?? from ?? ''

const megabytes = (bytes: number): string => `${(bytes / 1_048_576).toFixed(1)} MB`

function stepText(move: AgentSessionMove): string {
  if (move.step === 'stopping') return 'Stopping the agent…'
  if (move.step === 'finishing') return `Starting it on ${move.to ?? 'this machine'}…`
  return `Copying ${megabytes(move.copied_bytes)} of ${megabytes(move.total_bytes)}…`
}

/** Why a try did not work, on which other machine, and the account that it needs there. */
interface Refused { where: string; problem: string; need?: AccountToPick }

export interface PhoenixMoves {
  /** Under way or waiting to be finished. */
  open: AgentSessionMove[]
  /** What became of the last try that did not work, by session. */
  refused: Record<string, Refused | undefined>
  busy: (session: string) => boolean
  forget: (session: string) => void
  move: (wanted: WantedMove) => void
}

/** The caller's moves, kept up to date while `active`. `onMoved` hears of each session that moved, whoever asked for it. */
export function usePhoenixMoves(host: PhoenixHost, active: boolean, identity: string, onMoved: (move: { session: string; to?: string; from?: string }) => void): PhoenixMoves {
  // Another person's moves do not carry over.
  const nothing: { identity: string; moves: AgentSessionMove[]; refused: PhoenixMoves['refused']; asked: string[] } = { identity, moves: [], refused: {}, asked: [] }
  const [known, setKnown] = useState(nothing)
  const current = known.identity === identity ? known : nothing
  const moved = useRef(onMoved)
  const person = useRef(identity)
  // Tries whose end the person knows, and sessions whose move this page waits for itself.
  const over = useRef<{ identity: string; ids?: Set<string>; own: Set<string> }>({ identity, own: new Set() })
  useEffect(() => { moved.current = onMoved; person.current = identity })

  const change = useCallback((next: (before: typeof known) => Partial<typeof known>) => {
    if (person.current !== identity) return
    setKnown((before) => {
      const own = before.identity === identity ? before : { identity, moves: [], refused: {}, asked: [] }
      return { ...own, ...next(own) }
    })
  }, [identity])
  const load = useCallback(async (signal?: AbortSignal) => {
    // Only shows progress: a move that fails says so itself.
    const moves = await host.moves(signal).catch(() => undefined)
    if (!moves || signal?.aborted || person.current !== identity) return
    if (over.current.identity !== identity) over.current = { identity, own: new Set() }
    const { ids, own } = over.current
    const ended = moves.filter((move) => !isOpen(move))
    const news = ids ? ended.filter((move) => !ids.has(move.id) && !own.has(move.session)) : []
    over.current.ids = new Set(ended.map((move) => move.id))
    change((before) => ({ moves, refused: { ...before.refused, ...Object.fromEntries(news.filter((move) => move.error).map((move) => [move.session, { where: placeOf(move), problem: move.error!.message, need: accountChoices(move.error) }])) } }))
    for (const move of news) if (move.state === 'done') moved.current(move)
  }, [change, host, identity])

  const going = current.asked.length > 0 || current.moves.some((move) => move.state === 'moving')
  useEffect(() => {
    if (!active) return
    const controller = new AbortController()
    let timer: ReturnType<typeof setTimeout> | undefined
    const poll = async () => {
      await load(controller.signal)
      if (!controller.signal.aborted) timer = setTimeout(() => void poll(), going ? POLL_MS : IDLE_POLL_MS)
    }
    void poll()
    return () => { controller.abort(); clearTimeout(timer) }
  }, [active, going, load])

  const move: PhoenixMoves['move'] = (wanted) => {
    if (current.asked.includes(wanted.session)) return
    over.current.own.add(wanted.session)
    change((before) => ({ asked: [...before.asked, wanted.session], refused: { ...before.refused, [wanted.session]: undefined } }))
    moveAgentSession(wanted).then(
      () => { if (person.current === identity) moved.current(wanted) },
      (reason: unknown) => change((before) => ({ refused: { ...before.refused, [wanted.session]: { where: placeOf(wanted), problem: getErrorMessage(reason, 'The chat could not be moved.'), need: accountToPick(reason) } } })),
    ).then(() => load()).finally(() => { over.current.own.delete(wanted.session); change((before) => ({ asked: before.asked.filter((session) => session !== wanted.session) })) })
  }
  const forget = (session: string) => { void forgetAgentSessionMove(session).then((moves) => change(() => ({ moves })), (reason: unknown) => change((before) => ({ refused: { ...before.refused, [session]: { where: '', problem: getErrorMessage(reason, 'The move could not be taken off the list.') } } }))) }
  return { open: current.moves.filter(isOpen), refused: current.refused, busy: (session) => current.asked.includes(session), forget, move }
}

/** The accounts on the other machine that the chats of one agent can go on with. `picked` is by agent. */
function AccountPicker({ need, picked, disabled, onPick }: { need: AccountToPick; picked: Record<string, string>; disabled: boolean; onPick: (accounts: Record<string, string>) => void }) {
  return <ToggleGroup.Root type="single" role="radiogroup" aria-label="Account there" value={picked[need.provider] ?? ''} disabled={disabled} onValueChange={(value) => { if (value) onPick({ ...picked, [need.provider]: value }) }} className="phoenix-choice-chips">
    {need.choices.map(({ id, label, about }) => <ToggleGroup.Item key={id} value={id}>{label}{about ? <span className="phoenix-meta"> ({about})</span> : null}</ToggleGroup.Item>)}
  </ToggleGroup.Root>
}

function OpenMove({ move, moves }: { move: AgentSessionMove; moves: PhoenixMoves }) {
  const [accounts, setAccounts] = useState<Record<string, string>>({})
  const name = move.title || 'Untitled chat'
  const where = move.to ? `to ${move.to}` : `from ${move.from}`
  if (move.state === 'moving') return <section aria-label={`Moving ${name}`} className="grid gap-1.5 text-xs">
    <strong className="truncate">{name} {where}</strong>
    <Progress aria-label={`Moving ${name}`} value={move.step === 'finishing' ? 100 : move.total_bytes ? Math.round((move.copied_bytes / move.total_bytes) * 100) : 0} />
    <p role="status" className="phoenix-meta">{stepText(move)}</p>
  </section>
  const problem = moves.refused[move.session]?.problem || move.error?.message
  // The account it came for can be gone. It can also be back, so nobody has to pick another one.
  const need = accountChoices(move.error)
  return <section aria-label={`Unfinished move of ${name}`} className="grid gap-1.5 text-xs">
    <strong className="truncate">{name} {where} is not finished</strong>
    <p className="phoenix-meta">The chat was given up on one machine, and the other did not say that it has it. Its history is kept. Finish the move once the other machine is reachable.</p>
    {problem ? <p role="alert" className="phoenix-agent-error">{problem}</p> : null}
    {need ? <AccountPicker need={need} picked={accounts} disabled={moves.busy(move.session)} onPick={setAccounts} /> : null}
    <Button data-visible-label type="button" size="sm" disabled={moves.busy(move.session)} onClick={() => moves.move({ session: move.session, ...(move.to ? { to: move.to } : { from: move.from }), ...(Object.keys(accounts).length ? { accounts } : {}) })}>Finish the move</Button>
    <Button data-visible-label type="button" size="sm" variant="ghost" disabled={moves.busy(move.session)} onClick={() => moves.forget(move.session)}>Take it off this list</Button>
  </section>
}

/** Under Phoenix's header: moves that are not over, and moving the chat `session`. */
export function PhoenixMoveMenu({ menuRef, session, title, working, from = '', moves }: { menuRef?: RefObject<HTMLElement | null>; session?: string; title: string; /** Its agent has something to do. */ working: boolean; /** The linked machine the chat is on. From there it can only come to this one, which has the link. */ from?: string; moves: PhoenixMoves }) {
  const [machines, setMachines] = useState<string[]>()
  const [machinesError, setMachinesError] = useState<string>()
  const [machine, setMachine] = useState('')
  const [folder, setFolder] = useState('')
  // By agent. They are of one machine, so another one starts without.
  const [accounts, setAccounts] = useState<Record<string, string>>({})

  useEffect(() => {
    if (from) return
    const controller = new AbortController()
    listMoveMachines(controller.signal).then(
      (names) => {
        if (controller.signal.aborted) return
        setMachines(names)
        if (names.length === 1) setMachine(names[0])
      },
      (reason: unknown) => { if (!controller.signal.aborted) setMachinesError(getErrorMessage(reason, 'Could not load your machines.')) },
    )
    return () => controller.abort()
  }, [from])

  const wanted = from ? { from } : machine ? { to: machine } : undefined
  const offered = session && !moves.open.some((move) => move.session === session)
  const busy = session ? moves.busy(session) : false
  // It says nothing of another machine than the one it was about.
  const refused = session ? moves.refused[session] : undefined
  const place = from || machine
  const problem = !place || !refused?.where || refused.where === place ? refused?.problem : undefined
  const need = place && refused?.where === place ? refused.need : undefined
  const unpicked = need !== undefined && !need.choices.some((choice) => choice.id === accounts[need.provider])
  return <section ref={menuRef} aria-label="Move chat" className="phoenix-menu grid gap-4 p-3">
    {moves.open.map((move) => <OpenMove key={move.session} move={move} moves={moves} />)}
    {offered ? <form className="grid gap-3 text-xs" onSubmit={(event) => { event.preventDefault(); if (wanted && !busy && !working && !unpicked) { moves.move({ session, ...wanted, ...(folder.trim() ? { working_directory: folder.trim() } : {}), ...(Object.keys(accounts).length ? { accounts } : {}) }) } }}>
      <h3 className="text-[10px] font-bold uppercase tracking-[.14em] text-aurora-text-muted">Move this chat</h3>
      {machinesError ? <p role="alert" className="phoenix-agent-error">{machinesError}</p>
        : !machines && !from ? <p role="status" className="phoenix-meta">Looking for your machines…</p>
          : machines?.length === 0 ? <p className="phoenix-meta">There is no other machine yet. <Link href="/settings/devices/" className="font-semibold text-aurora-accent-strong hover:underline">Add a device</Link>, or link another Labby as a server.</p>
            : <>
              {machines ? <ToggleGroup.Root type="single" role="radiogroup" aria-label="Machine" value={machine} disabled={busy} onValueChange={(value) => { if (value && value !== machine) { setMachine(value); setAccounts({}) } }} className="phoenix-choice-chips">
                {machines.map((name) => <ToggleGroup.Item key={name} value={name}>{name}</ToggleGroup.Item>)}
              </ToggleGroup.Root> : null}
              <label className="flex flex-col gap-1"><span className="text-aurora-text-muted">Folder there</span><Input aria-label="Folder there" placeholder="Same folder as here" autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={busy} value={folder} onChange={(event) => setFolder(event.target.value)} /></label>
              <p className="phoenix-meta">“{title}” stops here and goes on there, with its whole history and the session’s other chats. Project files are not copied, so the folder must be there already.</p>
              {problem ? <p role="alert" className="phoenix-agent-error">{problem}</p> : null}
              {need ? <AccountPicker need={need} picked={accounts} disabled={busy} onPick={setAccounts} /> : null}
              {working ? <p role="status" className="phoenix-meta">You can move it once the agent is done.</p> : null}
              <Button data-visible-label type="submit" size="sm" disabled={!wanted || busy || working || unpicked}>{busy ? 'Moving…' : wanted ? `Move to ${from ? 'this machine' : machine}` : 'Choose a machine'}</Button>
            </>}
    </form> : null}
  </section>
}
