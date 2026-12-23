'use client'

import { FormEvent, useEffect, useRef, useState, useSyncExternalStore } from 'react'
import Link from 'next/link'
import { Activity, ArrowUp, ArrowUpRight, Bot, Brain, File, Folder, MessageSquareText, MessagesSquare, Paperclip, Send, Settings, Square, Terminal, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { getBrowserSessionContextIdentity, useBrowserSession } from '@/lib/auth/session'
import { getBrowserSessionEpoch, subscribeToBrowserSession } from '@/lib/auth/session-store'
import { phoenixApi, phoenixSupports, type PhoenixAttachment, type PhoenixEvent, type PhoenixMessage, type PhoenixModel, type PhoenixSession, type PhoenixSessionSummary, type PhoenixStatus } from '@/lib/api/phoenix-client'
import { agentHostWorkingFolder, phoenixAgentHost, resolvePhoenixBackend, setAgentHostWorkingFolder, type PhoenixAgentHost, type PhoenixBackend } from '@/lib/api/phoenix-agent-host'
import type { PhoenixPendingApproval, PhoenixPendingInput } from '@/lib/api/phoenix-agent-host-projection'
import { Textarea } from '@/components/ui/textarea'
import { Input } from '@/components/ui/input'
import { PhoenixRuntimeSummary, phoenixContextWindow, phoenixTotalTokens } from './phoenix-event-timeline'
import { PhoenixAgentPicker, useAgentChoices } from './phoenix-agent-settings'
import { PhoenixConversation } from './phoenix-conversation'
import { useOptionalConsoleShell } from './console-shell-context'
import { OPEN_PHOENIX_EVENT } from '@/lib/command-palette-events'

function PhoenixMark() {
  return <svg aria-hidden="true" width="25" height="25" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round"><circle cx="12" cy="3.6" r="1.05"/><path d="M12.9 4.5c.5.7.6 1.5.3 2.4M11.7 7.2C9.7 4.9 7 3.8 3.7 4.1c1.5 2.4 3.5 4.1 6 5M12.3 7.2c2-2.3 4.7-3.4 8-3.1-1.5 2.4-3.5 4.1-6 5M12 7.6c-1.4 1.3-2.2 3.2-2.5 5.6-.3 2.5.5 4.8 2.5 7 2-2.2 2.8-4.5 2.5-7-.3-2.4-1.1-4.3-2.5-5.6zM9.6 15.4 7.1 18.7M14.4 15.4l2.5 3.3M12 20.5v1.4"/></svg>
}

export function PhoenixAvailability() {
  const shell = useOptionalConsoleShell()
  const setPhoenixDocked = shell?.setPhoenixDocked
  const session = useBrowserSession()
  const sessionEpoch = useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionEpoch, () => 0)
  const identity = getBrowserSessionContextIdentity()
  const [open, setOpen] = useState(false)
  const [status, setStatus] = useState<PhoenixStatus>()
  const [sessionId, setSessionId] = useState<string>()
  const [messages, setMessages] = useState<PhoenixMessage[]>([])
  const [events, setEvents] = useState<PhoenixEvent[]>([])
  const [models, setModels] = useState<PhoenixModel[]>([])
  const [model, setModel] = useState('')
  const [effort, setEffort] = useState('')
  const [attachments, setAttachments] = useState<PhoenixAttachment[]>([])
  const [input, setInput] = useState('')
  const [error, setError] = useState<string>()
  const [sending, setSending] = useState(false)
  const [interrupting, setInterrupting] = useState(false)
  const [steering, setSteering] = useState(false)
  const [workflowNotice, setWorkflowNotice] = useState<string>()
  const [diagnosticsEpoch, setDiagnosticsEpoch] = useState<number>()
  const loadingDiagnostics = diagnosticsEpoch === sessionEpoch
  const [copiedIndex, setCopiedIndex] = useState<number>()
  const [newThreadOnSend, setNewThreadOnSend] = useState(false)
  const [title, setTitle] = useState('Phoenix')
  const [editingTitle, setEditingTitle] = useState(false)
  const [modelMenuOpen, setModelMenuOpen] = useState(false)
  const [reasoningMenuOpen, setReasoningMenuOpen] = useState(false)
  const [threadMenuOpen, setThreadMenuOpen] = useState(false)
  const [settingsOpen, setSettingsOpen] = useState(false)
  const [threadHistory, setThreadHistory] = useState<PhoenixSessionSummary[]>([])
  const [backend, setBackend] = useState<{ api: PhoenixBackend; host?: PhoenixAgentHost }>()
  const api = backend?.api ?? phoenixApi
  const agentHost = backend?.host
  const composerRef = useRef<HTMLFormElement>(null)
  const agentChoices = useAgentChoices(open ? agentHost : undefined, model, newThreadOnSend ? undefined : sessionId)
  const [approvals, setApprovals] = useState<PhoenixPendingApproval[]>([])
  const [inputs, setInputs] = useState<PhoenixPendingInput[]>([])
  const [hostFolder, setHostFolder] = useState(agentHostWorkingFolder)
  const showSession = (current: PhoenixSession) => {
    setMessages(current.messages)
    setEvents(current.events ?? [])
    setApprovals(current.approvals ?? [])
    setInputs(current.inputs ?? [])
  }
  const panelRef = useRef<HTMLElement>(null)
  const scrollRef = useRef<HTMLDivElement>(null)
  const closeAfterTurnRef = useRef<string | undefined>(undefined)
  const sessionIdRef = useRef<string | undefined>(undefined)
  const modelRef = useRef('')
  // The session whose turn this page is sending, so another thread's poll never ends it.
  const pendingSendRef = useRef<string | undefined>(undefined)
  const requestGenerationRef = useRef(0)
  const diagnosticsRequestRef = useRef<{ epoch: number } | undefined>(undefined)

  // Phoenix docks as a left column; the shell moves the sheet, pill and dock aside.
  useEffect(() => {
    setPhoenixDocked?.(open)
    return () => setPhoenixDocked?.(false)
  }, [open, setPhoenixDocked])

  useEffect(() => {
    if (open) panelRef.current?.focus()
  }, [open])

  // ⌘J and other dock-free triggers toggle the panel through a window event,
  // so the shell never imports this lazily loaded module.
  useEffect(() => {
    const toggle = () => setOpen((value) => !value)
    window.addEventListener(OPEN_PHOENIX_EVENT, toggle)
    return () => window.removeEventListener(OPEN_PHOENIX_EVENT, toggle)
  }, [])

  useEffect(() => {
    requestGenerationRef.current += 1
    diagnosticsRequestRef.current = undefined
    setStatus(undefined)
    setBackend(undefined)
    setApprovals([])
    setInputs([])
    setSessionId(undefined)
    setMessages([])
    setEvents([])
    setModels([])
    setModel('')
    setEffort('')
    setAttachments([])
    setInput('')
    setError(undefined)
    setSending(false)
    setInterrupting(false)
    setSteering(false)
    setWorkflowNotice(undefined)
    setCopiedIndex(undefined)
    setThreadHistory([])
    setTitle('Phoenix')
    setEditingTitle(false)
    setThreadMenuOpen(false)
    setNewThreadOnSend(false)
    setDiagnosticsEpoch(undefined)
    // Identity changes and unmount revoke pending work; layout changes do not.
    return () => {
      requestGenerationRef.current += 1
      diagnosticsRequestRef.current = undefined
    }
  }, [identity])

  useEffect(() => {
    if (!open || session.status !== 'authenticated') return
    const controller = new AbortController()
    setError(undefined)
    void resolvePhoenixBackend(controller.signal, phoenixAgentHost(String(identity ?? ''))).then(async (chosen) => {
      if (controller.signal.aborted) return
      const nextStatus = chosen.status
      const current = sessionIdRef.current
      if (current && current.startsWith('ahp-session:') !== Boolean(chosen.host)) startNewThread()
      setBackend({ api: chosen.api, host: chosen.host })
      setStatus(nextStatus)
      if (!nextStatus.available) return
      const resumed = sessionIdRef.current
      const host = chosen.host
      if (host && resumed) {
        // Closing the panel stopped watching the open chat, so it is read again.
        void host.read(resumed).then((thread) => {
          if (controller.signal.aborted || resumed !== sessionIdRef.current) return void host.release(resumed)
          showSession(thread)
          if (thread.running) setSending(true)
        }, (reason: unknown) => {
          if (!controller.signal.aborted && resumed === sessionIdRef.current) setError(reason instanceof Error ? reason.message : 'Phoenix could not read this chat again')
        })
      }
      const catalog = await chosen.api.models(controller.signal)
      if (controller.signal.aborted) return
      const availableModels = catalog.models ?? []
      setModels(availableModels)
      const selected = availableModels.find((entry) => entry.isDefault) ?? availableModels[0]
      // The panel remembers what was picked while it was closed.
      if (selected && !availableModels.some((entry) => entry.model === modelRef.current)) {
        setModel(selected.model)
        setEffort(selected.defaultReasoningEffort)
        if (sessionIdRef.current) setNewThreadOnSend(true)
      }
    }).catch((reason: unknown) => {
      if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : 'Phoenix status is unavailable')
    })
    return () => controller.abort()
  }, [identity, open, session.status])

  useEffect(() => {
    if (!open || session.status !== 'authenticated' || status?.available !== true) return
    const controller = new AbortController()
    void api.list(controller.signal).then((result) => {
      if (!controller.signal.aborted && identity === getBrowserSessionContextIdentity()) setThreadHistory(result.sessions ?? [])
    }, () => undefined)
    return () => controller.abort()
  }, [api, identity, open, session.status, status?.available])

  useEffect(() => { sessionIdRef.current = sessionId }, [sessionId])
  useEffect(() => { modelRef.current = model }, [model])
  // A read or start that a newer navigation superseded still subscribed on the host; let it go.
  const abandon = (id: string) => { if (agentHost && id !== sessionIdRef.current) void agentHost.release(id) }

  // Stop watching a host session once Phoenix leaves it, so its adapter can idle out.
  useEffect(() => {
    if (!open || !sessionId || !agentHost) return
    const watched = sessionId
    return () => { void agentHost.release(watched) }
  }, [agentHost, open, sessionId])

  useEffect(() => {
    scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: 'smooth' })
  }, [messages, sending])

  useEffect(() => {
    if (!sending || !sessionId) return
    const controller = new AbortController()
    let reading = false
    const refresh = async () => {
      if (reading) return
      reading = true
      try {
        const current = await api.read(sessionId, controller.signal)
        if (controller.signal.aborted) {
          if (agentHost && sessionId !== sessionIdRef.current) void agentHost.release(sessionId)
        } else {
          showSession(current)
          if (current.running === false && pendingSendRef.current !== sessionId) setSending(false)
        }
      } catch {
        // The pending turn request owns terminal errors; polling only streams progress.
      } finally {
        reading = false
      }
    }
    const timer = window.setInterval(() => { void refresh() }, 400)
    return () => { controller.abort(); window.clearInterval(timer) }
  }, [agentHost, api, sending, sessionId])

  const sendTurn = async (draft: string, forceNewThread = false) => {
    const text = draft.trim()
    const outgoingAttachments = attachments
    if ((!text && outgoingAttachments.length === 0) || sending) return
    const displayText = text || `Attached: ${outgoingAttachments.map((attachment) => attachment.name).join(', ')}`
    const requestGeneration = ++requestGenerationRef.current
    setSending(true)
    setSteering(false)
    setInterrupting(false)
    setError(undefined)
    setInput('')
    setAttachments([])
    setMessages((current) => [...current, { role: 'user', text: displayText }])
    let sentOn: string | undefined
    try {
      let activeSessionId = forceNewThread || newThreadOnSend ? undefined : sessionId
      if (!activeSessionId) {
        const started = agentHost
          ? await agentHost.start(model || undefined, undefined, undefined, agentChoices.picks)
          : await api.start(model || undefined, effort || undefined)
        if (requestGeneration !== requestGenerationRef.current) {
          abandon(started.session_id)
          return
        }
        activeSessionId = started.session_id
        setSessionId(activeSessionId)
        // Another agent can be picked while this one starts.
        setNewThreadOnSend(modelRef.current !== model)
        setThreadHistory((current) => current.some((thread) => thread.session_id === started.session_id) ? current : [{ session_id: started.session_id, title: displayText.slice(0, 54), preview: displayText, model: model || null, effort: effort || null, message_count: 1, turn_status: 'in_progress' }, ...current])
      }
      sentOn = activeSessionId
      pendingSendRef.current = activeSessionId
      const updated = await api.send(activeSessionId, text, outgoingAttachments)
      if (requestGeneration !== requestGenerationRef.current) return
      showSession(updated)
    } catch (reason) {
      if (requestGeneration !== requestGenerationRef.current) return
      setInput((current) => current ? [text, current].filter(Boolean).join('\n') : text)
      setAttachments((current) => [...outgoingAttachments, ...current].slice(0, 4))
      setMessages((current) => current.filter((message, index) => index !== current.length - 1 || message.role !== 'user' || message.text !== displayText))
      setError(reason instanceof Error ? reason.message : 'Phoenix could not complete the turn')
    } finally {
      if (pendingSendRef.current === sentOn) pendingSendRef.current = undefined
      if (requestGeneration === requestGenerationRef.current) {
        setSending(false)
        const closing = closeAfterTurnRef.current
        if (closing) {
          closeAfterTurnRef.current = undefined
          await api.close(closing).catch(() => undefined)
          setSessionId(undefined)
        }
      }
    }
  }

  const submit = (event: FormEvent) => {
    event.preventDefault()
    // Guidance goes to the turn that runs; a message for a new chat waits for its end.
    if (sending && phoenixSupports(status, 'steer') && !newThreadOnSend) void steerTurn()
    else void sendTurn(input)
  }

  const steerTurn = async () => {
    const text = input.trim()
    const outgoingAttachments = attachments
    if (!sessionId || (!text && outgoingAttachments.length === 0) || steering) return
    const displayText = text || `Attached: ${outgoingAttachments.map((attachment) => attachment.name).join(', ')}`
    const requestGeneration = requestGenerationRef.current
    const isCurrent = () => requestGeneration === requestGenerationRef.current
    setSteering(true)
    setError(undefined)
    setInput('')
    setAttachments([])
    setMessages((current) => [...current, { role: 'user', text: displayText }])
    try {
      const updated = await api.steer(sessionId, text, outgoingAttachments)
      if (!isCurrent()) return
      const refreshed = await api.read(sessionId).catch(() => undefined)
      if (!isCurrent()) return
      if (refreshed) showSession(refreshed)
      setWorkflowNotice(updated.status === 'steered' ? 'Guidance added to the active turn' : undefined)
    } catch (reason) {
      if (!isCurrent()) return
      setInput((current) => current ? [text, current].filter(Boolean).join('\n') : text)
      setAttachments((current) => [...outgoingAttachments, ...current].slice(0, 4))
      setMessages((current) => current.filter((message, index) => index !== current.length - 1 || message.role !== 'user' || message.text !== displayText))
      setError(reason instanceof Error ? reason.message : 'Phoenix could not steer the active turn')
    } finally {
      if (isCurrent()) setSteering(false)
    }
  }

  const readDiagnostics = async () => {
    const epoch = getBrowserSessionEpoch()
    if (diagnosticsRequestRef.current?.epoch === epoch) return
    const request = { epoch }
    diagnosticsRequestRef.current = request
    const isCurrent = () => diagnosticsRequestRef.current === request && epoch === getBrowserSessionEpoch() && identity === getBrowserSessionContextIdentity()
    setDiagnosticsEpoch(epoch)
    setError(undefined)
    try {
      const result = await api.diagnostics()
      if (!isCurrent()) return
      const available = Object.entries(result).filter(([, value]) => value !== null && value !== undefined).map(([key]) => key.replaceAll('_', ' '))
      setWorkflowNotice(available.length ? `Diagnostics ready: ${available.join(', ')}` : 'No diagnostics were reported')
    } catch (reason) {
      if (isCurrent()) setError(reason instanceof Error ? reason.message : 'Phoenix diagnostics are unavailable')
    } finally {
      if (isCurrent()) {
        diagnosticsRequestRef.current = undefined
        setDiagnosticsEpoch(undefined)
      }
    }
  }

  const addAttachments = async (files: FileList | null) => {
    if (!files?.length) return
    const requestGeneration = requestGenerationRef.current
    const epoch = getBrowserSessionEpoch()
    const isCurrent = () => requestGeneration === requestGenerationRef.current && epoch === getBrowserSessionEpoch()
    const selected = Array.from(files).slice(0, Math.max(0, 4 - attachments.length))
    const textLike = (file: File) => file.type.startsWith('text/') || /^(application\/(json|javascript|xml|yaml|x-yaml))$/.test(file.type) || /\.(md|txt|json|jsonl|ya?ml|toml|csv|ts|tsx|js|jsx|mjs|cjs|rs|py|go|java|kt|kts|sh|bash|zsh|fish|html?|css|scss|xml|sql|graphql|gql|ini|conf|log)$/i.test(file.name)
    const classify = (file: File): PhoenixAttachment['type'] | undefined => {
      if (/^image\/(png|jpeg|webp)$/.test(file.type) && file.size <= 5 * 1024 * 1024) return 'image'
      if (/^audio\/(mpeg|wav|mp4|webm)$/.test(file.type) && file.size <= 5 * 1024 * 1024) return 'audio'
      if (textLike(file) && file.size <= 512 * 1024) return 'text'
    }
    const accepted = selected.map((file) => ({ file, type: classify(file) })).filter((entry): entry is { file: File; type: PhoenixAttachment['type'] } => Boolean(entry.type))
    if (accepted.length !== selected.length) setError('Phoenix accepts PNG/JPEG/WebP images, supported audio, and UTF-8 text/code files up to 512 KiB. Binary files are not supported by Codex App Server input.')
    try {
      const encoded = await Promise.all(accepted.map(({ file, type }) => new Promise<PhoenixAttachment>((resolve, reject) => {
        const reader = new FileReader()
        reader.onload = () => {
          const raw = String(reader.result)
          const url = type === 'text' ? 'data:text/plain;base64,' + (raw.split(',', 2)[1] ?? '') : raw
          resolve({ type, url, name: file.name })
        }
        reader.onerror = reject
        reader.readAsDataURL(file)
      })))
      if (!isCurrent()) return
      setAttachments((current) => [...current, ...encoded].slice(0, 4))
    } catch {
      if (isCurrent()) setError('Phoenix could not read the selected attachments. Try selecting the files again.')
    }
  }

  const closePanel = async () => {
    setOpen(false)
  }

  const closeThread = async (id: string) => {
    if (sending && id === sessionId) return
    const requestGeneration = requestGenerationRef.current
    const epoch = getBrowserSessionEpoch()
    const isCurrent = () => requestGeneration === requestGenerationRef.current && epoch === getBrowserSessionEpoch() && identity === getBrowserSessionContextIdentity()
    setError(undefined)
    try {
      await api.close(id)
      if (!isCurrent()) return
      setThreadHistory((current) => current.filter((thread) => thread.session_id !== id))
      if (id === sessionId) startNewThread()
    } catch (reason) {
      if (isCurrent()) setError(reason instanceof Error ? reason.message : 'Phoenix could not close that thread')
    }
  }

  const interruptTurn = async () => {
    if (!sessionId || !sending || interrupting) return
    const requestGeneration = requestGenerationRef.current
    const isCurrent = () => requestGeneration === requestGenerationRef.current
    setInterrupting(true)
    setError(undefined)
    try {
      const updated = await api.interrupt(sessionId)
      if (!isCurrent()) return
      setWorkflowNotice(updated.status === 'interrupting' ? 'Stopping the active turn' : undefined)
    } catch (reason) {
      if (!isCurrent()) return
      setError(reason instanceof Error ? reason.message : 'Phoenix could not stop the turn')
    } finally {
      if (isCurrent()) setInterrupting(false)
    }
  }

  // The agent host never approves on its own; the operator answers here.
  const answerApproval = async (approval: PhoenixPendingApproval, optionId: string) => {
    if (!agentHost || !sessionId) return
    setApprovals((current) => current.filter((entry) => entry.toolCallId !== approval.toolCallId))
    await agentHost.confirm(sessionId, approval, optionId).catch((reason: unknown) => {
      setError(reason instanceof Error ? reason.message : 'Phoenix could not answer that approval')
    })
  }

  const answerInput = async (request: PhoenixPendingInput, response: 'accept' | 'decline') => {
    if (!agentHost || !sessionId) return
    setInputs((current) => current.filter((entry) => entry.requestId !== request.requestId))
    await agentHost.answerInput(sessionId, request.requestId, response).catch((reason: unknown) => {
      setError(reason instanceof Error ? reason.message : 'Phoenix could not answer that question')
    })
  }

  const retryFrom = (index: number) => {
    if (sending || steering) return
    const userIndex = messages.slice(0, index + 1).findLastIndex((message) => message.role === 'user')
    if (userIndex < 0) return
    const text = messages[userIndex].text
    startNewThread()
    setAttachments([])
    setInput(text)
    setWorkflowNotice('New conversation: only this prompt is copied. Earlier messages and attachments are not included. Review it before sending.')
  }

  const copyMessage = async (text: string, index: number) => {
    await navigator.clipboard?.writeText(text)
    setCopiedIndex(index)
    window.setTimeout(() => setCopiedIndex((current) => current === index ? undefined : current), 1_500)
  }

  const switchThread = async (id: string) => {
    const requestGeneration = ++requestGenerationRef.current
    setSending(false)
    setInterrupting(false)
    setSteering(false)
    setWorkflowNotice(undefined)
    setError(undefined)
    try {
      const thread = await api.read(id)
      if (requestGeneration !== requestGenerationRef.current) {
        abandon(id)
        return
      }
      setSessionId(id)
      setNewThreadOnSend(false)
      if (thread.provider) setModel(thread.provider)
      setAttachments([])
      setTitle(threadHistory.find((item) => item.session_id === id)?.title || 'Phoenix')
      showSession(thread)
      if (thread.running) setSending(true)
      setThreadMenuOpen(false)
    } catch (reason) {
      if (requestGeneration !== requestGenerationRef.current) return
      setError(reason instanceof Error ? reason.message : 'Phoenix could not open that thread')
    }
  }

  const startNewThread = () => {
    requestGenerationRef.current += 1
    setSending(false)
    setInterrupting(false)
    setSteering(false)
    setWorkflowNotice(undefined)
    setSessionId(undefined)
    sessionIdRef.current = undefined
    setNewThreadOnSend(false)
    setMessages([])
    setEvents([])
    setApprovals([])
    setInputs([])
    setAttachments([])
    setInput('')
    setThreadMenuOpen(false)
  }

  const commitTitle = async () => {
    const requestGeneration = requestGenerationRef.current
    const activeSessionId = sessionId
    const isCurrent = () => requestGeneration === requestGenerationRef.current
    const nextTitle = title.trim() || 'Phoenix'
    const priorTitle = threadHistory.find((thread) => thread.session_id === sessionId)?.title || 'Phoenix'
    setTitle(nextTitle)
    setEditingTitle(false)
    if (!activeSessionId) return
    try {
      const renamed = await api.rename(activeSessionId, nextTitle)
      if (!isCurrent()) return
      setThreadHistory((current) => current.map((thread) => thread.session_id === activeSessionId ? renamed : thread))
    } catch (reason) {
      if (!isCurrent()) return
      setTitle(priorTitle)
      setError(reason instanceof Error ? reason.message : 'Phoenix could not rename that thread')
    }
  }

  const available = session.status === 'authenticated' && status?.available === true
  const canInterrupt = status?.capabilities?.turn_lifecycle?.includes('interrupt') === true
  const canSteer = phoenixSupports(status, 'steer')
  const canReadDiagnostics = Boolean(status?.capabilities?.diagnostics?.length)
  const connecting = session.status === 'authenticated' && status === undefined && error === undefined
  const suggestions = ['Summarise gateway health', 'What changed in the last hour?', 'Which servers are offline?']
  const selectedModel = models.find((entry) => entry.model === model)
  // The meter shows only once the session reports token usage.
  const usedTokens = phoenixTotalTokens(events)
  const contextWindow = phoenixContextWindow(events) ?? selectedModel?.contextWindow
  const contextUsage = usedTokens !== undefined && contextWindow ? Math.min(100, Math.max(0, Math.round(usedTokens / contextWindow * 100))) : undefined
  const contextLabel = contextUsage === undefined ? undefined : `Context usage ${contextUsage}% (${usedTokens?.toLocaleString()} / ${contextWindow?.toLocaleString()} tokens)`
  // What Phoenix can reach: the Labby MCP server the runtime is wired to, and its sandbox.
  const sees = status?.mcp?.configured ? status.mcp.name : undefined
  const accessLabel = [status?.sandbox === 'read-only' ? 'Read-only' : status?.sandbox === 'remote' ? 'Remote' : status?.sandbox === 'host' ? 'Agent host' : undefined, status?.mcp?.configured ? 'Labby MCP' : undefined].filter(Boolean).join(' · ')
  const slashMatch = input.match(/(?:^|\s)\/[\w-]*$/)
  const mentionMatch = input.match(/(?:^|\s)@[\w./-]*$/)
  const completions = slashMatch ? [
    ['/ship', 'run the release checklist', 'COMMAND'], ['/scope-audit', 'least-privilege delta for this loadout', 'COMMAND'], ['/test', 'run the workspace test suite', 'COMMAND'], ['/diff', 'show the staged diff', 'COMMAND'], ['/clear', 'reset this conversation', 'COMMAND'],
  ] : mentionMatch ? [
    ['src/gateway/reconcile.rs', 'src/gateway/', 'FILE'], ['src/gateway/probe.rs', 'src/gateway/', 'FILE'], ['docs/', 'docs/', 'FOLDER'], ['rust-reviewer', 'Labby artifact', 'AGENT'], ['repo-triage', 'Labby artifact', 'SKILL'],
  ] : []
  const insertCompletion = (value: string) => setInput((current) => current.replace(/(?:\/|@)[\w./-]*$/, `${slashMatch ? '' : '@'}${value} `))
  const advertisedCapabilities = status?.capabilities ? [
    ...(status.capabilities.session_lifecycle ?? []),
    ...(status.capabilities.turn_lifecycle ?? []),
    ...(status.capabilities.inputs ?? []),
    ...(status.capabilities.operations ?? []),
    ...(status.capabilities.diagnostics ?? []),
  ].filter((value, index, values) => values.indexOf(value) === index && !status.capabilities?.unsupported?.includes(value)) : undefined
  if (!open) return null
  return <aside ref={panelRef} tabIndex={-1} data-phoenix-panel aria-label="Phoenix session" className="orbit-glass phoenix-panel outline-none" onKeyDown={(event) => { if (event.key === 'Escape' && !event.defaultPrevented) { event.preventDefault(); if (threadMenuOpen || settingsOpen || modelMenuOpen || reasoningMenuOpen) { setThreadMenuOpen(false); setSettingsOpen(false); setModelMenuOpen(false); setReasoningMenuOpen(false) } else void closePanel() } }}>
    <header className="phoenix-head">
      <span className="orbit-icon-box phoenix-icon-box"><MessageSquareText aria-hidden/><span aria-label={available ? 'Phoenix available' : 'Phoenix unavailable'} data-available={available} className="phoenix-status-dot"/></span>
      <div className="min-w-0 flex-1">{editingTitle ? <input autoFocus aria-label="Conversation title" value={title} onChange={(event) => setTitle(event.target.value)} onBlur={() => void commitTitle()} onKeyDown={(event) => { if (event.key === 'Enter') event.currentTarget.blur(); if (event.key === 'Escape') { event.preventDefault(); setEditingTitle(false) } }} className="phoenix-title-input"/> : <h2 onClick={() => setEditingTitle(true)} title="Click to rename" className="phoenix-title">{title}</h2>}{sees ? <span data-phoenix-sees className="phoenix-meta phoenix-subtitle">Sees {sees}</span> : null}</div>
      {contextUsage !== undefined ? <span aria-label={contextLabel} title={contextLabel} className="phoenix-meta phoenix-ctx-meter"><span className="phoenix-ctx"><span style={{ width: `${contextUsage}%` }}/></span>{contextUsage}%</span> : null}
      <div className="phoenix-head-actions">
        <button type="button" aria-expanded={threadMenuOpen} aria-label="Switch Phoenix thread" title="Threads" onClick={() => { setThreadMenuOpen(!threadMenuOpen); setSettingsOpen(false) }} className="orbit-icon-btn"><MessagesSquare size={15}/></button>
        <button type="button" aria-expanded={settingsOpen} aria-label="Phoenix settings" title="Phoenix settings" onClick={() => { setSettingsOpen(!settingsOpen); setThreadMenuOpen(false) }} className="orbit-icon-btn"><Settings size={15}/></button>
        <Button data-visible-label variant="ghost" size="icon" className="size-11 min-w-11 sm:size-8 sm:min-w-8" aria-label="Close Phoenix panel" title="Close — ⌘J" onClick={() => void closePanel()}><X size={17}/></Button>
      </div>
    </header>
    {threadMenuOpen && <section aria-label="Phoenix threads" className="phoenix-menu"><div className="flex items-center justify-between px-2 py-1.5"><h3 className="text-[10px] font-bold uppercase tracking-[.14em] text-aurora-text-muted">Threads</h3><button type="button" onClick={startNewThread} className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[10.5px] font-bold text-aurora-accent-strong hover:bg-aurora-hover-bg"><span aria-hidden>+</span>New</button></div><div className="max-h-56 overflow-y-auto">{threadHistory.length === 0 ? <p className="px-2 py-5 text-center text-xs text-aurora-text-muted">No previous Phoenix threads</p> : threadHistory.map((thread) => <div key={thread.session_id} className="group/thread flex items-center rounded-lg hover:bg-aurora-hover-bg"><button type="button" aria-current={thread.session_id === sessionId ? 'true' : undefined} onClick={() => void switchThread(thread.session_id)} className="flex min-w-0 flex-1 items-center gap-2 rounded-lg px-2.5 py-2 text-left aria-[current=true]:bg-aurora-accent-pink/10"><span className="grid size-7 shrink-0 place-items-center rounded-lg border border-aurora-accent-pink/30 text-aurora-accent-pink"><PhoenixMark/></span><span className="min-w-0 flex-1 truncate text-xs font-semibold">{thread.title}</span></button><button type="button" aria-label={`Close ${thread.title}`} title="Close thread" disabled={sending && thread.session_id === sessionId} onClick={() => void closeThread(thread.session_id)} className="mr-1 grid size-7 place-items-center rounded-lg text-aurora-text-muted opacity-0 hover:bg-aurora-hover-bg hover:text-aurora-status-error group-hover/thread:opacity-100 focus-visible:opacity-100 disabled:opacity-30"><X size={13}/></button></div>)}</div></section>}
    {settingsOpen && <section aria-label="Phoenix settings menu" className="phoenix-menu p-3"><h3 className="mb-2 text-[10px] font-bold uppercase tracking-[.14em] text-aurora-text-muted">Phoenix settings</h3><div className="space-y-2 text-xs"><div className="flex justify-between gap-4"><span className="text-aurora-text-muted">Runtime</span><strong>{status?.service === 'agent-host' ? 'Labby agent host' : 'Container-local Codex'}</strong></div><div className="flex justify-between gap-4"><span className="text-aurora-text-muted">Labby MCP</span><strong className={status?.mcp?.configured ? 'text-aurora-status-success' : 'text-aurora-warn'}>{status?.mcp?.configured ? 'Connected' : 'Unavailable'}</strong></div><div className="flex justify-between gap-4"><span className="text-aurora-text-muted">Access</span><strong>{status?.service === 'agent-host' ? 'Asks before tools' : 'Read only'}</strong></div>{status?.service === 'agent-host' && <label className="flex flex-col gap-1"><span className="text-aurora-text-muted">Working folder on the host</span><Input aria-label="Working folder on the host" placeholder="/path/to/project" value={hostFolder} onChange={(event) => { setHostFolder(event.target.value); setAgentHostWorkingFolder(event.target.value) }}/></label>}</div>{canReadDiagnostics && <button type="button" aria-label="Read Phoenix diagnostics" disabled={loadingDiagnostics} onClick={() => void readDiagnostics()} className="mt-3 flex w-full items-center justify-center gap-1.5 rounded-lg border border-aurora-border-default bg-aurora-control-surface px-3 py-2 text-xs font-bold hover:border-aurora-accent-primary"><Activity size={13}/>{loadingDiagnostics ? 'Reading…' : 'Read diagnostics'}</button>}<PhoenixRuntimeSummary mcpConfigured={status?.mcp?.configured} protocol={status?.protocol?.schema} runtimeVersion={status?.protocol?.runtime_version} capabilities={advertisedCapabilities} unsupported={status?.capabilities?.unsupported}/><Link href="/settings/" onClick={() => setSettingsOpen(false)} className="mt-3 inline-flex w-full items-center justify-center gap-1.5 rounded-lg border border-aurora-border-default bg-aurora-control-surface px-3 py-2 text-xs font-bold text-aurora-text-primary hover:border-aurora-accent-primary"><Settings size={13}/>Open Labby settings</Link></section>}
    {connecting ? <div role="status" className="m-auto flex items-center gap-2 rounded-[11px] border border-aurora-accent-pink/30 bg-aurora-accent-pink/[.06] px-4 py-3 text-[11.5px] font-bold text-aurora-accent-pink"><span className="motion-safe:animate-pulse"><PhoenixMark/></span>Connecting to Phoenix</div> : available ? <>
      <div ref={scrollRef} role="log" aria-live="polite" className="aurora-scrollbar phoenix-chat">
        {messages.length === 0 && <p className="phoenix-meta">Attached to the container-local session. Ask a question, or start with a suggestion below.</p>}
        <PhoenixConversation messages={messages} events={events} copiedIndex={copiedIndex} onRetry={retryFrom} onCopy={(text, index) => { void copyMessage(text, index) }} onEdit={(index, text) => { setInput(text); setMessages(messages.slice(0, index)); setNewThreadOnSend(true) }}/>
        {approvals.map((approval) => <section key={approval.toolCallId} aria-label="Approval request" data-phoenix-approval="pending" className="phoenix-approval">
          <span className="phoenix-eyebrow">APPROVAL NEEDED</span>
          <span className="phoenix-approval-action">{approval.title}</span>
          {approval.detail && approval.detail !== approval.title ? <span className="phoenix-meta">{approval.detail}</span> : null}
          <div className="flex flex-wrap gap-1.5">{approval.options.map((option) => <Button key={option.id} type="button" size="sm" variant={option.kind === 'approve' ? 'default' : 'outline'} onClick={() => void answerApproval(approval, option.id)}>{option.label}</Button>)}</div>
        </section>)}
        {inputs.map((request) => <section key={request.requestId} aria-label="Agent question" data-phoenix-approval="question" className="phoenix-approval">
          <span className="phoenix-eyebrow">{request.url ? 'LINK TO OPEN' : 'QUESTION'}</span>
          <span className="phoenix-approval-action">{request.message}</span>
          {request.url
            ? <a href={request.url} target="_blank" rel="noopener noreferrer" className="phoenix-meta break-all underline">{request.url}</a>
            : <span className="phoenix-meta">Phoenix can't answer agent questions yet, so the turn waits until you decline it or stop the turn.</span>}
          <div className="flex flex-wrap gap-1.5">
            {request.url && <Button type="button" size="sm" onClick={() => void answerInput(request, 'accept')}>I opened it</Button>}
            <Button type="button" size="sm" variant="outline" onClick={() => void answerInput(request, 'decline')}>Decline</Button>
          </div>
        </section>)}
        {workflowNotice && <p role="status" className="phoenix-notice">{workflowNotice}</p>}
        {sending && <div role="status" className="flex shrink-0 items-center gap-[9px] text-aurora-accent-pink"><span className="motion-safe:animate-pulse"><PhoenixMark/></span><span className="text-[11.5px] font-bold">Working</span><span className="flex gap-[3px]">{[0, 1, 2].map((dot) => <span key={dot} className="size-1 rounded-full bg-aurora-accent-pink motion-safe:animate-[phoenixDot_1.1s_ease-in-out_infinite]" style={{ animationDelay: `${dot * .18}s` }}/>)}</span></div>}
      </div>
      <div aria-label="Suggested prompts" className="phoenix-suggest">{suggestions.map((suggestion) => <button key={suggestion} type="button" disabled={sending} onClick={() => void sendTurn(suggestion)} className="phoenix-chip">{suggestion}</button>)}</div>
      <form ref={composerRef} onSubmit={submit} className="phoenix-composer">
        {error && <p role="alert" className="text-xs text-aurora-status-error">{error}</p>}
        {agentChoices.live && agentChoices.error && !modelMenuOpen && <p role="alert" className="text-xs text-aurora-status-error">{agentChoices.error}</p>}
        {completions.length > 0 && <div role="listbox" aria-label={slashMatch ? 'Phoenix commands' : 'Phoenix mentions'} className="absolute inset-x-0 bottom-[calc(100%+8px)] z-30 max-h-[310px] overflow-y-auto rounded-xl border border-aurora-border-strong bg-aurora-panel-strong p-2 shadow-2xl"><div className="flex items-center justify-between px-2 py-1.5"><strong className="text-[10px] uppercase tracking-[.14em] text-aurora-text-muted">{slashMatch ? 'Commands' : 'Mentions'}</strong><span className="text-[10px] text-aurora-text-muted">↵ insert · esc dismiss</span></div>{completions.map(([value, detail, badge], index) => <button type="button" role="option" aria-selected={index === 0} key={value} onClick={() => insertCompletion(value)} className="flex w-full items-center gap-3 rounded-lg px-2.5 py-2 text-left hover:bg-aurora-hover-bg aria-[selected=true]:bg-aurora-accent-primary/10"><span className="grid size-7 shrink-0 place-items-center rounded-lg border border-aurora-accent-primary/40 text-aurora-accent-strong">{slashMatch ? <Terminal size={14}/> : badge === 'FOLDER' ? <Folder size={14}/> : badge === 'FILE' ? <File size={14}/> : <Bot size={14}/>}</span><span className="min-w-0 flex-1"><strong className="block truncate text-[12.5px]">{value}</strong><small className="block truncate text-[11px] text-aurora-text-muted">{detail}</small></span><span className="rounded-md border border-aurora-border-default px-2 py-1 text-[9px] font-bold tracking-wide text-aurora-text-muted">{badge}</span></button>)}</div>}
        {attachments.length > 0 && <div aria-label="Phoenix attachments" className="flex gap-1 overflow-x-auto">{attachments.map((attachment, index) => <button type="button" title="Remove attachment" key={`${attachment.name}-${index}`} onClick={() => setAttachments((current) => current.filter((_, itemIndex) => itemIndex !== index))} className="max-w-[150px] truncate rounded-md border border-aurora-accent-pink/30 bg-aurora-accent-pink/[.07] px-2 py-1 text-[9.5px] text-aurora-text-primary">{attachment.name} ×</button>)}</div>}
        <Textarea aria-label="Message Phoenix" value={input} onChange={(event) => setInput(event.target.value)} onPaste={(event) => { if (event.clipboardData.files.length) { event.preventDefault(); void addAttachments(event.clipboardData.files) } }} onKeyDown={(event) => { if (event.key === 'Escape' && completions.length) { event.preventDefault(); setInput((current) => current.replace(/(?:\/|@)[\w./-]*$/, '')) } else if (event.key === 'Enter' && !event.shiftKey) { event.preventDefault(); if (completions[0]) insertCompletion(completions[0][0]); else event.currentTarget.form?.requestSubmit() } }} placeholder={sending ? 'Message Phoenix while it works…' : 'Ask a follow-up, / for commands, @ for a server'}/>
        <div className="phoenix-composer-bar">
          <label title="Attach image or file" className="orbit-icon-btn"><Paperclip size={14}/><input aria-label="Attach image or file" type="file" accept="image/png,image/jpeg,image/webp,audio/mpeg,audio/wav,audio/mp4,audio/webm,text/*,application/json,application/javascript,application/xml,application/yaml,.md,.jsonl,.toml,.yaml,.yml,.ts,.tsx,.js,.jsx,.rs,.py,.go,.java,.kt,.sh,.sql,.graphql" multiple className="sr-only" onChange={(event) => { void addAttachments(event.target.files); event.currentTarget.value = '' }}/></label>
          <span className="phoenix-meta">{agentHost && newThreadOnSend ? 'New chat on send' : accessLabel}</span>
          {agentHost && models.length > 0 && <PhoenixAgentPicker agents={models} agent={model} choices={agentChoices} leavesChat={newThreadOnSend} composer={composerRef} open={modelMenuOpen} onOpenChange={setModelMenuOpen} onAgent={(agent) => { setModel(agent); setNewThreadOnSend(sessionId ? agentHost.agentOf(sessionId) !== agent : false) }}/>}
          {!agentHost && models.length > 0 && <><button type="button" aria-label="Choose Phoenix model" title={selectedModel?.displayName ?? 'Choose model'} aria-expanded={modelMenuOpen} onClick={() => { setModelMenuOpen(!modelMenuOpen); setReasoningMenuOpen(false) }} className="orbit-icon-btn text-[11px] font-extrabold">AI</button><button type="button" aria-label="Choose Phoenix reasoning" title={effort || 'Choose reasoning'} aria-expanded={reasoningMenuOpen} onClick={() => { setReasoningMenuOpen(!reasoningMenuOpen); setModelMenuOpen(false) }} className="orbit-icon-btn"><Brain size={14}/></button></>}
          {!agentHost && modelMenuOpen && <div role="menu" aria-label="Phoenix models" className="absolute bottom-9 right-10 z-40 w-64 rounded-xl border border-aurora-border-strong bg-aurora-panel-strong p-1.5 shadow-2xl">{models.map((entry) => <button type="button" role="menuitemradio" aria-checked={entry.model === model} key={entry.id} onClick={() => { setModel(entry.model); setEffort(entry.defaultReasoningEffort); setNewThreadOnSend(Boolean(sessionId)); setModelMenuOpen(false) }} className="flex w-full gap-3 rounded-lg px-3 py-2 text-left hover:bg-aurora-hover-bg aria-[checked=true]:bg-aurora-accent-pink/10"><span className="pt-0.5 text-sm font-extrabold">AI</span><span><strong className={entry.model === model ? 'text-aurora-accent-pink' : 'text-aurora-text-primary'}>{entry.displayName}</strong><small className="block text-[11px] text-aurora-text-muted">{entry.description}</small></span></button>)}</div>}
          {reasoningMenuOpen && <div role="menu" aria-label="Phoenix reasoning efforts" className="absolute bottom-9 right-0 z-40 w-56 rounded-xl border border-aurora-border-strong bg-aurora-panel-strong p-1.5 shadow-2xl">{selectedModel?.supportedReasoningEfforts.map((option) => <button type="button" role="menuitemradio" aria-checked={option.reasoningEffort === effort} key={option.reasoningEffort} onClick={() => { setEffort(option.reasoningEffort); setNewThreadOnSend(Boolean(sessionId)); setReasoningMenuOpen(false) }} className="block w-full rounded-lg px-3 py-2 text-left hover:bg-aurora-hover-bg aria-[checked=true]:bg-aurora-accent-pink/10"><strong className={option.reasoningEffort === effort ? 'text-aurora-accent-pink' : 'text-aurora-text-primary'}>{option.reasoningEffort}</strong><small className="block text-[11px] text-aurora-text-muted">{option.description}</small></button>)}</div>}
          {sending && canSteer && !newThreadOnSend && <button type="submit" data-variant="steer" aria-label="Steer Phoenix" disabled={(!input.trim() && attachments.length === 0) || steering} className="phoenix-send"><Send size={14}/></button>}
          {sending && canInterrupt ? <button type="button" className="phoenix-send" disabled={!sessionId || interrupting} aria-label={interrupting ? 'Stopping Phoenix' : 'Stop Phoenix'} onClick={() => void interruptTurn()}><Square size={12} fill="currentColor"/></button> : <button type="submit" className="phoenix-send" disabled={sending || (!input.trim() && attachments.length === 0)} aria-label="Send message"><ArrowUp size={16}/></button>}
        </div>
      </form>
    </> : <>
      <div className="phoenix-unavailable"><h3>Session execution is unavailable</h3><p>{error ?? 'Phoenix needs the container-local Codex App Server and its isolated account to be configured by an operator.'}</p><Link href="/agents" onClick={() => setOpen(false)} className="inline-flex items-center gap-1 self-start rounded-md py-1 text-xs font-semibold text-aurora-accent-strong hover:underline focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">View agents<ArrowUpRight size={13}/></Link></div>
      <div className="phoenix-composer"><p className="phoenix-meta">Messaging becomes available when the in-container service is connected.</p></div>
    </>}
  </aside>
}

export function ConsoleGlobalTools() {
  return <PhoenixAvailability/>
}
