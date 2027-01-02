'use client'

import { useState } from 'react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { Switch } from '@/components/ui/switch'

interface GatewayEnabledSettingProps {
  enabled: boolean
  onEnable: () => void | Promise<void>
  onDisable: () => void | Promise<void>
}

export function GatewayEnabledSetting({
  enabled,
  onEnable,
  onDisable,
}: GatewayEnabledSettingProps) {
  const [disableConfirmationOpen, setDisableConfirmationOpen] = useState(false)

  const handleCheckedChange = (checked: boolean) => {
    if (checked) {
      void onEnable()
      return
    }
    setDisableConfirmationOpen(true)
  }

  const confirmDisable = () => {
    setDisableConfirmationOpen(false)
    if (enabled) void onDisable()
  }

  return (
    <>
      <div className="flex items-start justify-between gap-4 rounded-lg border bg-aurora-control-surface/10 p-4">
        <div className="min-w-0">
          <p className="text-sm font-semibold text-aurora-text-primary">Server is on</p>
          <p className="mt-1 text-sm text-aurora-text-muted">
            When this is on, your apps can use the server&apos;s tools, resources, prompts and skills.
          </p>
        </div>
        <Switch
          aria-label="Server is on"
          checked={enabled}
          onCheckedChange={handleCheckedChange}
        />
      </div>
      <ActionConfirmationDialog
        open={disableConfirmationOpen}
        title="Turn off server?"
        description="Your apps can no longer use this server. Chats that were using it may fail until you turn it on again."
        confirmLabel="Turn off server"
        onOpenChange={setDisableConfirmationOpen}
        onConfirm={confirmDisable}
      />
    </>
  )
}
