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
  warn: { label: 'Needs attention', tone: 'warn' },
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

  const [sections, setSections] = useState<Section[]>([{ title: 'System' }, { title: 'Sign-in' }, { title: 'Features' }])
  const [audit, setAudit] = useState<Section>()
  const [auditing, setAuditing] = useState(false)

  useEffect(() => {
    const controller = new AbortController()
    Promise.all([
      settle('System', doctorApi.systemChecks(controller.signal)),
      settle('Sign-in', doctorApi.authCheck(controller.signal)),
      settle('Features', doctorApi.capabilityStatus(controller.signal)),
    ]).then((next) => { if (!controller.signal.aborted) setSections(next) }, () => undefined)
    return () => controller.abort()
  }, [])

  const runAudit = useCallback(async () => {
    setAuditing(true)
    setAudit({ title: 'Check everything' })
    setAudit(await settle('Check everything', doctorApi.auditFull()))
    setAuditing(false)
  }, [])

  const degraded = sections.find((section) => section.title === 'Features')?.report?.findings.filter((finding) => finding.severity !== 'ok') ?? []
  const auditButton = (
    <OrbitButton tone="primary" icon={auditing ? <Loader2 className="animate-spin" /> : <ShieldCheck />} disabled={auditing} onClick={() => void runAudit()}>
      Check everything
    </OrbitButton>
  )

  return (
    <>
      <SettingsPageHead actions={auditButton} />
      {degraded.length > 0 ? (
        <OrbitBanner title={`${degraded.length} ${degraded.length === 1 ? 'feature needs' : 'features need'} attention.`}>
          {degraded.slice(0, 3).map((finding) => `${findingTitle(finding)}: ${finding.message}`).join(' · ')}
        </OrbitBanner>
      ) : null}
      <h2 className="sr-only">Doctor</h2>

      <SettingsCard title="Checks">
        {sections.map((section) => <FindingRows key={section.title} section={section} />)}
        <SettingsRow
          label="Check everything"
          description="Runs every check and reports each finding."
          control={<OrbitButton disabled={auditing} onClick={() => void runAudit()}>Check now</OrbitButton>}
        />
      </SettingsCard>

      {audit ? <SettingsCard title="Check everything"><FindingRows section={audit} /></SettingsCard> : null}

      <SettingsCard title="How everything is doing" description="Your servers and how they are set up.">
        {isLoading ? (
          <SettingsNotReported>Loading servers…</SettingsNotReported>
        ) : unavailable ? (
          <p role="alert" className="hs-alert">These could not be loaded, because the list of servers is not available.</p>
        ) : (
          <>
            <SettingsRow label="Way of signing in" description="How this page signs in to Labby." control={<SettingsValue>{snapshot.authModeLabel}</SettingsValue>} />
            <SettingsRow label="Kind of Labby" description="Whether this is a real Labby or a demo." control={<SettingsValue>{snapshot.runtimeLabel}</SettingsValue>} />
            <SettingsRow label="Servers connected" description="How many servers answer right now." control={<SettingsValue>{snapshot.connectedGateways} of {snapshot.totalGateways}</SettingsValue>} />
            <SettingsRow label="Offline" description="Servers that don't answer." control={<OrbitBadge tone={snapshot.disconnectedGateways > 0 ? 'error' : 'success'}>{String(snapshot.disconnectedGateways)}</OrbitBadge>} />
            <SettingsRow label="Warnings" description="Warnings of all servers." control={<OrbitBadge tone={snapshot.warningCount > 0 ? 'warn' : 'success'}>{String(snapshot.warningCount)}</OrbitBadge>} />
            <SettingsRow label="Protected servers" description="Servers that need an access token." control={<SettingsValue>{snapshot.bearerTokenGateways} servers</SettingsValue>} />
            <SettingsRow label="Share their resources" description="Servers whose resources your apps can read." control={<SettingsValue>{snapshot.proxyResourceGateways} servers</SettingsValue>} />
            <SettingsNotReported>Turn Code Mode on or off on the Servers page.</SettingsNotReported>
          </>
        )}
      </SettingsCard>
    </>
  )
}
