'use client'

import { useEffect, useState } from 'react'

import { isAbortError } from '@/lib/api/service-action-client'
import { setupApi } from '@/lib/api/setup-client'
import { OrbitBadge } from '@/components/orbit/orbit-page'
import {
  SettingsCard,
  SettingsRow,
  SettingsToggle,
  SettingsValue,
} from './SettingsChrome'

export interface SettingsOverviewSnapshot {
  /** Undefined until the Features section has been read successfully. */
  codeModeEnabled?: boolean
  /** The explicitly configured public MCP endpoint; undefined when none is configured. */
  gatewayEndpoint?: string
  /** Undefined until the Core section has been read successfully. */
  configPath?: string
  /** Sections that could not be read, each with the reason the server reported. */
  errors: string[]
}

const EMPTY_SNAPSHOT: SettingsOverviewSnapshot = { errors: [] }

function firstNonEmptyString(...values: unknown[]): string | undefined {
  return values.find((value): value is string => typeof value === 'string' && value.trim().length > 0)
}

/**
 * Resolves the public MCP endpoint from the explicitly configured MCP gateway
 * URL only. The app origin is a separate public entrypoint and is never used
 * to guess where MCP clients should connect.
 */
export function resolveGatewayEndpoint(values: Record<string, unknown>): string | undefined {
  const raw = firstNonEmptyString(values.LABBY_MCP_GATEWAY_URL, values['public_urls.mcp_gateway'])
  if (!raw) return undefined
  try {
    const url = new URL(raw)
    const path = url.pathname.replace(/\/+$/, '')
    if (!path.endsWith('/mcp')) url.pathname = `${path}/mcp`
    url.search = ''
    url.hash = ''
    return url.toString().replace(/\/$/, '')
  } catch {
    return raw
  }
}

/** Formats a section failure with its HTTP status when known; aborted requests are not failures. */
function describeFailure(section: string, result: PromiseSettledResult<unknown>): string | undefined {
  if (result.status === 'fulfilled') return undefined
  const reason: unknown = result.reason
  if (isAbortError(reason)) return undefined
  const status = typeof reason === 'object' && reason !== null && 'status' in reason && typeof reason.status === 'number' ? ` (HTTP ${reason.status})` : ''
  return `${section}: ${reason instanceof Error ? reason.message : String(reason)}${status}`
}

/**
 * The prototype's Settings Overview rows: readiness, the public MCP endpoint,
 * Code Mode, and the config file this gateway reads. Values the server did not
 * report say so instead of assuming a default.
 */
export function SettingsOverviewCards({
  snapshot,
  readiness,
}: {
  snapshot: SettingsOverviewSnapshot
  /** Verified first-use checks, or undefined while unread or unavailable. */
  readiness?: { verified: number; total: number; ready: boolean }
}): React.ReactElement {
  return (
    <>
      {snapshot.errors.length ? (
        <p role="alert" className="hs-alert">
          Some settings could not be read. {snapshot.errors.join(' · ')}
        </p>
      ) : null}
      <SettingsCard title="Gateway">
        <SettingsRow
          label="Readiness"
          description="First-use checks: provider, Agent, applications, Discover and a working tool."
          control={
            readiness
              ? <OrbitBadge tone={readiness.ready ? 'success' : 'warn'}>{readiness.ready ? 'OK' : `${readiness.verified} of ${readiness.total}`}</OrbitBadge>
              : <SettingsValue>Not reported</SettingsValue>
          }
        />
        <SettingsRow
          label="Gateway endpoint"
          description="Public MCP endpoint downstream clients connect to."
          control={<SettingsValue>{snapshot.gatewayEndpoint ?? 'Not configured'}</SettingsValue>}
        />
        <SettingsRow
          label="Code Mode"
          description="Expose the catalog as a single code-execution tool instead of individual tool schemas."
          control={
            snapshot.codeModeEnabled === undefined
              ? <SettingsValue>Not reported</SettingsValue>
              : <SettingsToggle checked={snapshot.codeModeEnabled} readOnly label="Code Mode" />
          }
        />
        <SettingsRow
          label="Config path"
          description="Gateway configuration file on disk."
          control={<SettingsValue>{snapshot.configPath ?? 'Not reported'}</SettingsValue>}
        />
      </SettingsCard>
    </>
  )
}

/** Reads the Features, Surfaces and Core sections the Overview rows summarize. */
export function useSettingsOverviewSnapshot(): SettingsOverviewSnapshot {
  const [snapshot, setSnapshot] = useState<SettingsOverviewSnapshot>(EMPTY_SNAPSHOT)

  useEffect(() => {
    const controller = new AbortController()
    Promise.allSettled([
      setupApi.settingsState('features', controller.signal),
      setupApi.settingsState('surfaces', controller.signal),
      setupApi.settingsState('core', controller.signal),
    ]).then(([features, surfaces, core]) => {
      if (controller.signal.aborted) return
      const codeMode = features.status === 'fulfilled' ? features.value.values['code_mode.enabled'] : undefined
      setSnapshot({
        codeModeEnabled: typeof codeMode === 'boolean' ? codeMode : undefined,
        gatewayEndpoint: surfaces.status === 'fulfilled' ? resolveGatewayEndpoint(surfaces.value.values) : undefined,
        configPath: core.status === 'fulfilled' ? core.value.config_path || undefined : undefined,
        errors: [
          describeFailure('Features', features),
          describeFailure('Surfaces', surfaces),
          describeFailure('Core', core),
        ].filter((entry): entry is string => Boolean(entry)),
      })
    })
    return () => controller.abort()
  }, [])

  return snapshot
}
