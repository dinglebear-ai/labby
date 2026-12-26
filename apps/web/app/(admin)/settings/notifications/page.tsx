'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import { AlertCircle, Bell, RefreshCw } from 'lucide-react'

import { Button } from '@/components/ui/button'
import { SettingsCard } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from '@/components/orbit/pages/settings/settings-nav'
import { listNotifications, type LabbyNotification } from '@/lib/api/notifications-client'
import { isAbortError } from '@/lib/api/service-action-client'

export default function NotificationsSettingsPage(): React.ReactElement {
  const [notifications, setNotifications] = useState<LabbyNotification[]>()
  const [feedError, setFeedError] = useState<string>()
  const feedRequest = useRef<AbortController | undefined>(undefined)

  const loadNotifications = useCallback((): void => {
    feedRequest.current?.abort()
    const controller = new AbortController()
    feedRequest.current = controller
    void listNotifications(controller.signal)
      .then((items) => {
        if (controller.signal.aborted || feedRequest.current !== controller) return
        setNotifications(items)
        setFeedError(undefined)
      })
      .catch((reason: unknown) => {
        if (controller.signal.aborted || feedRequest.current !== controller || isAbortError(reason)) return
        setFeedError(reason instanceof Error ? reason.message : 'notification feed unavailable')
      })
  }, [])

  useEffect(() => {
    loadNotifications()
    return () => {
      feedRequest.current?.abort()
      feedRequest.current = undefined
    }
  }, [loadNotifications])

  return (
    <>
      <SettingsPageHead />
      <SettingsCard
        title="Recent notifications"
        description="Events this gateway stored earlier. Labby no longer has a monitor that adds new ones."
        action={<Button size="sm" variant="outline" onClick={() => loadNotifications()}><RefreshCw className="size-4" />Refresh</Button>}
      >
        {feedError ? <p role="alert" className="p-4 text-xs text-aurora-error">{feedError}</p> : null}
        {!notifications ? (
          <p role="status" className="p-4 text-xs text-aurora-text-muted">{feedError ? 'Notifications could not be read.' : 'Loading notifications…'}</p>
        ) : notifications.length === 0 ? (
          <div className="flex items-center gap-2 p-4 text-xs text-aurora-text-muted"><Bell className="size-4" />No notifications recorded.</div>
        ) : notifications.map((notification) => (
          <div key={notification.id} className="border-t border-aurora-border-subtle p-4 first:border-t-0">
            <div className="flex items-start gap-3">
              <AlertCircle className="mt-0.5 size-4 shrink-0 text-aurora-error" />
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <strong className="text-sm text-aurora-text-primary">{notification.title}</strong>
                  <span className="text-[11px] text-aurora-text-muted">{new Date(notification.createdAtUnixMs).toLocaleString()}</span>
                </div>
                <p className="mt-1 break-words text-xs leading-5 text-aurora-text-muted">{notification.body}</p>
                <code className="mt-1 block text-[10px] text-aurora-text-muted">{notification.source}</code>
              </div>
            </div>
          </div>
        ))}
      </SettingsCard>
    </>
  )
}
