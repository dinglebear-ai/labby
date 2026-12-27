import type { Metadata } from 'next'

import { CodeModeInspector } from '@/components/code-mode-app/code-mode-inspector'

export const dynamic = 'force-static'

export const metadata: Metadata = { title: 'Code Mode - Labby' }

export default function CodeModeMcpAppPage() {
  return <CodeModeInspector />
}
