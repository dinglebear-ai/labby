'use client'

import * as React from 'react'
import Link from 'next/link'
import { CheckCircle2, FileCode2, Loader2, PanelBottom } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { CodeModeHeaderToggle } from '@/components/gateway/code-mode-toggle'
import { CodeModeSearchSettings } from '@/components/gateway/code-mode-search-settings'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitPageHead } from '@/components/orbit/orbit-page'
import { snippetsApi } from '@/lib/api/snippets-client'
import { useGatewayCodeModeConfig } from '@/lib/hooks/use-gateways'
import { dropKeptDraft, readKeptDraft, useKeptDraft } from '@/lib/hooks/use-kept-draft'
import { getErrorMessage } from '@/lib/utils'

type Script = { name: string; body: string }

const STARTER: Script = { name: 'scratch', body: 'async () => {\n  return { ok: true }\n}' }
const DRAFT_KEY = 'code-mode-script'
const sameScript = (left: Script, right: Script) => left.name === right.name && left.body === right.body

type Outcome = { tone: 'success' | 'error' | 'accent'; status: string; meta: string; output: string }

const IDLE: Outcome = {
  tone: 'accent',
  status: 'Ready',
  meta: 'Not checked yet',
  output: '// Check validates this script as a snippet body.\n// Running an unsaved script from the browser is not available yet:\n// save it as a snippet, then run it from Snippets.',
}

/**
 * The prototype's Code Mode page: a script editor beside its result. The
 * browser can validate a script and save it as a snippet; Code Mode itself is
 * switched on and tuned with the existing settings controls.
 */
export function CodeModePage() {
  const { data: config } = useGatewayCodeModeConfig()
  const [script, setScript] = React.useState<Script>(() => readKeptDraft<Script>(DRAFT_KEY) ?? STARTER)
  const [saved, setSaved] = React.useState(STARTER)
  const { name, body } = script
  const [busy, setBusy] = React.useState<'check' | 'save' | null>(null)
  const shell = useOptionalConsoleShell()
  const [outcome, setOutcome] = React.useState<Outcome>(IDLE)
  const trimmed = name.trim()
  useKeptDraft(DRAFT_KEY, sameScript(script, saved) ? null : script)

  const check = async () => {
    setBusy('check')
    const started = performance.now()
    try {
      const result = await snippetsApi.validate(trimmed, body)
      setOutcome({ tone: result.valid ? 'success' : 'error', status: result.valid ? 'Valid' : 'Invalid', meta: `snippets.validate · ${Math.round(performance.now() - started)} ms`, output: JSON.stringify(result, null, 2) })
    } catch (cause) {
      setOutcome({ tone: 'error', status: 'Failed', meta: 'snippets.validate', output: getErrorMessage(cause, 'Validation failed') })
    } finally {
      setBusy(null)
    }
  }

  const save = async () => {
    setBusy('save')
    try {
      await snippetsApi.validate(trimmed, body)
      const created = await snippetsApi.create({ name: trimmed, body })
      setSaved(script)
      // The page may have been left meanwhile, with this script kept for the next visit.
      const kept = readKeptDraft<Script>(DRAFT_KEY)
      if (kept && sameScript(kept, script)) dropKeptDraft(DRAFT_KEY)
      toast.success(`Saved as snippet ${created.name}`)
      setOutcome({ tone: 'success', status: 'Saved', meta: 'snippets.create', output: JSON.stringify(created, null, 2) })
    } catch (cause) {
      const message = getErrorMessage(cause, 'Could not save the snippet')
      toast.error(message)
      setOutcome({ tone: 'error', status: 'Failed', meta: 'snippets.create', output: message })
    } finally {
      setBusy(null)
    }
  }

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway' }, { label: 'Code Mode' }]} />
      <div className="orbit-page" data-orbit-gateway data-code-mode-page>
        <OrbitPageHead
          eyebrow="Gateway"
          title="Code Mode"
          sub="Script every server, skill and snippet from one sandbox. Save a good run as a snippet."
          badge={config ? { tone: config.enabled ? 'success' : 'neutral', label: config.enabled ? 'Enabled' : 'Disabled' } : undefined}
          actions={<>
            <CodeModeHeaderToggle />
            {shell ? <OrbitButton icon={<PanelBottom />} onClick={() => { shell.setLogsTab('code'); shell.setLogsOpen(true) }}>Open in dock</OrbitButton> : null}
            <OrbitButton tone="primary" icon={busy === 'save' ? <Loader2 className="animate-spin" /> : <FileCode2 />} disabled={busy !== null || !trimmed || !body.trim()} onClick={() => void save()}>Save as snippet</OrbitButton>
          </>}
        />
        {config && !config.enabled ? <OrbitBanner title="Code Mode is disabled.">Callers cannot script tools until it is enabled with the switch above.</OrbitBanner> : null}

        <div className="gw-code">
          <section className="orbit-card gw-code-card" aria-label="Script">
            <div className="gw-code-head">
              <span className="gw-eyebrow">Script</span>
              <OrbitBadge tone="protocol">JavaScript</OrbitBadge>
              <label className="gw-code-name"><span className="sr-only">Snippet name</span><input aria-label="Snippet name" value={name} onChange={(event) => setScript({ ...script, name: event.target.value })} spellCheck={false} /></label>
              <OrbitButton tone="primary" icon={busy === 'check' ? <Loader2 className="animate-spin" /> : <CheckCircle2 />} disabled={busy !== null || !trimmed || !body.trim()} onClick={() => void check()}>Check</OrbitButton>
            </div>
            <textarea className="gw-editor" aria-label="Code Mode script" spellCheck={false} value={body} onChange={(event) => setScript({ ...script, body: event.target.value })} />
          </section>
          <section className="orbit-card gw-code-card" aria-label="Result">
            <div className="gw-code-head">
              <span className="gw-eyebrow">Result</span>
              <OrbitBadge tone={outcome.tone}>{outcome.status}</OrbitBadge>
              <span className="gw-meta" style={{ marginLeft: 'auto' }}>{outcome.meta}</span>
            </div>
            <pre className="gw-editor gw-editor-out">{outcome.output}</pre>
          </section>
        </div>

        <CodeModeSearchSettings />
        <p className="gw-meta">Saved snippets run, replay and keep history in <Link className="text-aurora-accent-strong hover:underline" href="/snippets">Snippets</Link>.</p>
      </div>
    </>
  )
}
