'use client'

import { useCallback, useEffect, useState } from 'react'
import { Archive, Clock3, FolderKanban, Plus } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitButton, OrbitCard, OrbitPageHead, OrbitToolbar } from '@/components/orbit/orbit-page'
import { Input } from '@/components/ui/input'
import { isAbortError } from '@/lib/api/service-action-client'
import { authorityIdentity, selectSessionWorkspace, useBrowserSession } from '@/lib/auth/session'
import { archiveProject, createProject, listProjects, type ProjectView } from '@/lib/projects/client'

function failureMessage(reason: unknown, fallback: string) {
  return reason instanceof Error ? reason.message : fallback
}

/**
 * The prototype's Workspace › Projects page: a grid of project cards. Each
 * card opens the project's tasks (switching into that workspace) and offers
 * Archive when the server says the caller may manage it.
 */
export function ProjectsPage() {
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const workspaceIdentity = authorityIdentity(authority)
  // Subscribed through the session store so a workspace switch re-renders the
  // form and the create gate instead of reading a one-shot snapshot.
  const team = authority?.activeTeamId
  const [rows, setRows] = useState<ProjectView[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string>()
  const [busy, setBusy] = useState<string>()
  const [creating, setCreating] = useState(false)
  const [id, setId] = useState('')
  const [name, setName] = useState('')
  const [search, setSearch] = useState('')

  const load = useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    setError(undefined)
    try {
      setRows(await listProjects(signal))
    } catch (reason) {
      if (!isAbortError(reason)) setError(failureMessage(reason, 'Projects unavailable'))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [])

  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load, workspaceIdentity])

  const create = async () => {
    if (!team) {
      setError('Select a Team before creating a Project.')
      return
    }
    setBusy('create')
    setError(undefined)
    try {
      await createProject(team, id.trim(), name.trim())
      setId('')
      setName('')
      setCreating(false)
      await load()
    } catch (reason) {
      if (!isAbortError(reason)) setError(failureMessage(reason, 'Create failed'))
    } finally {
      setBusy(undefined)
    }
  }

  const archive = async (row: ProjectView) => {
    const key = `${row.team_id}:${row.project_id}`
    setBusy(key)
    setError(undefined)
    try {
      await archiveProject(row.team_id, row.project_id)
      await load()
    } catch (reason) {
      if (!isAbortError(reason)) setError(failureMessage(reason, 'Archive failed'))
    } finally {
      setBusy(undefined)
    }
  }

  const canCreate = Boolean(team) && id.trim().length > 0 && name.trim().length > 0 && busy !== 'create'
  const needle = search.trim().toLowerCase()
  const shown = rows.filter((row) => !needle || `${row.name} ${row.project_id} ${row.team_id}`.toLowerCase().includes(needle))

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Projects' }]} />
      <div className="orbit-page" data-workspace-page="projects">
        <OrbitPageHead
          eyebrow="Workspace"
          title="Projects"
          sub="Team-scoped workspaces from Labby’s authority store. Open a project’s tasks to work inside it, or switch with the scope menu."
          actions={<span title={team ? undefined : 'Select a Team workspace to create a Project.'}><OrbitButton tone="primary" icon={<Plus />} disabled={!team} aria-expanded={creating} onClick={() => setCreating((value) => !value)}>New project</OrbitButton></span>}
        />
        {error ? <div role="alert" className="orbit-banner ws-alert"><span><b>Projects request failed.</b> <span className="orbit-muted">{error}</span></span></div> : null}
        {creating && team ? (
          <OrbitCard title="New project">
            <div className="ws-card-body ws-form">
              <Input aria-label="Project ID" placeholder="project-id" value={id} onChange={(event) => setId(event.target.value)} />
              <Input aria-label="Project name" placeholder="Project name" value={name} onChange={(event) => setName(event.target.value)} />
              <OrbitButton tone="primary" onClick={() => void create()} disabled={!canCreate}>Create Project</OrbitButton>
            </div>
          </OrbitCard>
        ) : null}
        <OrbitToolbar search={search} onSearch={setSearch} placeholder="Filter projects">
          {team ? null : <span className="orbit-muted" style={{ fontSize: 12.5 }}>Select a Team workspace to create a Project.</span>}
        </OrbitToolbar>
        {loading ? (
          <OrbitCard><p role="status" className="orbit-empty">Loading accessible Projects…</p></OrbitCard>
        ) : shown.length === 0 ? (
          <OrbitCard><p className="orbit-empty">{rows.length ? 'No Projects match this filter.' : error ? 'Projects could not be loaded.' : 'No accessible Projects.'}</p></OrbitCard>
        ) : (
          <div className="ws-grid">
            {shown.map((row) => {
              const key = `${row.team_id}:${row.project_id}`
              const archived = row.status === 'archived'
              return (
                <article key={key} className="ws-tile" aria-label={row.name}>
                  <span className="ws-tile-top">
                    <span className="orbit-icon-box ws-icon-lg" aria-hidden="true"><FolderKanban /></span>
                    <OrbitBadge tone={archived ? 'neutral' : 'success'}>{archived ? 'Archived' : row.status || 'Active'}</OrbitBadge>
                  </span>
                  <h2 className="ws-tile-title">{row.name}</h2>
                  <p>{row.project_id} · team {row.team_id}</p>
                  <span className="ws-tile-foot">
                    <span>{row.role}</span>
                    <span>policy {row.policy_epoch}</span>
                    <span className="ws-tile-actions">
                      <a className="orbit-btn orbit-btn-outline" href="/tasks/" aria-label={`Tasks for ${row.name}`} onClick={(event) => { try { selectSessionWorkspace({ teamId: row.team_id, projectId: row.project_id }) } catch (reason) { event.preventDefault(); setError(failureMessage(reason, 'Project workspace unavailable')) } }}><Clock3 aria-hidden="true" />Tasks</a>
                      <OrbitButton icon={<Archive />} aria-label={`Archive ${row.name}`} disabled={!row.can_manage || busy === key} onClick={() => void archive(row)}>Archive</OrbitButton>
                    </span>
                  </span>
                </article>
              )
            })}
          </div>
        )}
      </div>
    </>
  )
}
