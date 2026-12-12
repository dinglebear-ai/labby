'use client'

import { useCallback, useEffect, useState } from 'react'
import { Loader2, ShieldCheck } from 'lucide-react'

import { OrbitBadge, OrbitBanner, OrbitButton, type OrbitTone } from '@/components/orbit/orbit-page'
import { SettingsCard, SettingsRow, SettingsValue } from '@/components/settings/SettingsChrome'
import { doctorApi, type DoctorFinding, type DoctorReport, type Severity } from '@/lib/api/doctor-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { hasMockDataAuthMode, isStandaloneBearerAuthMode } from '@/lib/auth/auth-mode'
import { buildGatewaySettingsSnapshot } from '@/lib/dashboard/admin-insights'
import { useGateways } from '@/lib/hooks/use-gateways'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

const SEVERITY: Record<Severity, { label: string; tone: OrbitTone }> = {
  ok: { label: 'OK', tone: 'success' },
  warn: { label: 'Degraded', tone: 'warn' },
  fail: { label: 'Failed', tone: 'error' },
  error: { label: 'Error', tone: 'error' },
  unknown: { label: 'Unknown', tone: 'neutral' },
}

type Section = { title: string; report?: DoctorReport; error?: string }

function findingTitle(finding: DoctorFinding): string {
  return finding.check ?? finding.service ?? finding.category ?? 'Check'
}

function FindingRows({ section }: { section: Section }) {
  if (section.error) return <p role="alert" className="hs-alert">{section.title}: {section.error}</p>
  if (!section.report) return <SettingsNotReported>Running {section.title.toLowerCase()} checks…</SettingsNotReported>
  if (section.report.findings.length === 0) return <SettingsNotReported>No {section.title.toLowerCase()} checks were reported.</SettingsNotReported>
  return (
    <>
      {section.report.findings.map((finding, index) => (
        <SettingsRow
          key={`${findingTitle(finding)}-${index}`}
          label={findingTitle(finding)}
          description={finding.hint ? `${finding.message} ${finding.hint}` : finding.message}
          control={<OrbitBadge tone={SEVERITY[finding.severity].tone}>{SEVERITY[finding.severity].label}</OrbitBadge>}
        />
      ))}
    </>
  )
}

async function settle(title: string, run: Promise<DoctorReport>): Promise<Section> {
  try {
    return { title, report: await run }
  } catch (reason) {
    if (isAbortError(reason)) throw reason
    return { title, error: reason instanceof Error ? reason.message : 'check failed' }
  }
}

/**
 * Settings › Doctor: the prototype's check rows (system, auth and capability
 * health), the full audit, and the fleet posture and effective defaults.
 */
export function DoctorSettingsPage(): React.ReactElement {
  const { data: gateways, isLoading, error } = useGateways()
  const snapshot = gateways ? buildGatewaySettingsSnapshot(gateways, {
    hasStandaloneBearerAuth: isStandaloneBearerAuthMode(),
    hasMockData: hasMockDataAuthMode(),
  }) : null
  const unavailable = Boolean(error) || !snapshot

  const [sections, setSections] = useState<Section[]>([{ title: 'System' }, { title: 'Auth' }, { title: 'Capabilities' }])
  const [audit, setAudit] = useState<Section>()
  const [auditing, setAuditing] = useState(false)

  useEffect(() => {
    const controller = new AbortController()
    Promise.all([
      settle('System', doctorApi.systemChecks(controller.signal)),
      settle('Auth', doctorApi.authCheck(controller.signal)),
      settle('Capabilities', doctorApi.capabilityStatus(controller.signal)),
    ]).then((next) => { if (!controller.signal.aborted) setSections(next) }, () => undefined)
    return () => controller.abort()
  }, [])

  const runAudit = useCallback(async () => {
    setAuditing(true)
    setAudit({ title: 'Full audit' })
    setAudit(await settle('Full audit', doctorApi.auditFull()))
    setAuditing(false)
  }, [])

  const degraded = sections.find((section) => section.title === 'Capabilities')?.report?.findings.filter((finding) => finding.severity !== 'ok') ?? []
  const auditButton = (
    <OrbitButton tone="primary" icon={auditing ? <Loader2 className="animate-spin" /> : <ShieldCheck />} disabled={auditing} onClick={() => void runAudit()}>
      Run full audit
    </OrbitButton>
  )

  return (
    <>
      <SettingsPageHead actions={auditButton} />
      {degraded.length > 0 ? (
        <OrbitBanner title={`${degraded.length} ${degraded.length === 1 ? 'capability' : 'capabilities'} degraded.`}>
          {degraded.slice(0, 3).map((finding) => `${findingTitle(finding)}: ${finding.message}`).join(' · ')}
        </OrbitBanner>
      ) : null}
      <h2 className="sr-only">Doctor</h2>

      <SettingsCard title="Checks">
        {sections.map((section) => <FindingRows key={section.title} section={section} />)}
        <SettingsRow
          label="Full audit"
          description="Runs every check and reports each finding."
          control={<OrbitButton disabled={auditing} onClick={() => void runAudit()}>Run audit</OrbitButton>}
        />
      </SettingsCard>

      {audit ? <SettingsCard title="Full audit"><FindingRows section={audit} /></SettingsCard> : null}

      <SettingsCard title="Fleet posture" description="Control-plane posture and effective defaults for the server fleet.">
        {isLoading ? (
          <SettingsNotReported>Loading servers…</SettingsNotReported>
        ) : unavailable ? (
          <p role="alert" className="hs-alert">Failed to load settings because the server list is unavailable.</p>
        ) : (
          <>
            <SettingsRow label="Auth mode" description="How the web UI authenticates control-plane requests." control={<SettingsValue>{snapshot.authModeLabel}</SettingsValue>} />
            <SettingsRow label="Runtime" description="Current environment mode exposed to the admin UI." control={<SettingsValue>{snapshot.runtimeLabel}</SettingsValue>} />
            <SettingsRow label="Server reachability" description="Servers currently connected." control={<SettingsValue>{snapshot.connectedGateways} of {snapshot.totalGateways}</SettingsValue>} />
            <SettingsRow label="Disconnected" description="Servers that currently need operator attention." control={<OrbitBadge tone={snapshot.disconnectedGateways > 0 ? 'error' : 'success'}>{String(snapshot.disconnectedGateways)}</OrbitBadge>} />
            <SettingsRow label="Warnings" description="Warnings across all configured servers." control={<OrbitBadge tone={snapshot.warningCount > 0 ? 'warn' : 'success'}>{String(snapshot.warningCount)}</OrbitBadge>} />
            <SettingsRow label="Protected upstreams" description="Servers that require bearer-token env wiring." control={<SettingsValue>{snapshot.bearerTokenGateways} servers</SettingsValue>} />
            <SettingsRow label="Proxy resources enabled" description="Servers whose resources Labby proxies." control={<SettingsValue>{snapshot.proxyResourceGateways} servers</SettingsValue>} />
            <SettingsNotReported>Code Mode is managed on the Servers page. Other global defaults are shown as effective posture until their write APIs exist.</SettingsNotReported>
          </>
        )}
      </SettingsCard>
    </>
  )
}
