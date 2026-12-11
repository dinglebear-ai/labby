'use client'

import * as React from 'react'

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { cn } from '@/lib/utils'

interface ActionConfirmationDialogProps {
  open: boolean
  title: string
  description: string
  confirmLabel: string
  cancelLabel?: string
  busy?: boolean
  error?: { title: string; detail: string }
  onOpenChange: (open: boolean) => void
  onConfirm: () => void
  /** For irreversible actions: the operator types this (e.g. the server name) before the action enables. */
  confirmPhrase?: string
}

export function ActionConfirmationDialog({
  open,
  title,
  description,
  confirmLabel,
  cancelLabel = 'Cancel',
  busy = false,
  error,
  onOpenChange,
  onConfirm,
  confirmPhrase,
}: ActionConfirmationDialogProps) {
  const [typed, setTyped] = React.useState('')
  React.useEffect(() => { if (!open) setTyped('') }, [open])
  const locked = Boolean(confirmPhrase) && typed !== confirmPhrase
  return (
    <AlertDialog open={open} onOpenChange={(nextOpen) => {
      if (busy && !nextOpen) return
      onOpenChange(nextOpen)
    }}>
      <AlertDialogContent className="border-aurora-border-strong bg-aurora-panel-strong text-aurora-text-primary">
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription className="text-aurora-text-muted">
            {description}
          </AlertDialogDescription>
        </AlertDialogHeader>
        {confirmPhrase ? (
          <label className="grid gap-1.5 text-xs text-aurora-text-muted">
            <span>Type <code className="font-mono text-aurora-text-primary">{confirmPhrase}</code> to confirm</span>
            <input
              aria-label={`Type ${confirmPhrase} to confirm`}
              autoComplete="off"
              spellCheck={false}
              value={typed}
              onChange={(event) => setTyped(event.target.value)}
              disabled={busy}
              className="h-9 rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface px-3 font-mono text-sm text-aurora-text-primary outline-none focus-visible:border-aurora-accent-primary"
            />
          </label>
        ) : null}
        {error ? (
          <div role="alert" className="rounded-aurora-1 border border-aurora-error/35 bg-aurora-error/5 p-3">
            <strong className="text-sm text-aurora-error">{error.title}</strong>
            <p className="mt-1 text-xs text-aurora-text-muted">{error.detail}</p>
          </div>
        ) : null}
        <AlertDialogFooter>
          <AlertDialogCancel disabled={busy}>{cancelLabel}</AlertDialogCancel>
          <AlertDialogAction
            disabled={busy || locked}
            onClick={(event) => {
              event.preventDefault()
              onConfirm()
            }}
            className={cn(
              'bg-destructive text-white hover:bg-destructive/90 focus-visible:ring-destructive/30',
              busy && 'cursor-wait opacity-70',
            )}
          >
            {busy ? 'Working...' : confirmLabel}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
