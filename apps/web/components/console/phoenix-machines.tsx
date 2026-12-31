'use client'

import { useEffect, useState } from 'react'
import * as ToggleGroup from '@radix-ui/react-toggle-group'
import { Button } from '@/components/ui/button'
import { listMoveMachines, signInToLinkedLabby } from '@/lib/api/agent-moves-client'
import { openIsolatedOauthPopup } from '@/lib/oauth-popup'
import { getErrorMessage } from '@/lib/utils'

const HERE = 'here'
const linked = (name: string) => `linked ${name}`

/** Whose chats Phoenix shows: this machine's or a linked one's. Without a linked machine there is nothing to choose. */
export function PhoenixMachinePicker({ machine, onMachine }: { /** Empty for this machine. */ machine: string; onMachine: (machine: string) => void }) {
  const [machines, setMachines] = useState<string[]>([])
  const [problem, setProblem] = useState<string>()
  useEffect(() => {
    const controller = new AbortController()
    listMoveMachines(controller.signal).then(
      (names) => { if (!controller.signal.aborted) setMachines(names) },
      (reason: unknown) => { if (!controller.signal.aborted) setProblem(getErrorMessage(reason, 'the server did not say why')) },
    )
    return () => controller.abort()
  }, [])
  // The one that is open stays, also when it is off the list.
  const names = [...new Set(machine ? [machine, ...machines] : machines)].sort()
  return <>
    {names.length > 0 ? <ToggleGroup.Root type="single" role="radiogroup" aria-label="Machine" value={machine ? linked(machine) : HERE} onValueChange={(value) => { if (value) onMachine(value === HERE ? '' : names.find((name) => linked(name) === value) ?? '') }} className="phoenix-choice-chips px-2 pb-2">
      <ToggleGroup.Item value={HERE}>This machine</ToggleGroup.Item>
      {names.map((name) => <ToggleGroup.Item key={name} value={linked(name)}>{name}</ToggleGroup.Item>)}
    </ToggleGroup.Root> : null}
    {problem ? <p role="status" className="phoenix-meta px-2 pb-2">Your other machines could not be read: {problem}</p> : null}
  </>
}

/** In place of the chat when a linked machine's cannot be shown: why, and what to do about it. */
export function PhoenixMachineAway({ machine, reason, signIn, onTry, onBack }: { machine: string; reason: string; /** It is a linked Labby, which the person may have to sign in to. */ signIn: boolean; onTry: () => void; onBack: () => void }) {
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<{ problem?: string }>()
  const start = async () => {
    // In the click itself, or the browser blocks it.
    const tab = openIsolatedOauthPopup()
    setBusy(true)
    setSaid(undefined)
    try {
      const address = await signInToLinkedLabby(machine)
      if (!tab || tab.closed) throw new Error('The browser blocked the new tab. Allow pop-ups for this page, then try again.')
      tab.location.href = address
      setSaid({})
    } catch (why) {
      tab?.close()
      setSaid({ problem: getErrorMessage(why, 'The sign-in could not be started.') })
    } finally {
      setBusy(false)
    }
  }
  return <div className="phoenix-unavailable">
    <h3>{machine} is not available</h3>
    <p>{reason}</p>
    {said ? said.problem ? <p role="alert" className="phoenix-agent-error">{said.problem}</p> : <p role="status">Finish the sign-in in the new tab, then try again here.</p> : null}
    <div className="flex flex-wrap gap-2">
      {signIn ? <Button data-visible-label size="sm" disabled={busy} onClick={() => void start()}>{busy ? 'Starting…' : `Sign in to ${machine}`}</Button> : null}
      <Button data-visible-label size="sm" variant="outline" onClick={onTry}>Try again</Button>
      <Button data-visible-label size="sm" variant="ghost" onClick={onBack}>Show this machine</Button>
    </div>
  </div>
}
