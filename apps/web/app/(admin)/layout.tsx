import { AuthBootstrap } from '@/components/auth/auth-bootstrap'
import { ConsoleShell } from '@/components/console/console-shell'
import { PageTitle } from '@/components/console/page-title'
import { AppCommandPaletteEntry } from '@/components/app-command-palette-entry'
import { Toaster } from '@/components/ui/sonner'
import { CapabilityRouteBoundary } from '@/components/auth/capability-route-boundary'

export default function AdminLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return (
    <>
      <PageTitle />
      <AuthBootstrap>
        <ConsoleShell overlay={<AppCommandPaletteEntry />}>
          <CapabilityRouteBoundary>{children}</CapabilityRouteBoundary>
        </ConsoleShell>
      </AuthBootstrap>
      {/* A deferred sign-out error may arrive after the console unmounts. */}
      <Toaster />
    </>
  )
}
