'use client'

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { useConsoleShell } from '@/components/console/console-shell-context'
import { useMayOpenPage } from '@/components/auth/page-access'
import { ORBIT_SHORTCUTS } from '@/components/console/orbit-shortcuts'

/** The `?` sheet of console shortcuts, rendered from the same table the handler documents. */
export function OrbitShortcutsDialog() {
  const { shortcutsOpen, setShortcutsOpen, shortcutsReturnFocus } = useConsoleShell()
  const mayOpen = useMayOpenPage()
  return (
    <Dialog open={shortcutsOpen} onOpenChange={setShortcutsOpen}>
      <DialogContent onCloseAutoFocus={(event) => {
        const opener = shortcutsReturnFocus.current
        shortcutsReturnFocus.current = null
        if (!opener?.isConnected || (document.activeElement && document.activeElement !== document.body)) return
        opener.focus()
        if (document.activeElement === opener) event.preventDefault()
      }}>
        <DialogHeader>
          <DialogTitle>Keyboard shortcuts</DialogTitle>
          <DialogDescription>On Windows and Linux, use Ctrl in place of ⌘.</DialogDescription>
        </DialogHeader>
        <dl style={{ display: 'grid', gridTemplateColumns: 'auto 1fr', gap: '10px 16px', margin: 0 }}>
          {ORBIT_SHORTCUTS.filter(row => row.keys !== '⌘,' || mayOpen('/settings')).map((row) => (
            <div key={row.keys} style={{ display: 'contents' }}>
              <dt><kbd className="orbit-kbd">{row.keys}</kbd></dt>
              <dd style={{ margin: 0, color: 'var(--aurora-text-muted)' }}>{row.label}</dd>
            </div>
          ))}
        </dl>
      </DialogContent>
    </Dialog>
  )
}
