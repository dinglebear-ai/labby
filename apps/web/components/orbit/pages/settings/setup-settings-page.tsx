'use client'

import { useCallback, useEffect, useState } from 'react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitButton } from '@/components/orbit/orbit-page'
import { FIRST_USE_TASKS, FirstUseReadiness } from '@/components/settings/FirstUseReadiness'
import { SettingsCard, SettingsRow, SettingsValue } from '@/components/settings/SettingsChrome'
import { isAbortError } from '@/lib/api/service-action-client'
import { setupApi, type CommitOutcome, type SetupSnapshot } from '@/lib/api/setup-client'
import { READINESS_CHECKS } from '@/lib/settings/readiness'
import { SettingsPageHead } from './settings-nav'
import { useReadinessState } from './use-readiness'

type Pending = 'commit' | 'finalize' | null

const CONFIRM: Record<Exclude<Pending, null>, { title: string; description: string; label: string }> = {
  commit: { title: 'Save the setup?', description: 'Labby checks the setup, then puts your changes from .env.draft into .env. It keeps a copy of the old file.', label: 'Save setup' },
  finalize: { title: 'Finalize setup?', description: 'This is the last step of labby setup. It checks everything, then puts .env.draft into .env, as Save does.', label: 'Finalize' },
}

function describeOutcome(outcome: CommitOutcome): string {
  if (outcome.ok === false) return `Nothing was saved, because only ${outcome.audit_pass_count} of ${outcome.audit_total_count} checks passed.`
  return `${outcome.written} entr${outcome.written === 1 ? 'y' : 'ies'} written · audit ${outcome.audit_pass_count}/${outcome.audit_total_count}${outcome.backup_path ? ` · backup ${outcome.backup_path}` : ''}`
}

/** Settings › Setup: the first-use steps, the setup draft, and commit and finalize. */
export function SetupSettingsPage(): React.ReactElement {
  const readiness = useReadinessState()
  const [snapshot, setSnapshot] = useState<SetupSnapshot>()
  const [loadError, setLoadError] = useState<string>()
  const [pending, setPending] = useState<Pending>(null)
  const [busy, setBusy] = useState(false)
  const [actionError, setActionError] = useState<{ title: string; detail: string }>()
  const [result, setResult] = useState<string>()

  const load = useCallback((signal?: AbortSignal) => {
    setupApi.state(signal).then((next) => { if (!signal?.aborted) { setSnapshot(next); setLoadError(undefined) } }, (reason: unknown) => {
      if (signal?.aborted || isAbortError(reason)) return
      setLoadError(reason instanceof Error ? reason.message : 'Setup state is unavailable.')
    })
  }, [])

  useEffect(() => {
    const controller = new AbortController()
    load(controller.signal)
    return () => controller.abort()
  }, [load])

  async function confirm(): Promise<void> {
    if (!pending) return
    setBusy(true)
    setActionError(undefined)
    try {
      const outcome = pending === 'commit' ? await setupApi.draftCommit() : await setupApi.finalize()
      setResult(describeOutcome(outcome))
      setPending(null)
      load()
    } catch (reason) {
      setActionError({ title: `${CONFIRM[pending].label} failed`, detail: reason instanceof Error ? reason.message : 'Labby said no to this.' })
    } finally {
      setBusy(false)
    }
  }

  const firstOpen = readiness && READINESS_CHECKS.find((name) => {
    const status = readiness.checks.find((check) => check.check === name)?.status
    return status !== 'verified' && status !== 'deferred'
  })

  return (
    <>
      <SettingsPageHead />
      {readiness ? (
        <ol className="hs-steps" aria-label="First-use steps">
          {READINESS_CHECKS.map((name, index) => {
            const status = readiness.checks.find((check) => check.check === name)?.status
            const done = status === 'verified' || status === 'deferred'
            return (
              <li key={name} className={`hs-step${done ? ' hs-step-done' : name === firstOpen ? ' hs-step-now' : ''}`}>
                <span className="hs-step-n" aria-hidden="true">{done ? '✓' : index + 1}</span>
                <span className="hs-step-title">{FIRST_USE_TASKS[name].label}</span>
                <span className="hs-step-meta">{status === 'deferred' ? 'Deferred' : status === 'needs_recheck' ? 'Check again' : done ? 'Verified' : 'Pending'}</span>
              </li>
            )
          })}
        </ol>
      ) : null}
      <SettingsCard title="Draft">
        {loadError ? <p role="alert" className="hs-alert">{loadError}</p> : null}
        <SettingsRow
          label="Draft"
          description="Uncommitted setup changes."
          control={<SettingsValue>{!snapshot ? 'Not reported' : snapshot.has_draft ? `${snapshot.draft_entry_count} change${snapshot.draft_entry_count === 1 ? '' : 's'}` : 'No draft'}</SettingsValue>}
        />
        <SettingsRow
          label="Readiness"
          description="First-use checks. Applications can be deferred."
          control={readiness ? <OrbitBadge tone={readiness.ready ? 'success' : 'warn'}>{readiness.ready ? 'OK' : 'Review'}</OrbitBadge> : <SettingsValue>Not reported</SettingsValue>}
        />
        <SettingsRow
          label="Save setup"
          description="Checks the setup and puts your changes from .env.draft into .env."
          control={<OrbitButton disabled={!snapshot?.has_draft || busy} onClick={() => { setActionError(undefined); setPending('commit') }}>Commit</OrbitButton>}
        />
        <SettingsRow
          label="Finalize"
          description="The last step of labby setup; the same write as Commit."
          control={<OrbitButton disabled={!snapshot?.has_draft || busy} onClick={() => { setActionError(undefined); setPending('finalize') }}>Finalize</OrbitButton>}
        />
        {result ? <p role="status" className="hs-not-reported">{result}</p> : null}
      </SettingsCard>
      <FirstUseReadiness />
      <ActionConfirmationDialog
        open={pending !== null}
        title={pending ? CONFIRM[pending].title : ''}
        description={pending ? CONFIRM[pending].description : ''}
        confirmLabel={pending ? CONFIRM[pending].label : ''}
        busy={busy}
        error={actionError}
        onOpenChange={(open) => { if (!open) setPending(null) }}
        onConfirm={() => void confirm()}
      />
    </>
  )
}
