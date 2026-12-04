'use client'

import * as React from 'react'
import Link from 'next/link'
import { useRouter } from 'next/navigation'
import { Check, ChevronDown, ChevronsUpDown, LogOut, Moon, Settings, Sun } from 'lucide-react'
import { useTheme } from 'next-themes'
import { toast } from 'sonner'

import { sessionPrimaryEmail } from '@/lib/auth/session-presenter'
import { LogoutRevocationError, WorkspaceSelectionError, logoutBrowserSession, selectSessionWorkspace, useBrowserSession } from '@/lib/auth/session'

/** Plate colour the avatar's status dot is ringed with. */
const CHROME_BG = 'var(--console-chrome-bg)'

export function LabbyAvatarImage() {
  // The app is a static export with image optimization disabled. This local,
  // decorative asset gains nothing from next/image, while keeping a native img
  // avoids coupling this shared console chrome to Next's image runtime.
  // eslint-disable-next-line @next/next/no-img-element
  return <img src="/labby-avatar.png" alt="" style={{ width: '100%', height: '100%', borderRadius: 'inherit', objectFit: 'cover' }} />
}

/**
 * Switch the active workspace and report a rejected selection instead of
 * letting it escape as an unhandled promise rejection or a render error.
 * Returns whether the switch happened so callers can decide about navigation.
 */
function switchWorkspace(selection: { teamId?: string | null; projectId?: string | null }): boolean {
  try {
    selectSessionWorkspace(selection)
    return true
  } catch (error) {
    if (!(error instanceof WorkspaceSelectionError)) throw error
    toast.error(error.message)
    return false
  }
}

// ── Account card ──────────────────────────────────────────────────────────────

export function AccountMenu({ placement = 'sidebar' }: { placement?: 'sidebar' | 'topbar' }) {
  const collapsed = placement === 'topbar'
  const session = useBrowserSession()
  const [open, setOpen] = React.useState(false)
  const [hovered, setHovered] = React.useState(false)
  const [signingOut, setSigningOut] = React.useState(false)
  const { resolvedTheme, setTheme } = useTheme()
  const [mounted, setMounted] = React.useState(false)
  const rootRef = React.useRef<HTMLDivElement>(null)

  React.useEffect(() => setMounted(true), [])

  React.useEffect(() => {
    if (!open) return
    const onPointerDown = (event: MouseEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) setOpen(false)
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false)
    }
    window.addEventListener('mousedown', onPointerDown)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('mousedown', onPointerDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [open])

  const user = session.status === 'authenticated' ? session.user : null
  const email = user ? sessionPrimaryEmail(user) : 'Not signed in'
  const name = user ? email.split('@')[0] : 'Anonymous'
  const isDark = !mounted || resolvedTheme !== 'light'

  const signOut = async () => {
    setSigningOut(true)
    try {
      await logoutBrowserSession()
    } catch (error) {
      // Local state is already cleared; the server-side failure is reported
      // separately so the operator knows the server session may linger.
      toast.error(error instanceof LogoutRevocationError ? error.message : 'Sign-out could not be confirmed by the server.')
    } finally {
      setSigningOut(false)
    }
  }

  const menuRowStyle: React.CSSProperties = {
    display: 'flex',
    alignItems: 'center',
    gap: 9,
    width: '100%',
    height: 32,
    padding: '0 9px',
    borderRadius: 8,
    border: 'none',
    background: 'none',
    fontFamily: 'inherit',
    fontSize: 12.5,
    fontWeight: 560,
    color: 'var(--aurora-text-muted)',
    cursor: 'pointer',
    textAlign: 'left',
  }

  return (
    <div
      ref={rootRef}
      data-accountmenu="1"
      style={{ padding: placement === 'topbar' ? 0 : '10px 10px 12px', marginLeft: placement === 'topbar' ? 2 : undefined, flexShrink: 0, minWidth: 0, position: 'relative' }}
    >
      {open ? (
        <div
          data-anim="menu"
          style={{
            position: 'fixed',
            top: placement === 'topbar' ? 76 : undefined,
            right: placement === 'topbar' ? 24 : undefined,
            bottom: placement === 'sidebar' ? 64 : undefined,
            left: placement === 'sidebar' ? 10 : undefined,
            width: 236,
            zIndex: 70,
            borderRadius: 'var(--radius-2)',
            border:
              '1px solid color-mix(in srgb, var(--aurora-border-default) 45%, var(--aurora-page-bg))',
            background:
              'linear-gradient(180deg, var(--aurora-panel-strong-top), var(--aurora-panel-strong))',
            boxShadow: 'var(--aurora-shadow-strong), inset 0 1px 0 rgba(255,255,255,0.05)',
            overflow: 'hidden',
          }}
        >
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 10,
              padding: '12px 13px',
              borderBottom:
                '1px solid color-mix(in srgb, var(--aurora-border-default) 60%, var(--aurora-page-bg))',
              background: 'var(--gw0-0_36)',
            }}
          >
            <div
              style={{
                width: 32,
                height: 32,
                flexShrink: 0,
                borderRadius: 999,
                display: 'grid',
                placeItems: 'center',
                background:
                  'color-mix(in srgb, var(--aurora-accent-primary) 16%, var(--aurora-panel-medium))',
                border:
                  '1px solid color-mix(in srgb, var(--aurora-accent-primary) 30%, transparent)',
                fontSize: 11,
                fontWeight: 700,
                color: 'var(--aurora-accent-strong)',
              }}
            >
              <LabbyAvatarImage />
            </div>
            <div style={{ minWidth: 0, lineHeight: 1.3 }}>
              <div
                style={{
                  fontSize: 12,
                  fontWeight: 650,
                  color: 'var(--aurora-text-primary)',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                }}
              >
                {name}
              </div>
              <div
                style={{
                  fontSize: 10.5,
                  color: 'var(--aurora-text-muted)',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                }}
              >
                {email}
              </div>
            </div>
          </div>

          <div style={{ padding: 5 }}>
            <button
              type="button"
              data-menurow="1"
              onClick={() => setTheme(isDark ? 'light' : 'dark')}
              style={menuRowStyle}
            >
              <span
                style={{
                  flexShrink: 0,
                  display: 'grid',
                  placeItems: 'center',
                  width: 16,
                  height: 16,
                }}
              >
                {isDark ? <Sun size={14} strokeWidth={1.7} /> : <Moon size={14} strokeWidth={1.7} />}
              </span>
              <span style={{ flex: 1, whiteSpace: 'nowrap' }}>Appearance</span>
              <span style={{ fontSize: 10.5, color: 'var(--aurora-text-muted)' }}>
                {isDark ? 'Dark' : 'Light'}
              </span>
            </button>
            <Link
              href="/settings"
              data-menurow="1"
              onClick={() => setOpen(false)}
              style={{ ...menuRowStyle, textDecoration: 'none' }}
            >
              <span
                style={{
                  flexShrink: 0,
                  display: 'grid',
                  placeItems: 'center',
                  width: 16,
                  height: 16,
                }}
              >
                <Settings size={14} strokeWidth={1.7} />
              </span>
              <span style={{ flex: 1, whiteSpace: 'nowrap' }}>Settings</span>
            </Link>
          </div>

          {user ? (
            <div
              style={{
                padding: 5,
                borderTop:
                  '1px solid color-mix(in srgb, var(--aurora-border-default) 60%, var(--aurora-page-bg))',
              }}
            >
              <button
                type="button"
                data-menurow="1"
                disabled={signingOut}
                onClick={() => void signOut()}
                style={menuRowStyle}
              >
                <LogOut size={14} strokeWidth={1.7} />
                {signingOut ? 'Signing out…' : 'Sign Out'}
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      <button
        data-sidebar-toggle="1"
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        aria-label="Account menu"
        onMouseEnter={() => setHovered(true)}
        onMouseLeave={() => setHovered(false)}
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: placement === 'topbar' ? 7 : 9,
          width: placement === 'topbar' ? 60 : '100%',
          height: placement === 'topbar' ? 36 : undefined,
          padding: placement === 'topbar' ? '3px 8px 3px 3px' : '7px 8px',
          borderRadius: placement === 'topbar' ? 999 : 'var(--radius-1)',
          border: `1px solid ${
            hovered
              ? 'var(--aurora-border-strong)'
              : 'color-mix(in srgb, var(--aurora-border-default) 55%, var(--aurora-page-bg))'
          }`,
          background: hovered
            ? 'var(--aurora-hover-bg)'
            : 'var(--gw0-0_40)',
          boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.035)',
          fontFamily: 'inherit',
          cursor: 'pointer',
          minWidth: 0,
          justifyContent: collapsed ? 'center' : undefined,
          transition: 'border-color 150ms, background 150ms',
        }}
      >
        <div
          title={
            session.status === 'authenticated'
              ? 'Session active'
              : 'No active browser session'
          }
          style={{
            position: 'relative',
            width: placement === 'topbar' ? 28 : 30,
            height: placement === 'topbar' ? 28 : 30,
            flexShrink: 0,
            borderRadius: 999,
            display: 'grid',
            placeItems: 'center',
            background:
              'color-mix(in srgb, var(--aurora-accent-primary) 16%, var(--aurora-panel-medium))',
            border: '1px solid color-mix(in srgb, var(--aurora-accent-primary) 30%, transparent)',
            fontSize: 11,
            fontWeight: 700,
            color: 'var(--aurora-accent-strong)',
          }}
        >
          <LabbyAvatarImage />
          <span
            style={{
              position: 'absolute',
              right: -1,
              bottom: -1,
              width: 8,
              height: 8,
              borderRadius: 999,
              background: user ? 'var(--aurora-success)' : 'var(--aurora-warn)',
              boxShadow: `0 0 4px ${user ? 'var(--aurora-success)' : 'var(--aurora-warn)'}, 0 0 0 2px ${CHROME_BG}`,
            }}
          />
        </div>

        {placement === 'topbar' ? (
          <ChevronDown size={12} strokeWidth={1.8} style={{ flexShrink: 0, color: 'var(--aurora-text-muted)' }} />
        ) : null}

        {collapsed ? null : (
          <>
            <div style={{ minWidth: 0, flex: 1, lineHeight: 1.3, textAlign: 'left' }}>
              <div
                style={{
                  fontSize: 12,
                  fontWeight: 650,
                  color: 'var(--aurora-text-primary)',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                }}
              >
                {name}
              </div>
              <div
                style={{
                  fontSize: 10.5,
                  color: 'var(--aurora-text-muted)',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                }}
              >
                {email}
              </div>
            </div>

          </>
        )}
      </button>
    </div>
  )
}


// ── Workspace switcher ────────────────────────────────────────────────────────

const workspaceRowStyle: React.CSSProperties = { width: '100%', display: 'grid', gridTemplateColumns: '30px 1fr 16px', alignItems: 'center', gap: 7, padding: '7px 8px', border: 0, borderRadius: 8, color: 'var(--aurora-text-primary)', textAlign: 'left', cursor: 'pointer' }

/**
 * Top-chrome workspace picker; its menu opens downward under the button. The
 * `brand` variant is the prototype's quiet "Personal · Space" line under the
 * wordmark.
 */
export function WorkspaceSwitcher({ variant = 'pill', suffix }: { variant?: 'pill' | 'brand'; suffix?: string } = {}) {
  const router = useRouter()
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const [open, setOpen] = React.useState(false)
  const rootRef = React.useRef<HTMLDivElement>(null)

  React.useEffect(() => {
    if (!open) return
    const onPointerDown = (event: MouseEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) setOpen(false)
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false)
    }
    window.addEventListener('mousedown', onPointerDown)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('mousedown', onPointerDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [open])

  const choose = (selection: { teamId?: string | null; projectId?: string | null }) => {
    if (switchWorkspace(selection)) {
      setOpen(false)
      router.push('/')
    }
  }
  const label = authority?.activeOwner.kind === 'personal'
    ? 'Personal'
    : authority?.projects.find(project => project.id === authority.activeOwner.id)?.name ?? authority?.activeOwner.id ?? 'No workspace'

  return (
    <div ref={rootRef} data-scopemenu="1" style={{ position: 'relative', flexShrink: 0 }}>
      {variant === 'brand' ? (
        <button type="button" aria-label="Switch workspace" aria-expanded={open} onClick={() => setOpen((value) => !value)} className="orbit-brand-switch">
          <span>{label}{suffix ? ` · ${suffix}` : ''}</span>
          <ChevronsUpDown size={12} strokeWidth={1.8} aria-hidden="true" />
        </button>
      ) : (
      <button
        type="button"
        aria-label="Switch workspace"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        style={{
          height: 36, maxWidth: 200, borderRadius: 'var(--radius-pill)',
          border: '1px solid color-mix(in srgb, var(--aurora-border-default) 55%, var(--aurora-page-bg))',
          background: 'var(--gw0-0_40)', color: 'var(--aurora-text-primary)',
          display: 'flex', alignItems: 'center', gap: 8, padding: '0 10px 0 4px',
          cursor: 'pointer', fontFamily: 'inherit',
        }}
      >
        <span style={{ width: 26, height: 26, borderRadius: 999, display: 'grid', placeItems: 'center', flexShrink: 0, overflow: 'hidden', border: '1px solid color-mix(in srgb,var(--aurora-accent-primary) 34%,transparent)', color: 'var(--aurora-accent-strong)', fontSize: 9, fontWeight: 700 }}>
          {authority?.activeOwner.kind === 'team' ? authority.activeOwner.id.slice(0, 2).toUpperCase() : <LabbyAvatarImage />}
        </span>
        <strong data-hide-mobile style={{ minWidth: 0, fontSize: 12, fontWeight: 650, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{label}</strong>
        <ChevronsUpDown size={12} strokeWidth={1.8} color="var(--aurora-text-muted)" />
      </button>
      )}
      {open ? (
        <div data-anim="menu" style={{ position: 'absolute', zIndex: 70, top: 'calc(100% + 4px)', [variant === 'brand' ? 'left' : 'right']: 0, width: 240, padding: 5, borderRadius: 11, border: '1px solid var(--aurora-border-strong)', background: 'linear-gradient(180deg, var(--aurora-panel-strong-top), var(--aurora-panel-strong))', boxShadow: 'var(--aurora-shadow-strong), inset 0 1px 0 rgba(255,255,255,.05)' }}>
          <button type="button" data-menurow="1" disabled={!authority} aria-disabled={!authority} title={authority ? undefined : 'Workspace selection is unavailable until the server projects your authority.'} onClick={() => choose({})} style={{ ...workspaceRowStyle, background: authority?.activeOwner.kind === 'personal' ? 'var(--aurora-selected-bg)' : 'transparent', cursor: authority ? 'pointer' : 'not-allowed', opacity: authority ? 1 : 0.55 }}>
            <span style={{ width: 28, height: 28, borderRadius: 999, display: 'grid', placeItems: 'center', overflow: 'hidden' }}><LabbyAvatarImage /></span>
            <span><strong style={{ display: 'block', fontSize: 12.5 }}>Personal</strong><small style={{ display: 'block', maxWidth: 140, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', color: 'var(--aurora-text-muted)' }}>your private workspace</small></span>
            {authority?.activeOwner.kind === 'personal' ? <Check size={14} color="var(--aurora-accent-strong)" /> : null}
          </button>
          {authority && authority.teams.length === 0 ? <p className="px-2 py-2 text-[11px] text-aurora-text-muted">You are not currently a member of a Team.</p> : null}
          {authority?.teams.map((team) => (
            <button key={team.id} type="button" data-menurow="1" onClick={() => choose({ teamId: team.id })} style={{ ...workspaceRowStyle, background: authority.activeTeamId === team.id ? 'var(--aurora-selected-bg)' : 'transparent' }}>
              <span style={{ width: 27, height: 27, borderRadius: 7, display: 'grid', placeItems: 'center', background: 'color-mix(in srgb,var(--aurora-success) 12%,transparent)', border: '1px solid color-mix(in srgb,var(--aurora-success) 30%,transparent)', color: 'var(--aurora-success)', fontSize: 10 }}>{team.id.slice(0, 2).toUpperCase()}</span>
              <span><strong style={{ display: 'block', fontSize: 12.5 }}>{team.id}</strong><small style={{ color: 'var(--aurora-text-muted)' }}>{team.role}</small></span>
              {authority.activeTeamId === team.id ? <Check size={14} color="var(--aurora-accent-strong)" /> : null}
            </button>
          ))}
          {authority?.projects.map((project) => (
            <button key={project.id} type="button" data-menurow="1" onClick={() => choose({ projectId: project.id })} style={{ ...workspaceRowStyle, background: authority.activeProjectId === project.id ? 'var(--aurora-selected-bg)' : 'transparent' }}>
              <span style={{ width: 27, height: 27, borderRadius: 7, display: 'grid', placeItems: 'center', background: 'color-mix(in srgb,var(--aurora-accent-primary) 12%,transparent)', border: '1px solid color-mix(in srgb,var(--aurora-accent-primary) 30%,transparent)', color: 'var(--aurora-accent-primary)', fontSize: 10 }}>PR</span>
              <span style={{ minWidth: 0 }}><strong style={{ display: 'block', fontSize: 12.5, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{project.name ?? project.id}</strong><small style={{ display: 'block', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', color: 'var(--aurora-text-muted)' }}>{project.name ? `${project.id} · ` : ''}{project.role} · project</small></span>
              {authority.activeProjectId === project.id ? <Check size={14} color="var(--aurora-accent-strong)" /> : null}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  )
}
