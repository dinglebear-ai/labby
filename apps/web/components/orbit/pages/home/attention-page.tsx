'use client'

import * as React from 'react'
import { useRouter } from 'next/navigation'
import { Bell, Server, ShieldCheck } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { useMayOpenPage } from '@/components/auth/page-access'
import { OrbitBadge, OrbitBanner, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { mapRead, mapReadBoth, type MapRead } from '@/components/orbit/use-gateway-map-data'
import { doctorApi, type DoctorFinding } from '@/lib/api/doctor-client'
import { listNotifications, type LabbyNotification } from '@/lib/api/notifications-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { useBrowserSession } from '@/lib/auth/session'
import { formatUiRelativeTime } from '@/lib/format-ui-time'
import { useGateways } from '@/lib/hooks/use-gateways'
import { useGatewayNotifications } from '@/lib/notification-acknowledgements'
import { gatewaysNeedingAttention, type GatewayAttention } from './attention-model'

type Chip = 'all' | 'offline' | 'degraded' | 'review'
/** What the page reads beside the server list, each on its own. */
type Source = 'capabilities' | 'notifications'
type SourceRead = { state: MapRead; message?: string }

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
  const mayOpen = useMayOpenPage()
  const session = useBrowserSession()
  const admin = session.status === 'authenticated' && session.isAdmin === true
  const { data: gateways, error: gatewaysError, runtimeError, runtimeUpdatedAt, isValidating } = useGateways()
  const { isDismissed } = useGatewayNotifications()
  const [findings, setFindings] = React.useState<DoctorFinding[]>([])
  const [events, setEvents] = React.useState<LabbyNotification[]>([])
  const [reads, setReads] = React.useState<Record<Source, SourceRead>>({ capabilities: { state: 'loading' }, notifications: { state: 'loading' } })
  const [search, setSearch] = React.useState('')
  const [chip, setChip] = React.useState<Chip>('all')

  React.useEffect(() => {
    const controller = new AbortController()
    const read = <T,>(source: Source, request: Promise<T>, accept: (value: T) => void) => {
      const settle = (result: SourceRead) => { if (!controller.signal.aborted) setReads((previous) => ({ ...previous, [source]: result })) }
      request
        .then((value) => { if (!controller.signal.aborted) accept(value) })
        .then(() => settle({ state: 'ready' }), (reason: unknown) => settle({
          state: 'failed',
          message: isAbortError(reason) ? undefined : reason instanceof Error ? reason.message : 'unavailable',
        }))
    }
    read('capabilities', doctorApi.capabilityStatus(controller.signal), (report) => setFindings(report.findings.filter((finding) => finding.severity !== 'ok')))
    if (admin) read('notifications', listNotifications(controller.signal), setEvents)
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
  // Stale processes come from the runtime read, which follows the server list. A list with no servers has none.
  const serversRead = mapRead({ data: gateways, error: gatewaysError })
  const runtimeRead: MapRead = runtimeUpdatedAt !== undefined || gateways?.length === 0 ? 'ready' : runtimeError ? 'failed' : isValidating ? 'loading' : 'ready'
  const degradedRead = mapReadBoth(mapReadBoth(serversRead, runtimeRead), reads.capabilities.state)
  // Only an admin can read notifications, so for anyone else nothing is waiting there.
  const reviewRead: MapRead = admin ? reads.notifications.state : 'ready'
  // A count is known only once every source that feeds it has been read.
  const chipRead: Record<Chip, MapRead> = {
    all: mapReadBoth(degradedRead, reviewRead),
    offline: serversRead,
    degraded: degradedRead,
    review: reviewRead,
  }
  const count = (id: Chip) => chipRead[id] === 'ready' ? items.filter((item) => id === 'all' || item.severity.chip === id).length : undefined
  const unreadSources = [
    ...(runtimeRead === 'failed' ? [`Server processes: ${runtimeError instanceof Error ? runtimeError.message : 'unavailable'}`] : []),
    ...(reads.capabilities.message ? [`Capability health: ${reads.capabilities.message}`] : []),
    ...(admin && reads.notifications.message ? [`Notifications: ${reads.notifications.message}`] : []),
  ]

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
        {serversRead === 'failed' ? <OrbitBanner title="The server list is unavailable.">Server incidents cannot be listed until it loads.</OrbitBanner>
          : gatewaysError ? <OrbitBanner title="The server list could not be refreshed.">Server incidents are from the last time it was read.</OrbitBanner> : null}
        {unreadSources.map((message) => <OrbitBanner key={message} title="Some sources could not be read.">{message}</OrbitBanner>)}
        <OrbitToolbar
          search={search}
          onSearch={setSearch}
          placeholder="Filter alerts"
          chips={[
            { id: 'all', label: 'All', count: count('all') },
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
          onOpen={rows.some((item) => mayOpen(item.href)) ? (item) => { if (mayOpen(item.href)) router.push(item.href) } : undefined}
          minWidth={640}
          empty={chipRead[chip] === 'ready' ? items.length === 0 && chipRead.all === 'ready' ? 'Nothing needs attention.' : undefined
            : chipRead[chip] === 'failed' ? 'Not everything could be read, so this list may be missing something.'
            : 'Loading…'}
        />
      </div>
    </>
  )
}
