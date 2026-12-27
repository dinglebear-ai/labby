import { CircleAlert } from 'lucide-react'

import { OrbitBanner, OrbitButton } from '@/components/orbit/orbit-page'
import type { AskedLabby, Recording } from '@/lib/api/agent-activity-client'

/** Says that a read failed. With `old`, what was read before is still shown. */
export function FailedRead({ message, old, loading, onRetry, staleMessage = 'What is shown below is from before and may not match what you picked.' }: { message: string; old: boolean; loading: boolean; onRetry: () => Promise<void>; staleMessage?: string }): React.ReactElement {
  return (
    <div role="alert" className="orbit-banner">
      <CircleAlert size={16} aria-hidden="true" className="shrink-0 text-aurora-error" />
      <span className="orbit-banner-text"><b>{message}</b>{old ? <> <span className="orbit-muted">{staleMessage}</span></> : null}</span>
      <span className="orbit-banner-action"><OrbitButton disabled={loading} onClick={() => void onRetry()}>Try again</OrbitButton></span>
    </div>
  )
}

/** Says that new records cannot be saved. */
export function NotSaved({ recording }: { recording: Recording }): React.ReactElement | null {
  if (recording.ok) return null
  return (
    <OrbitBanner title="Labby cannot save its records of sessions right now.">
      {recording.message ? `${recording.message} ` : null}Chats go on, and Labby keeps trying. The newest turns are not in the numbers until then.
    </OrbitBanner>
  )
}

/** Names the linked Labbys that are not in the numbers. */
export function MissingLabbys({ labbys }: { labbys: AskedLabby[] | undefined }): React.ReactElement | null {
  if (!labbys) return null
  const missing = labbys.filter((labby) => !labby.ok)
  if (!missing.length && labbys.length > 1) return null
  return (
    <ul aria-label="Linked Labbys" className="m-0 grid list-none gap-1 p-0 text-xs">
      {labbys.length <= 1 ? <li className="orbit-muted">You are signed in to no other Labby or device, so this is all.</li> : null}
      {missing.map((labby) => <li key={labby.name} className="text-aurora-warn">{labby.name ?? 'This Labby'} is not included: {labby.message ?? 'it did not answer.'}</li>)}
    </ul>
  )
}
