'use client'

import * as React from 'react'
import Link from 'next/link'
import { usePathname } from 'next/navigation'
import { BookOpen, Check, ChevronsUpDown, Lock, LogOut, Moon, Settings, Sun } from 'lucide-react'
import { useTheme } from 'next-themes'
import { toast } from 'sonner'

import { mayOpenPage } from '@/components/auth/page-access'
import { sessionPrimaryEmail } from '@/lib/auth/session-presenter'
import { getBrowserSessionContextIdentity } from '@/lib/auth/session-store'
import { LogoutRevocationError, WorkspaceSelectionError, logoutBrowserSession, selectSessionWorkspace, useBrowserSession } from '@/lib/auth/session'

/** Two-letter initials for the account avatar, as the prototype draws it. */
export function accountInitials(name: string): string {
  const parts = name.split(/[\s._-]+/).filter(Boolean)
  const letters = parts.length > 1 ? parts[0][0] + parts[1][0] : name.slice(0, 2)
  return (letters || '?').toUpperCase()
}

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

/** A held Escape repeats. Until another key is pressed, the repeats belong to the press that closed the menu. */
function ignoreHeldEscape(event: KeyboardEvent) {
  if (event.key === 'Escape' && event.repeat) event.preventDefault()
  else window.removeEventListener('keydown', ignoreHeldEscape, true)
}

/**
 * Open state and keyboard behaviour shared by the two top-bar menus. Escape
 * and arrow keys are taken in the capture phase: the shell listens for Escape
 * on the same window, and an open menu has to come first. Going to another page
 * or moving focus elsewhere closes the menu, so it never holds keys that belong
 * to a field or dialog.
 */
function useTopbarMenu() {
  const [open, setOpen] = React.useState(false)
  const rootRef = React.useRef<HTMLDivElement>(null)
  const triggerRef = React.useRef<HTMLButtonElement>(null)
  const menuId = React.useId()
  const pathname = usePathname()

  React.useEffect(() => setOpen(false), [pathname])

  React.useEffect(() => {
    if (!open) return
    const closeIfOutside = (event: MouseEvent | FocusEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) setOpen(false)
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        window.addEventListener('keydown', ignoreHeldEscape, true)
        triggerRef.current?.focus()
        setOpen(false)
        return
      }
      if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key) || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return
      // Safari leaves focus on the body when a button is clicked.
      if (!rootRef.current || (event.target !== document.body && !rootRef.current.contains(event.target as Node))) return
      const rows = [...rootRef.current.querySelectorAll<HTMLElement>('[data-menurow="1"]:not([disabled])')]
      if (!rows.length) return
      event.preventDefault()
      const at = rows.indexOf(document.activeElement as HTMLElement)
      const next = event.key === 'Home' ? 0
        : event.key === 'End' ? rows.length - 1
        : event.key === 'ArrowDown' ? (at + 1) % rows.length
        : at <= 0 ? rows.length - 1 : at - 1
      rows[next].focus()
    }
    window.addEventListener('mousedown', closeIfOutside)
    window.addEventListener('focusin', closeIfOutside)
    window.addEventListener('keydown', onKey, true)
    return () => {
      window.removeEventListener('mousedown', closeIfOutside)
      window.removeEventListener('focusin', closeIfOutside)
      window.removeEventListener('keydown', onKey, true)
    }
  }, [open])

  return { open, setOpen, rootRef, triggerRef, menuId }
}

// ── Account card ──────────────────────────────────────────────────────────────

export function AccountMenu({ placement = 'sidebar' }: { placement?: 'sidebar' | 'topbar' }) {
  const session = useBrowserSession()
  const { open, setOpen, rootRef, triggerRef, menuId } = useTopbarMenu()
  const [signingOut, setSigningOut] = React.useState(false)
  const { resolvedTheme, setTheme } = useTheme()
  const [mounted, setMounted] = React.useState(false)

  React.useEffect(() => setMounted(true), [])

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
      <button
        type="button"
        ref={triggerRef}
        className="orbit-avatar"
        onClick={() => setOpen((value) => !value)}
        aria-haspopup="menu"
        aria-controls={open ? menuId : undefined}
        aria-expanded={open}
        aria-label="Account menu"
        title={user ? email : 'No active browser session'}
      >
        {accountInitials(name)}
      </button>

      {open ? (
        <div
          id={menuId}
          role="menu"
          aria-label="Account"
          // The rows show shell keys (⌘,), so those keep working from inside.
          data-shell-keys
          data-anim="menu"
          className="aurora-scrollbar"
          style={{
            position: 'fixed',
            top: placement === 'topbar' ? 76 : undefined,
            right: placement === 'topbar' ? 24 : undefined,
            bottom: placement === 'sidebar' ? 64 : undefined,
            left: placement === 'sidebar' ? 10 : undefined,
            width: 236,
            // Keeps 10px of the screen free past the menu's far edges; a taller menu scrolls.
            maxWidth: placement === 'topbar' ? 'calc(100vw - 34px)' : 'calc(100vw - 20px)',
            maxHeight: placement === 'topbar' ? 'calc(100dvh - 86px)' : 'calc(100dvh - 74px)',
            zIndex: 70,
            borderRadius: 'var(--radius-2)',
            border:
              '1px solid color-mix(in srgb, var(--aurora-border-default) 45%, var(--aurora-page-bg))',
            background:
              'linear-gradient(180deg, var(--aurora-panel-strong-top), var(--aurora-panel-strong))',
            boxShadow: 'var(--aurora-shadow-strong), inset 0 1px 0 rgba(255,255,255,0.05)',
            overflowX: 'hidden',
            overflowY: 'auto',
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
                {user ? `Signed in · ${session.status === 'authenticated' && session.isAdmin ? 'lab:admin' : 'lab'}` : email}
              </div>
            </div>
          </div>

          <div style={{ padding: 5 }}>
            <button
              type="button"
              role="menuitem"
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
              <span style={{ flex: 1, whiteSpace: 'nowrap' }}>{isDark ? 'Light appearance' : 'Dark appearance'}</span>
            </button>
            {mayOpenPage(session, '/settings') ? (
            <Link
              href="/settings"
              role="menuitem"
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
              <kbd className="orbit-kbd" aria-hidden="true">⌘,</kbd>
            </Link>
            ) : null}
            {mayOpenPage(session, '/settings/credentials') ? (
            <Link href="/settings/credentials" role="menuitem" data-menurow="1" onClick={() => setOpen(false)} style={{ ...menuRowStyle, textDecoration: 'none' }}>
              <span style={{ flexShrink: 0, display: 'grid', placeItems: 'center', width: 16, height: 16 }}><Lock size={14} strokeWidth={1.7} /></span>
              <span style={{ flex: 1, whiteSpace: 'nowrap' }}>Credentials and tokens</span>
            </Link>
            ) : null}
            {mayOpenPage(session, '/docs') ? (
            <Link href="/docs" role="menuitem" data-menurow="1" onClick={() => setOpen(false)} style={{ ...menuRowStyle, textDecoration: 'none' }}>
              <span style={{ flexShrink: 0, display: 'grid', placeItems: 'center', width: 16, height: 16 }}><BookOpen size={14} strokeWidth={1.7} /></span>
              <span style={{ flex: 1, whiteSpace: 'nowrap' }}>Docs</span>
            </Link>
            ) : null}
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
                role="menuitem"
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
    </div>
  )
}


// ── Workspace switcher ────────────────────────────────────────────────────────

const workspaceRowStyle: React.CSSProperties = { width: '100%', display: 'grid', gridTemplateColumns: '30px 1fr 16px', alignItems: 'center', gap: 7, padding: '7px 8px', border: 0, borderRadius: 8, color: 'var(--aurora-text-primary)', textAlign: 'left', cursor: 'pointer' }

/** The workspace just chosen here, for the switcher that the change of workspace mounts. */
let arrival: { name: string; context: string } | null = null

/**
 * Top-chrome workspace picker; its menu opens downward under the button. The
 * `brand` variant is the prototype's quiet "Personal · Space" line under the
 * wordmark.
 */
export function WorkspaceSwitcher({ variant = 'pill', suffix }: { variant?: 'pill' | 'brand'; suffix?: string } = {}) {
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const { open, setOpen, rootRef, triggerRef, menuId } = useTopbarMenu()

  // The prototype re-scopes in place: no navigation, just a "Now showing" toast.
  const choose = (selection: { teamId?: string | null; projectId?: string | null }, name: string) => {
    const before = getBrowserSessionContextIdentity()
    if (!switchWorkspace(selection)) return
    triggerRef.current?.focus()
    setOpen(false)
    const context = getBrowserSessionContextIdentity()
    // On a change AuthBootstrap replaces the whole page, this button and the
    // toaster included, so the new switcher takes the focus and says it.
    if (context === before) toast.success(`Now showing ${name}`)
    else arrival = { name, context }
  }
  React.useEffect(() => {
    const arrived = arrival
    arrival = null
    if (!arrived || arrived.context !== getBrowserSessionContextIdentity()) return
    triggerRef.current?.focus()
    // The new page's toaster starts to listen in an effect that runs after this one.
    queueMicrotask(() => toast.success(`Now showing ${arrived.name}`))
  }, [triggerRef])
  const label = authority?.activeOwner.kind === 'personal'
    ? 'Personal'
    : authority?.projects.find(project => project.id === authority.activeOwner.id)?.name ?? authority?.activeOwner.id ?? 'No workspace'

  return (
    <div ref={rootRef} data-scopemenu="1" style={{ position: 'relative', flexShrink: 0 }}>
      {variant === 'brand' ? (
        <button ref={triggerRef} type="button" aria-label="Switch workspace" aria-haspopup="menu" aria-controls={open ? menuId : undefined} aria-expanded={open} onClick={() => setOpen((value) => !value)} className="orbit-brand-switch">
          <span>{label}{suffix ? ` · ${suffix}` : ''}</span>
          <ChevronsUpDown size={12} strokeWidth={1.8} aria-hidden="true" />
        </button>
      ) : (
      <button
        ref={triggerRef}
        type="button"
        aria-label="Switch workspace"
        aria-haspopup="menu"
        aria-controls={open ? menuId : undefined}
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
        <div id={menuId} role="menu" aria-label="Scope" data-anim="menu" className="aurora-scrollbar" style={{ maxHeight: 'calc(100dvh - 96px)', overflowY: 'auto', position: 'absolute', zIndex: 70, top: 'calc(100% + 4px)', [variant === 'brand' ? 'left' : 'right']: 0, width: 280, padding: 5, borderRadius: 11, border: '1px solid var(--aurora-border-strong)', background: 'linear-gradient(180deg, var(--aurora-panel-strong-top), var(--aurora-panel-strong))', boxShadow: 'var(--aurora-shadow-strong), inset 0 1px 0 rgba(255,255,255,.05)' }}>
          <div className="orbit-eyebrow" style={{ padding: '8px 8px 6px' }}>Show me</div>
          <button type="button" role="menuitem" data-menurow="1" disabled={!authority} aria-disabled={!authority} title={authority ? undefined : 'Workspace selection is unavailable until the server projects your authority.'} onClick={() => choose({}, 'Personal')} style={{ ...workspaceRowStyle, background: authority?.activeOwner.kind === 'personal' ? 'var(--aurora-selected-bg)' : 'transparent', cursor: authority ? 'pointer' : 'not-allowed', opacity: authority ? 1 : 0.55 }}>
            <span style={{ width: 28, height: 28, borderRadius: 999, display: 'grid', placeItems: 'center', overflow: 'hidden' }}><LabbyAvatarImage /></span>
            <span><strong style={{ display: 'block', fontSize: 12.5 }}>Personal</strong><small style={{ display: 'block', maxWidth: 140, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', color: 'var(--aurora-text-muted)' }}>Only what you own</small></span>
            {authority?.activeOwner.kind === 'personal' ? <Check size={14} color="var(--aurora-accent-strong)" /> : null}
          </button>
          {authority && authority.teams.length === 0 ? <p className="px-2 py-2 text-[11px] text-aurora-text-muted">You are not currently a member of a Team.</p> : null}
          {authority?.teams.map((team) => (
            <button key={team.id} type="button" role="menuitem" data-menurow="1" onClick={() => choose({ teamId: team.id }, team.id)} style={{ ...workspaceRowStyle, background: authority.activeTeamId === team.id ? 'var(--aurora-selected-bg)' : 'transparent' }}>
              <span style={{ width: 27, height: 27, borderRadius: 7, display: 'grid', placeItems: 'center', background: 'color-mix(in srgb,var(--aurora-success) 12%,transparent)', border: '1px solid color-mix(in srgb,var(--aurora-success) 30%,transparent)', color: 'var(--aurora-success)', fontSize: 10 }}>{team.id.slice(0, 2).toUpperCase()}</span>
              <span style={{ minWidth: 0 }}><strong style={{ display: 'block', fontSize: 12.5, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{team.id}</strong><small style={{ color: 'var(--aurora-text-muted)' }}>Team · {team.role}</small></span>
              {authority.activeTeamId === team.id ? <Check size={14} color="var(--aurora-accent-strong)" /> : null}
            </button>
          ))}
          {authority?.projects.map((project) => (
            <button key={project.id} type="button" role="menuitem" data-menurow="1" onClick={() => choose({ projectId: project.id }, project.name ?? project.id)} style={{ ...workspaceRowStyle, background: authority.activeProjectId === project.id ? 'var(--aurora-selected-bg)' : 'transparent' }}>
              <span style={{ width: 27, height: 27, borderRadius: 7, display: 'grid', placeItems: 'center', background: 'color-mix(in srgb,var(--aurora-accent-primary) 12%,transparent)', border: '1px solid color-mix(in srgb,var(--aurora-accent-primary) 30%,transparent)', color: 'var(--aurora-accent-primary)', fontSize: 10 }}>PR</span>
              <span style={{ minWidth: 0 }}><strong style={{ display: 'block', fontSize: 12.5, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{project.name ?? project.id}</strong><small style={{ display: 'block', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', color: 'var(--aurora-text-muted)' }}>{project.name ? `${project.id} · ` : ''}{project.role} · project</small></span>
              {authority.activeProjectId === project.id ? <Check size={14} color="var(--aurora-accent-strong)" /> : null}
            </button>
          ))}
          <div style={{ height: 1, margin: '5px 4px', background: 'color-mix(in srgb, var(--aurora-border-default) 60%, transparent)' }} />
          <Link href="/settings/teams" role="menuitem" data-menurow="1" onClick={() => setOpen(false)} style={{ ...workspaceRowStyle, display: 'flex', textDecoration: 'none', fontSize: 12.5 }}>Teams and invitations</Link>
        </div>
      ) : null}
    </div>
  )
}
