import { getSessionAuthority, getSessionCsrfToken } from '@/lib/auth/session-store'
import { resolveStashOwner, stashOwnerUnsupportedMessage } from './owner'
import type { GrantPage, NewStashPublicLink, StashApproval, StashFile, StashGrant, StashPage, StashPublicLink, StashSearchIn, StashSpace, StashStats, StashFolderPage, StashVersion } from './types'

export class StashError extends Error {
  constructor(message: string, public readonly status: number, public readonly kind?: string) {
    super(message)
    this.name = 'StashError'
  }
}

/** Raised before any request is sent when the active workspace has no File Stash. */
export const STASH_WORKSPACE_UNSUPPORTED = 'workspace_unsupported'

async function throwForStatus(response: Response): Promise<void> {
  if (response.ok) return
  const body = await response.json().catch(() => ({})) as { message?: string; kind?: string; code?: string }
  throw new StashError(body.message || `File Stash request failed (${response.status})`, response.status, body.kind || body.code)
}

async function parse<T>(response: Response): Promise<T> {
  await throwForStatus(response)
  if (response.status === 204) return undefined as T
  return response.json() as Promise<T>
}

function csrfHeaders(json = false): Headers {
  const headers = new Headers(json ? { 'content-type': 'application/json' } : undefined)
  const token = getSessionCsrfToken()
  if (token) headers.set('x-csrf-token', token)
  return headers
}

/**
 * Every File Stash request selects its owner through the
 * `x-labby-owner-kind` / `x-labby-owner-id` headers. Owner identifiers never
 * appear in a URL, so they cannot leak through history, referrers, or logs.
 */
function request(path: string, init: RequestInit = {}) {
  const headers = new Headers(init.headers)
  const resolution = resolveStashOwner(getSessionAuthority())
  if (!resolution.ok) return Promise.reject(new StashError(stashOwnerUnsupportedMessage(resolution.reason), 0, STASH_WORKSPACE_UNSUPPORTED))
  if (resolution.owner) { headers.set('x-labby-owner-kind', resolution.owner.kind); headers.set('x-labby-owner-id', resolution.owner.id) }
  return fetch(`/v1/stash${path}`, { credentials: 'include', cache: 'no-store', ...init, headers })
}

export async function listFiles(cursor?: string, signal?: AbortSignal, search?: string, folder?: string, searchIn: StashSearchIn = 'name', space?: StashSpace): Promise<StashPage> {
  const query = new URLSearchParams()
  if (cursor) query.set('cursor', cursor)
  if (search) query.set('query', search)
  if (search && searchIn === 'content') query.set('in', searchIn)
  if (folder !== undefined) query.set('folder', folder)
  // A search looks everywhere, so it takes no space.
  if (space && !search) query.set('space', space)
  const suffix = query.size > 0 ? `?${query}` : ''
  return parse(await request(suffix, { signal }))
}

export async function listFolders(cursor?: string, signal?: AbortSignal): Promise<StashFolderPage> {
  const query = new URLSearchParams()
  if (cursor !== undefined) query.set('cursor', cursor)
  const page = await parse<StashFolderPage>(await request(`/folders?${query}`, { signal }))
  if (!Array.isArray(page.folders)) throw new StashError('The folder catalog response was invalid.', 502, 'invalid_response')
  return page
}

/** Run a File Stash action that has no route of its own, in the active workspace. */
async function runAction<T>({ action, params }: { action: string; params: Record<string, unknown> }, signal?: AbortSignal): Promise<T> {
  const resolution = resolveStashOwner(getSessionAuthority())
  if (!resolution.ok) throw new StashError(stashOwnerUnsupportedMessage(resolution.reason), 0, STASH_WORKSPACE_UNSUPPORTED)
  const owner = resolution.owner
  return parse(await request('', { method: 'POST', signal, headers: csrfHeaders(true), body: JSON.stringify({
    action, params: { ...params, owner_kind: owner?.kind || 'personal', ...(owner ? { owner_id: owner.id } : {}) },
  }) }))
}

export async function moveFile(fileId: string, folder: string): Promise<StashFile> {
  return runAction({ action: 'stash.move', params: { file_id: fileId, folder } })
}

export async function getFile(fileId: string, signal?: AbortSignal): Promise<StashFile> {
  return parse(await request(`/files/${encodeURIComponent(fileId)}`, { signal }))
}

/** Let the workspace's agents see and use a file, or hide it from them. */
export async function setAgentAccess(fileId: string, allowed: boolean): Promise<StashFile> {
  return runAction({ action: 'stash.set_agent_access', params: { file_id: fileId, allowed } })
}

export async function listPublicLinks(fileId: string, signal?: AbortSignal): Promise<StashPublicLink[]> {
  return (await runAction<{ links: StashPublicLink[] }>({ action: 'stash.public_links.list', params: { file_id: fileId } }, signal)).links
}

export async function createPublicLink(fileId: string, options: NewStashPublicLink): Promise<StashPublicLink> {
  return runAction({ action: 'stash.public_links.create', params: { file_id: fileId, ...options } })
}

export async function revokePublicLink(fileId: string, linkId: string): Promise<void> {
  await runAction({ action: 'stash.public_links.revoke', params: { file_id: fileId, link_id: linkId } })
}

/** What a file held before its content was replaced, newest first. */
export async function listVersions(fileId: string, signal?: AbortSignal): Promise<StashVersion[]> {
  // The first one is what the file holds now.
  return (await runAction<StashVersion[]>({ action: 'stash.versions', params: { file_id: fileId } }, signal)).slice(1)
}

/** Make an older copy the file's content again. What it held until now becomes the newest older copy. */
export async function restoreVersion(fileId: string, version: number): Promise<StashFile> {
  return runAction({ action: 'stash.restore_version', params: { file_id: fileId, version } })
}

/** Delete every file the workspace owns in exactly this folder. */
export async function deleteFolder(folder: string): Promise<number> {
  return (await runAction<{ deleted_count: number }>({ action: 'stash.delete', params: { folder } })).deleted_count
}

export async function getStats(signal?: AbortSignal): Promise<StashStats> {
  return parse(await request('/stats', { signal }))
}

export async function searchRecipients(query: string, signal?: AbortSignal): Promise<Array<{ principal_id: string; display_name: string }>> {
  const response = await parse<{ recipients: Array<{ principal_id: string; display_name: string }> }>(await request('/recipients', { method: 'POST', headers: csrfHeaders(true), body: JSON.stringify({ query }), signal }))
  return response.recipients
}

export async function uploadFile(file: File, signal?: AbortSignal, folder?: string): Promise<{ file_id: string; uri: string }> {
  const headers = csrfHeaders()
  headers.set('x-labby-stash-filename', encodeURIComponent(file.name))
  if (folder !== undefined) headers.set('x-labby-stash-folder', encodeURIComponent(folder))
  return parse(await request('/uploads', {
    method: 'POST', headers, body: file, signal,
  }))
}

/**
 * Same-origin content path for a file. It carries no owner selection: the
 * page intercepts the anchor and downloads through `downloadFile`, which sends
 * the owner headers, so the href only exists as an accessible link target.
 */
export function downloadUrl(fileId: string): string {
  return `/v1/stash/files/${encodeURIComponent(fileId)}/content`
}

/** Fetch a file's bytes under the active workspace's owner selection. */
export async function downloadFile(fileId: string, signal?: AbortSignal): Promise<Blob> {
  const response = await request(`/files/${encodeURIComponent(fileId)}/content`, { signal })
  await throwForStatus(response)
  return response.blob()
}

export async function renameFile(fileId: string, displayName: string): Promise<StashFile> {
  return parse(await request(`/files/${encodeURIComponent(fileId)}`, {
    method: 'PATCH', headers: csrfHeaders(true), body: JSON.stringify({ display_name: displayName }),
  }))
}

export async function deleteFile(fileId: string): Promise<void> {
  await parse(await request(`/files/${encodeURIComponent(fileId)}`, { method: 'DELETE', headers: csrfHeaders() }))
}

export async function listGrants(fileId: string, signal?: AbortSignal, cursor?: string): Promise<GrantPage> {
  const query = new URLSearchParams()
  if (cursor) query.set('cursor', cursor)
  return parse(await request(`/files/${encodeURIComponent(fileId)}/grants?${query}`, { signal }))
}

export async function createGrant(fileId: string, principalId: string): Promise<StashGrant> {
  return parse(await request(`/files/${encodeURIComponent(fileId)}/grants`, {
    method: 'POST', headers: csrfHeaders(true), body: JSON.stringify({ grantee_principal_id: principalId }),
  }))
}

export async function revokeGrant(fileId: string, grantId: string): Promise<void> {
  await parse(await request(`/files/${encodeURIComponent(fileId)}/grants/${encodeURIComponent(grantId)}`, {
    method: 'DELETE', headers: csrfHeaders(),
  }))
}

/** An approval belongs to the person, whichever workspace is open, so no owner is sent. */
function approvalRequest(id: string, init: RequestInit): Promise<Response> {
  return fetch(`/v1/stash/approvals/${encodeURIComponent(id)}`, { credentials: 'include', cache: 'no-store', ...init })
}

export async function getApproval(id: string, signal?: AbortSignal): Promise<StashApproval> {
  return parse(await approvalRequest(id, { signal }))
}

export async function answerApproval(id: string, approve: boolean): Promise<StashApproval> {
  return parse(await approvalRequest(id, { method: 'POST', headers: csrfHeaders(true), body: JSON.stringify({ approve }) }))
}
