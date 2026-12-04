'use client'

import * as React from 'react'
import { useRouter } from 'next/navigation'
import { Bell, Server, ShieldCheck } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { doctorApi, type DoctorFinding } from '@/lib/api/doctor-client'
import { listNotifications, type LabbyNotification } from '@/lib/api/notifications-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { useBrowserSession } from '@/lib/auth/session'
import { formatUiRelativeTime } from '@/lib/format-ui-time'
import { useGateways } from '@/lib/hooks/use-gateways'
import { useGatewayNotifications } from '@/lib/notification-acknowledgements'
import { gatewaysNeedingAttention, type GatewayAttention } from './attention-model'

type Chip = 'all' | 'offline' | 'degraded' | 'review'

export type AttentionItem = {
  id: string
  title: string
  detail: string
  space: string
  severity: { label: string; tone: OrbitTone; chip: Exclude<Chip, 'all'> }
  /** Epoch ms the item started, when the source reports one. */
  since?: number
  href: string
  kind: 'server' | 'capability' | 'event'
}

export function gatewayAttentionItem({ gateway, operational }: GatewayAttention): AttentionItem {
  const offline = operational.kind === 'disconnected'
  return {
    id: `gateway:${gateway.id}`,
    title: `${gateway.name} ${offline ? 'is offline' : 'needs attention'}`,
    detail: operational.reason,
    space: 'Gateway',
    severity: offline ? { label: 'Offline', tone: 'error', chip: 'offline' } : { label: 'Degraded', tone: 'warn', chip: 'degraded' },
    href: `/gateway?id=${encodeURIComponent(gateway.id)}`,
    kind: 'server',
  }
}

export function capabilityAttentionItem(finding: DoctorFinding, index: number): AttentionItem {
  const failed = finding.severity === 'fail' || finding.severity === 'error'
  const name = finding.check ?? finding.service ?? finding.category ?? 'Capability'
  return {
    id: `capability:${name}:${index}`,
    title: `${name} is ${failed ? 'failing' : 'degraded'}`,
    detail: finding.hint ? `${finding.message} ${finding.hint}` : finding.message,
    space: 'Settings',
    severity: failed ? { label: 'Failed', tone: 'error', chip: 'degraded' } : { label: 'Degraded', tone: 'warn', chip: 'degraded' },
    href: '/settings/doctor/',
    kind: 'capability',
  }
}

export function notificationAttentionItem(notification: LabbyNotification): AttentionItem {
  return {
    id: `event:${notification.id}`,
    title: notification.title,
    detail: notification.body,
    space: notification.source,
    severity: { label: 'Review', tone: 'accent', chip: 'review' },
    since: notification.createdAtUnixMs,
    href: '/settings/notifications/',
    kind: 'event',
  }
}

const ICON = { server: <Server />, capability: <ShieldCheck />, event: <Bell /> }

/**
 * Home › Needs attention: offline and degraded servers, degraded capabilities
 * from Doctor, and recorded operational events, in the prototype's table.
 */
export function AttentionPage(): React.ReactElement {
  const router = useRouter()
  const session = useBrowserSession()
  const admin = session.status === 'authenticated' && session.isAdmin === true
  const { data: gateways, error: gatewaysError } = useGateways()
  const { isDismissed } = useGatewayNotifications()
  const [findings, setFindings] = React.useState<DoctorFinding[]>([])
  const [events, setEvents] = React.useState<LabbyNotification[]>([])
  const [errors, setErrors] = React.useState<string[]>([])
  const [search, setSearch] = React.useState('')
  const [chip, setChip] = React.useState<Chip>('all')

  React.useEffect(() => {
    const controller = new AbortController()
    const failures: string[] = []
    const note = (label: string) => (reason: unknown) => {
      if (!controller.signal.aborted && !isAbortError(reason)) failures.push(`${label}: ${reason instanceof Error ? reason.message : 'unavailable'}`)
    }
    Promise.all([
      doctorApi.capabilityStatus(controller.signal).then((report) => { if (!controller.signal.aborted) setFindings(report.findings.filter((finding) => finding.severity !== 'ok')) }, note('Capability health')),
      admin ? listNotifications(controller.signal).then((items) => { if (!controller.signal.aborted) setEvents(items) }, note('Notifications')) : Promise.resolve(),
    ]).then(() => { if (!controller.signal.aborted) setErrors(failures) })
    return () => controller.abort()
  }, [admin])

  const items = React.useMemo(() => [
    ...gatewaysNeedingAttention(gateways ?? [], isDismissed).map(gatewayAttentionItem),
    ...findings.map(capabilityAttentionItem),
    ...events.map(notificationAttentionItem),
  ], [gateways, isDismissed, findings, events])

  const query = search.trim().toLowerCase()
  const rows = items.filter((item) =>
    (chip === 'all' || item.severity.chip === chip)
    && (!query || `${item.title} ${item.detail} ${item.space}`.toLowerCase().includes(query)))
  const count = (id: Exclude<Chip, 'all'>) => items.filter((item) => item.severity.chip === id).length

  const columns: OrbitColumn<AttentionItem>[] = [
    { id: 'item', label: 'Item', width: '1.8fr', render: (item) => <span title={item.detail}><OrbitCellName icon={ICON[item.kind]} tone={item.kind === 'event' ? 'accent' : 'protocol'}>{item.title}</OrbitCellName></span> },
    { id: 'space', label: 'Space', width: '1fr', render: (item) => <span className="orbit-muted">{item.space}</span> },
    { id: 'severity', label: 'Severity', width: '1fr', render: (item) => <OrbitBadge tone={item.severity.tone}>{item.severity.label}</OrbitBadge> },
    { id: 'since', label: 'Since', width: '.8fr', render: (item) => <span className="orbit-muted">{item.since ? formatUiRelativeTime(item.since) : '—'}</span> },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Needs attention' }]} />
      <div className="orbit-page" data-attention-page>
        <OrbitPageHead eyebrow="Home" title="Needs attention" sub="Everything degraded, failing or waiting on you, across every space." />
        {gatewaysError ? <OrbitBanner title="The server list is unavailable.">Server incidents cannot be listed until it loads.</OrbitBanner> : null}
        {errors.map((message) => <OrbitBanner key={message} title="Some sources could not be read.">{message}</OrbitBanner>)}
        <OrbitToolbar
          search={search}
          onSearch={setSearch}
          placeholder="Filter alerts"
          chips={[
            { id: 'all', label: 'All', count: items.length },
            { id: 'offline', label: 'Offline', count: count('offline') },
            { id: 'degraded', label: 'Degraded', count: count('degraded') },
            { id: 'review', label: 'Review', count: count('review') },
          ]}
          active={chip}
          onChip={(id) => setChip(id as Chip)}
        />
        <OrbitTable
          columns={columns}
          rows={rows}
          rowKey={(item) => item.id}
          rowLabel={(item) => `${item.title}, ${item.severity.label}`}
          onOpen={(item) => router.push(item.href)}
          minWidth={640}
          empty={!gateways && !gatewaysError ? 'Loading…' : items.length === 0 ? 'Nothing needs attention.' : undefined}
        />
      </div>
    </>
  )
}
