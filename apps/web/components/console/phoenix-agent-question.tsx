import { ExternalLink } from 'lucide-react'
import { Button } from '@/components/ui/button'
import type { PhoenixLink, PhoenixPendingInput } from '@/lib/api/phoenix-agent-host-projection'

/** The whole address, with the site that it goes to standing out. */
function Address({ link }: { link: PhoenixLink }) {
  if (!link.host) return <span className="phoenix-meta break-all">{link.url}</span>
  const start = link.url.indexOf('//') + 2
  return <span className="phoenix-meta break-all">{link.url.slice(0, start)}<strong className="text-aurora-text-primary">{link.host}</strong>{link.url.slice(start + link.host.length)}</span>
}

/** A question the agent waits on, or a link it asks the operator to open. */
export function PhoenixAgentQuestion({ request, onAnswer }: { request: PhoenixPendingInput; onAnswer: (response: 'accept' | 'decline') => void }) {
  const { link, message } = request
  const decline = <Button type="button" size="sm" variant="outline" onClick={() => onAnswer('decline')}>Decline</Button>
  if (!link) return <section aria-label="Agent question" data-phoenix-approval="question" className="phoenix-approval">
    <span className="phoenix-eyebrow">QUESTION</span>
    <span className="text-sm font-medium break-words">{message}</span>
    <span className="phoenix-meta">Phoenix can&apos;t answer agent questions yet, so the turn waits until you decline it or stop the turn.</span>
    <div className="flex flex-wrap gap-1.5">{decline}</div>
  </section>
  return <section aria-label="Link from the agent" data-phoenix-approval="link" className="phoenix-approval">
    <span className="phoenix-eyebrow">LINK TO OPEN</span>
    <span className="text-sm font-medium break-words">{message}</span>
    <Address link={link}/>
    {link.warning && <span className="text-xs text-aurora-warn">{link.warning}</span>}
    <span className="phoenix-meta">{link.host ? 'The agent waits until you say that you opened it.' : 'The agent waits until you decline it or stop the turn.'}</span>
    <div className="flex flex-wrap gap-1.5">
      {link.host && <>
        <Button asChild size="sm" data-visible-label><a href={link.url} target="_blank" rel="noopener noreferrer" aria-label={`Open ${link.host} in a new tab`}><ExternalLink aria-hidden="true" size={13}/>Open link</a></Button>
        <Button type="button" size="sm" variant="outline" onClick={() => onAnswer('accept')}>I opened it</Button>
      </>}
      {decline}
    </div>
  </section>
}
