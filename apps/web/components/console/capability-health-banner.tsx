'use client'

import { useCallback, useMemo } from 'react'
import Link from 'next/link'
import useSWR from 'swr'
import { AlertTriangle, RefreshCw } from 'lucide-react'

import { useMayOpenPage } from '@/components/auth/page-access'
import { doctorApi, type DoctorFinding } from '@/lib/api/doctor-client'

const REFRESH_MS = 60_000

/** Degraded capability findings, polled once a minute and shared by the banner and the dock's Settings pip. */
export function useDegradedCapabilities(): { degraded: DoctorFinding[]; error?: string; refresh: () => void } {
  const status = useSWR('orbit-capability-status', () => doctorApi.capabilityStatus(), { refreshInterval: REFRESH_MS, shouldRetryOnError: false })
  const degraded = useMemo(() => (status.data?.findings ?? []).filter((finding) => finding.severity !== 'ok'), [status.data])
  const error = status.error ? (status.error instanceof Error ? status.error.message : 'capability health request failed') : undefined
  const refresh = useCallback(() => { void status.mutate() }, [status])
  return { degraded, error, refresh }
}

export function CapabilityHealthBanner(): React.ReactElement | null {
  const { degraded, error, refresh } = useDegradedCapabilities()
  const mayOpen = useMayOpenPage()

  if (!error && degraded.length === 0) return null

  const title = error
    ? 'Capability health is unavailable'
    : `Labby is running with ${degraded.length} degraded ${degraded.length === 1 ? 'capability' : 'capabilities'}`
  const details = error
    ? [`Labby could not verify which features are degraded: ${error}`]
    : degraded.slice(0, 3).map((finding) =>
        finding.check ? `${finding.check}: ${finding.message}` : finding.message,
      )

  return (
    <section
      role="status"
      aria-live="polite"
      data-capability-health="degraded"
      style={{
        width: '100%',
        border: '1px solid color-mix(in srgb, var(--aurora-warn) 48%, var(--aurora-border-default))',
        borderRadius: 'var(--radius-2)',
        background: 'color-mix(in srgb, var(--aurora-warn) 7%, var(--aurora-panel-strong))',
        color: 'var(--aurora-text-primary)',
        padding: '10px 12px',
        display: 'flex',
        alignItems: 'flex-start',
        gap: 10,
      }}
    >
      <AlertTriangle size={16} style={{ color: 'var(--aurora-warn)', flexShrink: 0, marginTop: 1 }} />
      <div style={{ minWidth: 0, flex: 1 }}>
        <div style={{ fontSize: 12, fontWeight: 700 }}>{title}</div>
        <div style={{ marginTop: 3, fontSize: 11.5, lineHeight: 1.45, color: 'var(--aurora-text-muted)' }}>
          {details.join(' · ')}
          {degraded.length > 3 ? ` · +${degraded.length - 3} more` : ''}
        </div>
        <div style={{ marginTop: 6, display: 'flex', alignItems: 'center', gap: 10, fontSize: 11.5 }}>
          {mayOpen('/settings/doctor') ? (
            <Link href="/settings/doctor" style={{ color: 'var(--aurora-accent-primary)', fontWeight: 650 }}>
              Open Doctor
            </Link>
          ) : null}
          <button
            type="button"
            onClick={refresh}
            aria-label="Refresh capability health"
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: 4,
              border: 0,
              padding: 0,
              background: 'transparent',
              color: 'var(--aurora-text-muted)',
              cursor: 'pointer',
              font: 'inherit',
            }}
          >
            <RefreshCw size={11} /> refresh
          </button>
        </div>
      </div>
    </section>
  )
}
