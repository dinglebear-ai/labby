'use client'

import { useEffect, useId, useRef, useState, useSyncExternalStore, type RefObject } from 'react'
import * as ToggleGroup from '@radix-ui/react-toggle-group'
import { Check, ChevronDown, Search } from 'lucide-react'
import { ClientLogo } from '@/components/orbit/client-logo'
import { clientLogoSlug } from '@/components/orbit/client-logo-slug'
import { Popover, PopoverAnchor, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import type { PhoenixHost } from '@/lib/api/phoenix-agent-host'
import { isEffortScale, offeredPicks, withPicks, type PhoenixChoice, type PhoenixSetting, type PhoenixSettingValue } from '@/lib/api/phoenix-agent-settings'
import type { PhoenixModel } from '@/lib/api/phoenix-client'

type Picks = Record<string, PhoenixSettingValue>
interface Picked { host?: PhoenixHost; agents: Record<string, Picks> }
/** Where the picks for new chats stay while the panel shows another machine. */
export interface KeptPicks { picked?: Picked }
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
export function useAgentChoices(host: PhoenixHost | undefined, provider: string, sessionId: string | undefined, kept?: KeptPicks): AgentChoices {
  // Another host is another person's: their picks and accounts do not carry over.
  const [picked, setPicked] = useState<Picked>(kept?.picked ?? { agents: {} })
  useEffect(() => { if (kept) Object.assign(kept, { picked }) }, [kept, picked])
  const [offer, setOffer] = useState<{ host: PhoenixHost; provider: string; settings?: PhoenixSetting[]; error?: string }>()
  const [failure, setFailure] = useState<{ sessionId: string; text: string }>()
  const current = useSyncExternalStore(
    host ? (listener) => host.onChange(listener) : never,
    () => (host && sessionId ? host.settings(sessionId) : undefined),
    () => undefined,
  )
  const picks = (picked.host === host ? picked.agents[provider] : undefined) ?? NO_PICKS

  // Read again for every new chat: the agent's list is the one its last chat had.
  useEffect(() => {
    if (!host || !provider || sessionId) return
    let stale = false
    setOffer((known) => known?.host === host && known.provider === provider ? known : undefined)
    host.offered(provider).then(
      (settings) => { if (!stale) setOffer({ host, provider, settings }) },
      (reason: unknown) => { if (!stale) setOffer({ host, provider, error: reason instanceof Error ? reason.message : 'Could not read what this agent offers' }) },
    )
    return () => { stale = true }
  }, [host, provider, sessionId])

  const offered = offer?.host === host && offer?.provider === provider ? offer : undefined
  const choose = (id: string, value: PhoenixSettingValue | undefined) => {
    if (!sessionId) {
      setPicked((all) => {
        const agents = all.host === host ? all.agents : {}
        const next = { ...agents[provider] }
        if (value === undefined) delete next[id]
        else next[id] = value
        return { host, agents: { ...agents, [provider]: next } }
      })
      return
    }
    if (!host || value === undefined) return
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

const unsetText = (live: boolean) => live ? 'Not reported' : 'Agent’s default'

/** The mode the chat runs in, in the agent's words. An agent without modes says nothing about its access. */
export function accessMode({ settings, live }: Pick<AgentChoices, 'settings' | 'live'>): string | undefined {
  const mode = settings.find((setting) => setting.id === 'mode')
  if (!mode) return undefined
  if (mode.value === undefined) return unsetText(live)
  return mode.choices.find((choice) => choice.value === mode.value)?.label ?? String(mode.value)
}

/** More choices than this get a list to scroll and search. */
const MANY_CHOICES = 8

function AgentLogo({ name, size }: { name: string; size: number }) {
  if (clientLogoSlug(name)) return <ClientLogo name={name} size={size}/>
  return <span aria-hidden className="phoenix-agent-monogram" style={{ width: size, height: size }}>{name.trim().charAt(0).toUpperCase() || '?'}</span>
}

/** Rising bars, lit up to the level that is set. */
function EffortBars({ steps, level }: { steps: number; level: number }) {
  return <span aria-hidden className="phoenix-effort-bars">{Array.from({ length: steps }, (_, index) => <i key={index} data-lit={index <= level || undefined} style={{ height: `${30 + (70 * (index + 1)) / steps}%` }}/>)}</span>
}

function ChoiceList({ label, choices, selected, onPick }: { label: string; choices: PhoenixChoice[]; selected: number; onPick: (index: number) => void }) {
  const [search, setSearch] = useState('')
  const wanted = search.trim().toLowerCase()
  const shown = choices.map((choice, index) => ({ choice, index }))
    .filter(({ choice }) => `${choice.label} ${choice.value} ${choice.description ?? ''}`.toLowerCase().includes(wanted))
  return <>
    {choices.length > MANY_CHOICES ? <span className="phoenix-choice-search"><Search aria-hidden/><input type="search" aria-label={`Search ${label.toLowerCase()} choices`} placeholder={`Search ${choices.length} choices`} value={search} onChange={(event) => setSearch(event.target.value)}/></span> : null}
    <ToggleGroup.Root type="single" role="radiogroup" orientation="vertical" aria-label={label} value={String(selected)} onValueChange={(value) => { if (value) onPick(Number(value)) }} className="phoenix-choice-list aurora-scrollbar">
      {shown.map(({ choice, index }) => <ToggleGroup.Item key={index} value={String(index)} className="phoenix-choice-row">
        <span><strong>{choice.label}</strong>{choice.description ? <small>{choice.description}</small> : null}</span>
        <Check aria-hidden/>
      </ToggleGroup.Item>)}
    </ToggleGroup.Root>
    {shown.length === 0 ? <p className="phoenix-meta">Nothing matches “{search.trim()}”.</p> : null}
  </>
}

/** One setting with its choices in the open: a list, a level or a row of chips. */
function Setting({ setting, live, picked, onChoose }: { setting: PhoenixSetting; live: boolean; picked: boolean; onChoose: (value: PhoenixSettingValue | undefined) => void }) {
  const id = useId()
  const field = useRef<HTMLElement>(null)
  const selected = setting.choices.findIndex((choice) => choice.value === setting.value)
  const pick = (index: number) => { if (index !== selected) onChoose(setting.choices[index]?.value) }
  const unset = setting.id === 'account' ? 'Choose an account' : unsetText(live)
  const reset = () => {
    // The button goes away, so focus moves on to the choices.
    field.current?.querySelector<HTMLElement>('[role=radio]')?.focus()
    onChoose(undefined)
  }
  const group = { type: 'single' as const, role: 'radiogroup', 'aria-labelledby': id, value: String(selected), onValueChange: (value: string) => { if (value) pick(Number(value)) } }
  return <section ref={field} className="phoenix-agent-field">
    <header>
      <span id={id} title={setting.description}>{setting.title}</span>
      {selected >= 0
        ? picked && !live ? <button type="button" aria-label={`Use the default ${setting.title.toLowerCase()}`} onClick={reset}>Reset</button> : null
        : <small>{unset}</small>}
    </header>
    {setting.id === 'model' || setting.choices.length > MANY_CHOICES
      ? <ChoiceList label={setting.title} choices={setting.choices} selected={selected} onPick={pick}/>
      : isEffortScale(setting)
        ? <ToggleGroup.Root {...group} className="phoenix-effort">
          {setting.choices.map((choice, index) => <ToggleGroup.Item key={index} value={String(index)} title={choice.description ?? choice.label} data-lit={index <= selected || undefined}>
            <i aria-hidden style={{ height: 6 + (20 * index) / (setting.choices.length - 1), marginTop: 20 - (20 * index) / (setting.choices.length - 1) }}/><span>{choice.label}</span>
          </ToggleGroup.Item>)}
        </ToggleGroup.Root>
        : <ToggleGroup.Root {...group} className="phoenix-choice-chips">
          {setting.choices.map((choice, index) => <ToggleGroup.Item key={index} value={String(index)} title={choice.description}>{choice.label}</ToggleGroup.Item>)}
        </ToggleGroup.Root>}
  </section>
}

function footnote(choices: AgentChoices, newChatWith: string | undefined): string {
  if (choices.live) return 'Changes apply to this chat. For another agent or account, start a new one.'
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
  const effort = choices.settings.find(isEffortScale)
  const level = effort ? effort.choices.findIndex((choice) => choice.value === effort.value) : -1
  const known = agents.some((entry) => entry.model === agent)
  const tiles = [...(known ? [] : [{ model: agent, displayName: agentName }]), ...agents]
  return <Popover open={open} onOpenChange={onOpenChange}>
    <PopoverTrigger asChild>
      <button type="button" aria-label={`Agent settings, ${[agentName, modelName, level >= 0 ? `${effort!.choices[level].label} effort` : undefined].filter(Boolean).join(', ')}`} className="phoenix-agent-button">
        <AgentLogo name={agentName} size={16}/><span>{modelName ?? agentName}</span>
        {level >= 0 ? <EffortBars steps={effort!.choices.length} level={level}/> : null}
        <ChevronDown aria-hidden/>
      </button>
    </PopoverTrigger>
    {/* After the trigger: the last anchor to mount is the one Radix uses. */}
    {composer ? <PopoverAnchor virtualRef={composer as RefObject<HTMLElement>}/> : null}
    <PopoverContent side="top" align="end" sideOffset={8} collisionPadding={12} aria-label="Agent settings" className="phoenix-agent-menu">
      <div className="phoenix-agent-scroll aurora-scrollbar">
        <ToggleGroup.Root type="single" role="radiogroup" aria-label="Agent" value={agent} onValueChange={(value) => { if (value) onAgent(value) }} className="phoenix-agent-tiles">
          {tiles.map((entry) => <ToggleGroup.Item key={entry.model} value={entry.model} title={entry.displayName}><AgentLogo name={entry.displayName} size={22}/><span>{entry.displayName}</span></ToggleGroup.Item>)}
        </ToggleGroup.Root>
        <div key={agent} className="phoenix-agent-fields">
          {choices.settings.map((setting) => <Setting key={setting.id} setting={setting} live={choices.live} picked={choices.picks[setting.id] !== undefined} onChoose={(value) => choices.choose(setting.id, value)}/>)}
          {choices.loading ? <div aria-hidden className="phoenix-agent-loading"><i/><i/><i/></div> : null}
        </div>
      </div>
      <footer>
        {choices.error ? <p role="alert" className="phoenix-agent-error">{choices.error}</p> : null}
        <p role="status" className="phoenix-meta">{footnote(choices, leavesChat ? agentName : undefined)}</p>
      </footer>
    </PopoverContent>
  </Popover>
}
