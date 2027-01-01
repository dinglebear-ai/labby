'use client'

import { useCallback, useEffect, useState } from 'react'

import { AppHeader } from '@/components/app-header'
import { OrbitBanner, OrbitButton, OrbitPageHead } from '@/components/orbit/orbit-page'
import { StashError, answerApproval, getApproval } from '@/lib/stash/client'
import type { StashApproval } from '@/lib/stash/types'
import { getErrorMessage } from '@/lib/utils'

const ANSWERED = {
  approved: { title: 'Approved', next: 'Go back to your agent and tell it to try again. The approval works once, within 15 minutes.' },
  declined: { title: 'Declined', next: 'Nothing was done. You can close this page.' },
} as const

/** What an agent asks the signed-in person, when its app could not show Labby's question. */
export function ApprovePage({ id }: { id: string }) {
  const [approval, setApproval] = useState<StashApproval | null>(null)
  const [error, setError] = useState<unknown>(null)
  const [sending, setSending] = useState(false)

  const load = useCallback(async (signal?: AbortSignal) => {
    try {
      const found = await getApproval(id, signal)
      if (signal?.aborted) return
      setApproval(found)
      setError(null)
    } catch (caught) {
      if (!signal?.aborted) setError(caught)
    }
  }, [id])

  useEffect(() => {
    if (!id) return
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [id, load])

  const answer = async (approve: boolean) => {
    setSending(true)
    try {
      setApproval(await answerApproval(id, approve))
      setError(null)
    } catch (caught) {
      setError(caught)
    } finally {
      setSending(false)
    }
  }

  const gone = !id || (error instanceof StashError && error.status === 404)
  const answered = approval && approval.state !== 'waiting' ? ANSWERED[approval.state] : null

  return <>
    <AppHeader breadcrumbs={[{ label: 'Approve' }]} />
    <div className="orbit-page" data-approve-page>
      <OrbitPageHead eyebrow="Your agent asks" title={answered?.title ?? 'Approve this?'} sub={answered ? undefined : 'The app your agent runs in could not show you this question, so Labby asks it here.'} />
      {gone
        ? <OrbitBanner title="There is nothing to approve here.">The request ended, was already used, or was meant for another account. Ask your agent to try again for a new link.</OrbitBanner>
        : error
          ? <div role="alert" className="orbit-banner ws-alert"><span><b>{approval ? 'Your answer was not saved.' : 'The request could not be loaded.'}</b> <span className="orbit-muted">{getErrorMessage(error, 'Try again.')}</span></span>{approval ? null : <span className="orbit-banner-action"><OrbitButton onClick={() => void load()}>Retry</OrbitButton></span>}</div>
          : null}
      {approval && !gone
        ? <section className="orbit-card" aria-label="Request">
            <div style={{ padding: 18 }}>
              <p style={{ margin: '0 0 16px', fontSize: 15, lineHeight: 1.5, overflowWrap: 'anywhere', whiteSpace: 'pre-wrap' }}>{approval.question}</p>
              {answered
                ? <p role="status" className="orbit-muted" style={{ margin: 0, lineHeight: 1.5 }}>{answered.next}</p>
                : <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
                    <OrbitButton tone="primary" disabled={sending} onClick={() => void answer(true)}>Approve</OrbitButton>
                    <OrbitButton disabled={sending} onClick={() => void answer(false)}>Decline</OrbitButton>
                  </div>}
            </div>
          </section>
        : !gone && !error ? <p role="status" className="orbit-muted">Loading the request…</p> : null}
    </div>
  </>
}
