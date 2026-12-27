'use client'

import Link from 'next/link'
import { ArrowUpRight } from 'lucide-react'
import { useMayOpenPage } from '@/components/auth/page-access'

/** Explain the existing failure; only link to a page the same route boundary permits. */
export function PhoenixUnavailableNotice({ reason, wayOut, onClose }: { reason: string; wayOut: { href: string; label: string }; onClose: () => void }) {
  const mayOpen = useMayOpenPage()
  return <div className="phoenix-unavailable"><h3>Session execution is unavailable</h3><p>{reason}</p>{mayOpen(wayOut.href) ? <Link href={wayOut.href} onClick={onClose} className="inline-flex items-center gap-1 self-start rounded-md py-1 text-xs font-semibold text-aurora-accent-strong hover:underline focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">{wayOut.label}<ArrowUpRight size={13}/></Link> : null}</div>
}
