'use client'

import { useEffect, useId, useState, useSyncExternalStore, type RefObject } from 'react'
import { SlidersHorizontal } from 'lucide-react'
import { Popover, PopoverAnchor, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import type { PhoenixAgentHost } from '@/lib/api/phoenix-agent-host'
import { offeredPicks, withPicks, type PhoenixSetting, type PhoenixSettingValue } from '@/lib/api/phoenix-agent-settings'
import type { PhoenixModel } from '@/lib/api/phoenix-client'

type Picks = Record<string, PhoenixSettingValue>
const NO_PICKS: Picks = {}
const never = () => () => undefined

export interface AgentChoices {
  settings: PhoenixSetting[]
  /** Whether these are a running chat's settings, rather than a new chat's. */
  live: boolean
  loading: boolean
  error?: string
  choose: (id: string, value: PhoenixSettingValue | undefined) => void
  /** What to start a new chat with. */
  picks: Picks
}

/**
 * The settings of the chat that is open, or, with no `sessionId`, those a new
 * chat of `provider` can start with. Picks are kept per agent.
 */
export function useAgentChoices(host: PhoenixAgentHost | undefined, provider: string, sessionId: string | undefined): AgentChoices {
  const [picked, setPicked] = useState<Record<string, Picks>>({})
  const [offer, setOffer] = useState<{ provider: string; settings?: PhoenixSetting[]; error?: string }>()
  const [failure, setFailure] = useState<{ sessionId: string; text: string }>()
  const current = useSyncExternalStore(
    host ? (listener) => host.onChange(listener) : never,
    () => (host && sessionId ? host.settings(sessionId) : undefined),
    () => undefined,
  )
  const picks = picked[provider] ?? NO_PICKS

  // Read again for every new chat: the agent's list is the one its last chat had.
  useEffect(() => {
    if (!host || !provider || sessionId) return
    let stale = false
    setOffer((known) => known?.provider === provider ? known : undefined)
    host.offered(provider).then(
      (settings) => { if (!stale) setOffer({ provider, settings }) },
      (reason: unknown) => { if (!stale) setOffer({ provider, error: reason instanceof Error ? reason.message : 'Could not read what this agent offers' }) },
    )
    return () => { stale = true }
  }, [host, provider, sessionId])

  const offered = offer?.provider === provider ? offer : undefined
  const choose = (id: string, value: PhoenixSettingValue | undefined) => {
    setPicked((all) => {
      const next = { ...all[provider] }
      if (value === undefined) delete next[id]
      else next[id] = value
      return { ...all, [provider]: next }
    })
    if (!host || !sessionId || value === undefined) return
    setFailure(undefined)
    host.configure(sessionId, id, value).catch((reason: unknown) => {
      setFailure({ sessionId, text: reason instanceof Error ? reason.message : 'Phoenix could not change that setting' })
    })
  }
  return {
    settings: sessionId ? current?.settings ?? [] : withPicks(offered?.settings ?? [], picks),
    live: Boolean(sessionId),
    loading: Boolean(host && provider && !sessionId && !offered),
    error: sessionId ? (failure?.sessionId === sessionId ? failure.text : current?.error) : offered?.error,
    choose,
    picks: offeredPicks(offered?.settings, picks),
  }
}

const OWN_DEFAULT = 'own-default'

function Picker({ label, description, value, onChange, children }: { label: string; description?: string; value: string; onChange: (value: string) => void; children: React.ReactNode }) {
  const id = useId()
  return <div className="phoenix-agent-row" title={description}>
    <label htmlFor={id}>{label}</label>
    <Select value={value} onValueChange={onChange}>
      <SelectTrigger id={id} size="sm" className="phoenix-agent-select"><SelectValue placeholder="Not reported"/></SelectTrigger>
      <SelectContent align="end" className="max-h-80 max-w-[min(340px,calc(100vw-32px))]">{children}</SelectContent>
    </Select>
  </div>
}

function footnote(choices: AgentChoices, newChatWith: string | undefined): string {
  if (choices.live) return 'Changes apply to this chat. Picking another agent starts a new one.'
  if (choices.loading) return 'Reading what this agent offers…'
  const next = newChatWith ? `Your next message starts a new chat with ${newChatWith}.` : 'These apply to your next new chat.'
  if (choices.settings.some((setting) => setting.id !== 'account')) return next
  const later = 'Models and other settings appear once this agent’s first chat has started.'
  return newChatWith ? `${next} ${later}` : later
}

interface PhoenixAgentPickerProps {
  agents: PhoenixModel[]
  agent: string
  choices: AgentChoices
  /** An agent was picked that the open chat does not run, so sending leaves that chat. */
  leavesChat?: boolean
  /** The composer. The menu opens above it, so it never covers a draft. */
  composer?: RefObject<HTMLElement | null>
  open: boolean
  onOpenChange: (open: boolean) => void
  onAgent: (agent: string) => void
}

/** One button in the composer that names the agent and its model, and opens every choice the agent offers. */
export function PhoenixAgentPicker({ agents, agent, choices, leavesChat, composer, open, onOpenChange, onAgent }: PhoenixAgentPickerProps) {
  const agentName = agents.find((entry) => entry.model === agent)?.displayName ?? agent
  const model = choices.settings.find((setting) => setting.id === 'model')
  const modelName = model?.choices.find((choice) => choice.value === model.value)?.label
  return <Popover open={open} onOpenChange={onOpenChange}>
    <PopoverTrigger asChild>
      <button type="button" aria-label={`Agent settings, ${[agentName, modelName].filter(Boolean).join(', ')}`} className="phoenix-agent-button">
        <SlidersHorizontal aria-hidden/><span><strong>{agentName}</strong>{modelName ? ` ${modelName}` : null}</span>
      </button>
    </PopoverTrigger>
    {/* After the trigger: the last anchor to mount is the one Radix uses. */}
    {composer ? <PopoverAnchor virtualRef={composer as RefObject<HTMLElement>}/> : null}
    <PopoverContent side="top" align="end" sideOffset={8} collisionPadding={12} aria-label="Agent settings" className="phoenix-agent-menu">
      <Picker label="Agent" value={agent} onChange={onAgent}>
        {agents.some((entry) => entry.model === agent) ? null : <SelectItem className="text-[13px]" value={agent}>{agentName}</SelectItem>}
        {agents.map((entry) => <SelectItem className="text-[13px]" key={entry.id} value={entry.model}>{entry.displayName}</SelectItem>)}
      </Picker>
      {choices.settings.map((setting) => {
        const selected = setting.choices.findIndex((choice) => choice.value === setting.value)
        // A new chat can leave a setting to its agent; an account is always known.
        const mayLeave = !choices.live && setting.id !== 'account'
        return <Picker key={setting.id} label={setting.title} description={setting.description} value={selected >= 0 ? String(selected) : mayLeave ? OWN_DEFAULT : ''} onChange={(value) => choices.choose(setting.id, setting.choices[Number(value)]?.value)}>
          {mayLeave ? <SelectItem className="text-[13px]" value={OWN_DEFAULT}>Agent’s default</SelectItem> : null}
          {setting.choices.map((choice, index) => <SelectItem className="text-[13px]" key={index} value={String(index)}>{choice.label}</SelectItem>)}
        </Picker>
      })}
      {choices.error ? <p role="alert" className="phoenix-agent-error">{choices.error}</p> : null}
      <p role="status" className="phoenix-meta">{footnote(choices, leavesChat ? agentName : undefined)}</p>
    </PopoverContent>
  </Popover>
}
