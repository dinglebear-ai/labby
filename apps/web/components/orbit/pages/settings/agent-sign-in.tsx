'use client'

import { useEffect, useRef, useState } from 'react'
import { CircleAlert, Copy, ExternalLink, Loader2 } from 'lucide-react'

import { OrbitButton } from '@/components/orbit/orbit-page'
import { SETTINGS_CONTROL_STYLE, SettingsRow } from '@/components/settings/SettingsChrome'
import { Input } from '@/components/ui/input'
import { AgentAccountsApiError, finishAgentSignIn, isDroppedCall, type AgentAccount, type AgentSignIn, type SignInTarget } from '@/lib/api/agent-accounts-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { getErrorMessage } from '@/lib/utils'

/** Between two waits, should the server answer one at once. */
const WAIT_PAUSE_MS = 1000

const pause = (signal: AbortSignal) => new Promise<void>((resolve) => {
  const timer = setTimeout(resolve, WAIT_PAUSE_MS)
  signal.addEventListener('abort', () => { clearTimeout(timer); resolve() }, { once: true })
})

/** The link must be one a browser opens as a page, whatever the server said. */
const isPage = (url: string): boolean => url.startsWith('https://')

interface AgentSignInStepsProps {
  signIn: AgentSignIn
  agentName: string
  /** The device it is on, if not this gateway. */
  device?: SignInTarget
  onDone: (account: AgentAccount) => void
  /** The sign-in is over without an account. */
  onFailed: (message: string) => void
  onCancel: () => void
}

/** The steps of one sign-in: open the page, then bring its code here or type ours there. */
export function AgentSignInSteps({ signIn, agentName, device, onDone, onFailed, onCancel }: AgentSignInStepsProps): React.ReactElement {
  const [hasCode, setHasCode] = useState(false)
  // Codex takes the address its page ended on, where Claude takes a code.
  const wanted = signIn.provider === 'codex' ? 'address' : 'code'
  // There is nothing to wait for until that is here.
  const [waiting, setWaiting] = useState(!signIn.needs_code)
  const [error, setError] = useState<string>()
  const [copied, setCopied] = useState<string>()
  const code = useRef<HTMLInputElement>(null)
  const link = useRef<HTMLAnchorElement>(null)
  const stop = useRef<AbortController>(null)
  const answers = useRef({ onDone, onFailed })
  useEffect(() => { answers.current = { onDone, onFailed } })

  // The steps can open below what was clicked.
  useEffect(() => link.current?.focus(), [])

  async function follow(signal: AbortSignal, first?: string): Promise<void> {
    let typed = first
    try {
      while (!signal.aborted) {
        const answer = await finishAgentSignIn(signIn.sign_in_id, typed, signal, device).catch((reason: unknown) => {
          // A phone drops the call when the other page opens. The server still
          // waits, and says how the sign-in went when it is asked again.
          if (isDroppedCall(reason) && Date.now() < Date.parse(signIn.expires_at)) return { status: 'waiting' as const, dropped: true }
          throw reason
        })
        if (signal.aborted) return
        if (answer.status === 'done') return answers.current.onDone(answer.account)
        if (signIn.needs_code && !('dropped' in answer)) {
          setError(`${agentName} has not answered. Paste the ${wanted} again.`)
          setWaiting(false)
          return
        }
        typed = undefined
        await pause(signal)
      }
    } catch (reason) {
      if (signal.aborted || isAbortError(reason)) return
      const message = getErrorMessage(reason, 'The sign-in did not work. Start it again.')
      if (signIn.needs_code && reason instanceof AgentAccountsApiError && ['invalid_param', 'conflict'].includes(reason.code ?? '')) {
        setError(message)
        setWaiting(false)
      } else answers.current.onFailed(message)
    }
  }

  useEffect(() => {
    const controller = new AbortController()
    stop.current = controller
    if (!signIn.needs_code) void follow(controller.signal)
    return () => controller.abort()
    // eslint-disable-next-line react-hooks/exhaustive-deps -- one run per sign-in; the callbacks are read through a ref
  }, [signIn.sign_in_id])

  function finish(event: React.FormEvent): void {
    event.preventDefault()
    const typed = code.current?.value.trim() ?? ''
    if (waiting || !typed || !stop.current) return
    if (code.current) code.current.value = ''
    setHasCode(false)
    setError(undefined)
    setWaiting(true)
    void follow(stop.current.signal, typed)
  }

  async function copy(text: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(text)
      setCopied('Copied.')
    } catch {
      setCopied('Could not copy. Select and copy it instead.')
    }
  }

  return (
    <form onSubmit={finish}>
      <SettingsRow
        layout="stacked"
        label={`1. Sign in to ${agentName}`}
        description={!signIn.needs_code ? 'Open the page and sign in there.'
          : wanted === 'address' ? 'Allow Labby to use your plan on the page that opens. Your browser then ends on a page that does not load, which is right.'
          : 'Approve access on the page that opens. It then shows a code.'}
        control={isPage(signIn.url)
          ? <a ref={link} className="orbit-btn orbit-btn-primary w-fit" href={signIn.url} target="_blank" rel="noopener noreferrer"><ExternalLink aria-hidden="true" />Open the {agentName} page</a>
          : <code className="hs-value">{signIn.url}</code>}
      />
      {signIn.needs_code ? (
        <SettingsRow
          layout="stacked"
          label={`2. Paste the ${wanted}`}
          htmlFor="agent-sign-in-code"
          description={wanted === 'address'
            ? <>Copy the whole address of that page from the address bar. It starts with <code>http://127.0.0.1:1455/auth/callback</code>. Labby uses it once and does not keep it.</>
            : 'Copy the whole code from the page. Labby uses it once and does not keep it.'}
          control={<Input id="agent-sign-in-code" ref={code} style={SETTINGS_CONTROL_STYLE} type="password" autoComplete="off" spellCheck={false} disabled={waiting} onChange={(event) => { setHasCode(event.target.value.trim() !== ''); setError(undefined) }} />}
        />
      ) : (
        <SettingsRow
          layout="stacked"
          label="2. Type this code there"
          description="Only type it on the page you just opened."
          control={
            <>
              <code className="hs-value" style={{ width: 'fit-content', fontSize: 22, fontWeight: 600, letterSpacing: '.12em', color: 'var(--aurora-text-primary)' }}>{signIn.user_code}</code>
              <OrbitButton className="w-fit" icon={<Copy aria-hidden="true" />} onClick={() => void copy(signIn.user_code ?? '')}>Copy code</OrbitButton>
              {copied ? <span role="status" className="text-xs text-aurora-text-muted">{copied}</span> : null}
            </>
          }
        />
      )}
      {error ? <p role="alert" className="hs-result"><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{error}</p> : null}
      <SettingsRow
        control={
          <>
            {waiting ? <span role="status" className="inline-flex items-center gap-2 text-xs text-aurora-text-muted"><Loader2 aria-hidden="true" className="size-4 motion-safe:animate-spin" />{signIn.needs_code ? `Checking the ${wanted}…` : 'Waiting for you to approve it…'}</span> : null}
            <OrbitButton onClick={onCancel}>Cancel</OrbitButton>
            {signIn.needs_code ? <OrbitButton type="submit" tone="primary" disabled={waiting || !hasCode}>Finish</OrbitButton> : null}
          </>
        }
      />
    </form>
  )
}
