import { Suspense } from 'react'

import { AgentActivityPage } from '@/components/orbit/pages/workspace/agent-activity-page'

export default function Page(): React.ReactElement {
  return <Suspense><AgentActivityPage /></Suspense>
}
