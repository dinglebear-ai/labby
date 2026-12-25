'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import Link from 'next/link'
import * as ToggleGroup from '@radix-ui/react-toggle-group'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Progress } from '@/components/ui/progress'
import type { PhoenixHost } from '@/lib/api/phoenix-agent-host'
import { listMoveMachines, moveAgentSession, type AgentSessionMove } from '@/lib/api/agent-moves-client'
import { getErrorMessage } from '@/lib/utils'

const POLL_MS = 1_000

/** A move that this page has to show: it goes on, or waits for the person. */
const isOpen = (move: AgentSessionMove): boolean => move.state === 'moving' || move.state === 'unfinished'

const megabytes = (bytes: number): string => `${(bytes / 1_048_576).toFixed(1)} MB`

function stepText(move: AgentSessionMove): string {
  if (move.step === 'stopping') return 'Stopping the agent…'
  if (move.step === 'finishing') return `Starting it on ${move.to ?? 'this machine'}…`
  return `Copying ${megabytes(move.copied_bytes)} of ${megabytes(move.total_bytes)}…`
}

export interface PhoenixMoves {
  /** Under way or waiting to be finished. */
  open: AgentSessionMove[]
  /** Why the last try did not work, by session. */
  problems: Record<string, string>
  busy: (session: string) => boolean
  move: (wanted: { session: string; to?: string; from?: string; working_directory?: string }) => void
}

/** The caller's moves, kept up to date while `active`. `onMoved` hears of each session this page moved. */
export function usePhoenixMoves(host: PhoenixHost, active: boolean, identity: string, onMoved: (session: string, machine: string | undefined) => void): PhoenixMoves {
  // Another person's moves do not carry over.
  const [known, setKnown] = useState<{ identity: string; moves: AgentSessionMove[]; problems: Record<string, string>; asked: string[] }>({ identity, moves: [], problems: {}, asked: [] })
  const current = known.identity === identity ? known : { identity, moves: [], problems: {}, asked: [] }
  const moved = useRef(onMoved)
  const person = useRef(identity)
  useEffect(() => { moved.current = onMoved; person.current = identity })

  const change = useCallback((next: (before: typeof known) => Partial<typeof known>) => {
    if (person.current !== identity) return
    setKnown((before) => {
      const own = before.identity === identity ? before : { identity, moves: [], problems: {}, asked: [] }
      return { ...own, ...next(own) }
    })
  }, [identity])
  const load = useCallback(async (signal?: AbortSignal) => {
    // Only shows progress: a move that fails says so itself.
    const moves = await host.moves(signal).catch(() => undefined)
    if (moves && !signal?.aborted) change(() => ({ moves }))
  }, [change, host])

  const going = current.asked.length > 0 || current.moves.some((move) => move.state === 'moving')
  useEffect(() => {
    if (!active) return
    const controller = new AbortController()
    let timer: ReturnType<typeof setTimeout> | undefined
    const poll = async () => {
      await load(controller.signal)
      if (!controller.signal.aborted && going) timer = setTimeout(() => void poll(), POLL_MS)
    }
    void poll()
    return () => { controller.abort(); clearTimeout(timer) }
  }, [active, going, load])

  const move: PhoenixMoves['move'] = (wanted) => {
    if (current.asked.includes(wanted.session)) return
    change((before) => ({ asked: [...before.asked, wanted.session], problems: { ...before.problems, [wanted.session]: '' } }))
    moveAgentSession(wanted).then(
      () => { if (person.current === identity) moved.current(wanted.session, wanted.to) },
      (reason: unknown) => change((before) => ({ problems: { ...before.problems, [wanted.session]: getErrorMessage(reason, 'The chat could not be moved.') } })),
    ).then(() => load()).finally(() => change((before) => ({ asked: before.asked.filter((session) => session !== wanted.session) })))
  }
  return { open: current.moves.filter(isOpen), problems: current.problems, busy: (session) => current.asked.includes(session), move }
}

function OpenMove({ move, moves }: { move: AgentSessionMove; moves: PhoenixMoves }) {
  const name = move.title || 'Untitled chat'
  const where = move.to ? `to ${move.to}` : `from ${move.from}`
  if (move.state === 'moving') return <section aria-label={`Moving ${name}`} className="grid gap-1.5 text-xs">
    <strong className="truncate">{name} {where}</strong>
    <Progress aria-label={`Moving ${name}`} value={move.step === 'finishing' ? 100 : move.total_bytes ? Math.round((move.copied_bytes / move.total_bytes) * 100) : 0} />
    <p role="status" className="phoenix-meta">{stepText(move)}</p>
  </section>
  const problem = moves.problems[move.session] || move.error?.message
  return <section aria-label={`Unfinished move of ${name}`} className="grid gap-1.5 text-xs">
    <strong className="truncate">{name} {where} is not finished</strong>
    <p className="phoenix-meta">The chat stopped halfway and runs on neither machine. Nothing is lost: finish the move once the other machine is reachable.</p>
    {problem ? <p role="alert" className="phoenix-agent-error">{problem}</p> : null}
    <Button data-visible-label type="button" size="sm" disabled={moves.busy(move.session)} onClick={() => moves.move({ session: move.session, ...(move.to ? { to: move.to } : { from: move.from }) })}>Finish the move</Button>
  </section>
}

/** Under Phoenix's header: moves that are not over, and moving the chat `session`. */
export function PhoenixMoveMenu({ session, title, working, moves }: { session?: string; title: string; /** Its agent has something to do. */ working: boolean; moves: PhoenixMoves }) {
  const [machines, setMachines] = useState<string[]>()
  const [machinesError, setMachinesError] = useState<string>()
  const [machine, setMachine] = useState('')
  const [folder, setFolder] = useState('')

  useEffect(() => {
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
  }, [])

  const offered = session && !moves.open.some((move) => move.session === session)
  const busy = session ? moves.busy(session) : false
  const problem = session ? moves.problems[session] : ''
  return <section aria-label="Move chat" className="phoenix-menu grid gap-4 p-3">
    {moves.open.map((move) => <OpenMove key={move.session} move={move} moves={moves} />)}
    {offered ? <form className="grid gap-3 text-xs" onSubmit={(event) => { event.preventDefault(); if (machine && !busy && !working) moves.move({ session, to: machine, ...(folder.trim() ? { working_directory: folder.trim() } : {}) }) }}>
      <h3 className="text-[10px] font-bold uppercase tracking-[.14em] text-aurora-text-muted">Move this chat</h3>
      {machinesError ? <p role="alert" className="phoenix-agent-error">{machinesError}</p>
        : !machines ? <p role="status" className="phoenix-meta">Looking for your machines…</p>
          : machines.length === 0 ? <p className="phoenix-meta">There is no other machine yet. <Link href="/settings/devices/" className="font-semibold text-aurora-accent-strong hover:underline">Add a device</Link>, or link another Labby as a server.</p>
            : <>
              <ToggleGroup.Root type="single" role="radiogroup" aria-label="Machine" value={machine} disabled={busy} onValueChange={(value) => { if (value) setMachine(value) }} className="phoenix-choice-chips">
                {machines.map((name) => <ToggleGroup.Item key={name} value={name}>{name}</ToggleGroup.Item>)}
              </ToggleGroup.Root>
              <label className="flex flex-col gap-1"><span className="text-aurora-text-muted">Folder there</span><Input aria-label="Folder there" placeholder="Same folder as here" autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={busy} value={folder} onChange={(event) => setFolder(event.target.value)} /></label>
              <p className="phoenix-meta">{title} stops here and goes on there with its whole history. Project files are not copied, so the folder must be there already.</p>
              {problem ? <p role="alert" className="phoenix-agent-error">{problem}</p> : null}
              {working ? <p role="status" className="phoenix-meta">You can move it once the agent is done.</p> : null}
              <Button data-visible-label type="submit" size="sm" disabled={!machine || busy || working}>{busy ? 'Moving…' : machine ? `Move to ${machine}` : 'Choose a machine'}</Button>
            </>}
    </form> : null}
  </section>
}
