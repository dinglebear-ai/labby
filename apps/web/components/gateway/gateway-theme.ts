import { cn } from '@/lib/utils'
import type { GatewayOperationalKind, GatewayOperationalState } from '@/lib/gateway-operational-state'
import {
  AURORA_CONTROL_SURFACE,
  AURORA_DISPLAY_NUMBER,
  AURORA_DISPLAY_TITLE,
  AURORA_MEDIUM_PANEL,
  AURORA_MUTED_LABEL,
  AURORA_PAGE_FRAME,
  AURORA_PAGE_SHELL,
  AURORA_STRONG_PANEL,
  controlTone,
} from '@/components/aurora/tokens'

export {
  AURORA_CONTROL_SURFACE,
  AURORA_DISPLAY_NUMBER,
  AURORA_DISPLAY_TITLE,
  AURORA_MEDIUM_PANEL,
  AURORA_MUTED_LABEL,
  AURORA_PAGE_FRAME,
  AURORA_PAGE_SHELL,
  AURORA_STRONG_PANEL,
}

export const AURORA_GATEWAY_ROW =
  'border-t border-aurora-border-strong/80 bg-(image:--aurora-fill-row) transition-colors md:hover:bg-(image:--aurora-fill-row-hover)'

export const AURORA_GATEWAY_DISABLED_ROW =
  'border-t border-aurora-border-strong/60 bg-(image:--aurora-fill-row-disabled) text-aurora-text-muted'

export const AURORA_GATEWAY_SUBTLE_SURFACE =
  'rounded-aurora-1 border border-aurora-border-strong bg-[var(--gw0-0_48)] shadow-[inset_0_1px_0_rgba(255,255,255,0.025)]'

export function gatewayActionTone(variant: 'default' | 'accent' = 'default') {
  return cn('border', AURORA_CONTROL_SURFACE, controlTone(variant))
}

export function gatewayStatusTone(kind: GatewayOperationalKind) {
  if (kind === 'healthy') {
    return {
      dot: 'bg-aurora-accent-strong shadow-[0_0_0_4px_rgba(103,203,250,0.08)]',
      text: 'text-aurora-accent-strong',
      label: 'Healthy',
    }
  }

  if (kind === 'disconnected') {
    return {
      dot: 'bg-aurora-error shadow-[0_0_0_4px_rgba(199,132,144,0.08)]',
      text: 'text-aurora-error',
      label: 'Disconnected',
    }
  }

  if (kind === 'disabled' || kind === 'idle') {
    return {
      dot: 'bg-aurora-text-muted',
      text: 'text-aurora-text-muted',
      label: kind === 'idle' ? 'Not checked' : 'Disabled',
    }
  }

  if (kind === 'discovering') {
    return {
      dot: 'bg-aurora-accent-primary shadow-[0_0_0_4px_rgba(103,203,250,0.06)]',
      text: 'text-aurora-accent-strong',
      label: 'Discovering',
    }
  }

  return {
    dot: 'bg-aurora-warn shadow-[0_0_0_4px_rgba(198,163,107,0.08)]',
    text: 'text-aurora-warn',
    label: 'Needs attention',
  }
}

export function gatewayConnectionTone(enabled: boolean, connected: boolean, operational?: GatewayOperationalState) {
  if (enabled && operational?.kind === 'idle') {
    return { dot: 'bg-aurora-text-muted', text: 'text-aurora-text-muted', label: operational.connectionLabel }
  }
  if (!enabled) {
    return {
      dot: 'bg-aurora-text-muted',
      text: 'text-aurora-text-muted',
      label: 'Disabled',
    }
  }

  if (!connected) {
    return {
      dot: 'bg-aurora-error shadow-[0_0_0_4px_rgba(199,132,144,0.08)]',
      text: 'text-aurora-error',
      label: 'Disconnected',
    }
  }

  return {
    dot: 'bg-aurora-success shadow-[0_0_0_4px_color-mix(in_srgb,var(--aurora-success)_10%,transparent)]',
    text: 'text-aurora-success',
    label: 'Connected',
  }
}
