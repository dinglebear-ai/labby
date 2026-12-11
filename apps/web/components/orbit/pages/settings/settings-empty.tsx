import type { ReactNode } from 'react'

/** A settings row area that says plainly what this gateway does not report. */
export function SettingsNotReported({ children }: { children: ReactNode }): React.ReactElement {
  return <p className="hs-not-reported">{children}</p>
}
