import { controlPlaneAction } from '@/lib/api/artifact-control-client'

/**
 * The Artifact authority connection the control-plane pages act on: the
 * server's default, as the Artifact control plane selects it. Resolved once
 * per page; an empty string lets the server apply its own default.
 */
export function createConnectionResolver() {
  let pending: Promise<string> | null = null
  return () => {
    pending ??= controlPlaneAction<{ connections?: Array<{ id: string }>; default_connection_id?: string | null }>('artifacts', 'artifacts.list_connections', {})
      .then(result => result.default_connection_id ?? result.connections?.[0]?.id ?? '')
      .catch(cause => { pending = null; throw cause })
    return pending
  }
}
