'use client'

import { useState } from 'react'
import useSWR from 'swr'

import { OrbitButton } from '@/components/orbit/orbit-page'
import { SettingsCard, SettingsRow, SettingsValue } from '@/components/settings/SettingsChrome'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { setupApi, type Backups, type BackupStep } from '@/lib/api/setup-client'
import { getBrowserSessionEpoch } from '@/lib/auth/session-store'
import { hasMockDataAuthMode } from '@/lib/auth/auth-mode'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

function Steps({ steps }: { steps: BackupStep[] }) {
  return <ol className="list-decimal space-y-2 pl-5 text-sm">{steps.map(step => (
    <li key={step.says}>{step.says}
      {step.command && <pre className="whitespace-pre-wrap break-all">{step.command}</pre>}
    </li>
  ))}</ol>
}

export function BackupSettingsPage(): React.ReactElement {
  const epoch = getBrowserSessionEpoch()
  const { data, error, isLoading, mutate } = useSWR(
    hasMockDataAuthMode() ? null : ['backups', epoch], setupApi.backups, { shouldRetryOnError: false },
  )
  const [folder, setFolder] = useState<string>()
  const [browse, setBrowse] = useState(false)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string>()
  const [checked, setChecked] = useState<Awaited<ReturnType<typeof setupApi.checkBackup>>>()
  const choices = useSWR(data && !data.requested_at ? ['backup.folder', epoch] : null,
    () => setupApi.suggest('backup.folder'), { shouldRetryOnError: false })
  const suggested = choices.data?.choices.find(item => item.recommended)?.value
  const location = folder ?? data?.folder ?? (typeof suggested === 'string' ? suggested : undefined)
  const folders = useSWR(browse ? ['settings-folders', epoch, folder] : null,
    () => setupApi.folders(folder), { shouldRetryOnError: false })
  const verdict = useSWR(location && location !== data?.folder ? ['check-folder', epoch, location] : null,
    () => setupApi.check('backup.folder', location), { shouldRetryOnError: false })

  async function change(run: () => Promise<Backups | Awaited<ReturnType<typeof setupApi.checkBackup>>>) {
    if (busy) return
    setBusy(true)
    setProblem(undefined)
    setChecked(undefined)
    try {
      const result = await run()
      if ('ok' in result) setChecked(result)
      else {
        await mutate(result, false)
        setBrowse(false)
        setFolder(undefined)
      }
    } catch (reason) {
      setProblem(reason instanceof Error ? reason.message : 'Backup action failed.')
    } finally {
      setBusy(false)
    }
  }

  const failure = error ?? choices.error ?? folders.error ?? verdict.error
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Backup settings" description="A backup contains every password and signing key in plain form. Keep it private and encrypt it before copying it.">
        {isLoading && <SettingsNotReported>Reading backups…</SettingsNotReported>}
        {(failure || problem) && <p className="hs-not-reported" role="alert">{problem ?? failure.message}</p>}
        {data && <>
          <SettingsRow label="Backup folder" layout="stacked" description={data.missing ?? 'Keep the recovery key separate from the backup.'}
            control={<>
              {data.folder && (data.requested_at || data.folder !== location) && <SettingsValue>{data.folder}</SettingsValue>}
              {data.key && <p>Recovery key file <SettingsValue>{data.key}</SettingsValue></p>}
              {!data.requested_at && <div className="flex min-w-0 flex-wrap items-center gap-2">
                <Select value={location ?? ''} onValueChange={setFolder} disabled={busy}>
                  <SelectTrigger aria-label="Choose backup folder" className="h-auto min-h-9 max-w-full whitespace-normal text-left [overflow-wrap:anywhere] *:data-[slot=select-value]:line-clamp-none"><SelectValue placeholder="Choose a private folder">{location}</SelectValue></SelectTrigger>
                  <SelectContent className="w-(--radix-select-trigger-width) [overflow-wrap:anywhere]">
                    {choices.data?.choices.map(item => <SelectItem key={String(item.value)} value={String(item.value)}>{item.label} · {item.detail}</SelectItem>)}
                  </SelectContent>
                </Select>
                <OrbitButton disabled={busy} onClick={() => { setBrowse(!browse); setFolder(undefined) }}>{browse ? 'Close folders' : 'Browse folders'}</OrbitButton>
                {browse && folders.data && <div className="max-h-52 w-full overflow-auto">
                  <p>{folders.data.problem ?? folders.data.path}</p>
                  {!folders.data.problem && <OrbitButton disabled={busy || folder === folders.data.path} onClick={() => setFolder(folders.data?.path)}>Use this folder</OrbitButton>}
                  {folders.data.parent && <OrbitButton onClick={() => setFolder(folders.data?.parent ?? undefined)}>Up one level</OrbitButton>}
                  {folders.data.folders.map(item => <OrbitButton key={item.path} onClick={() => setFolder(item.path)}>{item.name}</OrbitButton>)}
                  {folders.data.more && <p>Only the first folders are shown.</p>}
                </div>}
                {verdict.data && <p role={verdict.data.ok ? 'status' : 'alert'}>{verdict.data.says}</p>}
                {(!data.ready || location !== data.folder) &&
                  <OrbitButton disabled={busy || !location || (location !== data.folder && !verdict.data?.ok)}
                    onClick={() => void change(() => setupApi.prepareBackups(location))}>Prepare backup folder</OrbitButton>}
              </div>}
            </>} />
          <SettingsRow label={data.requested_at ? 'Backup requested' : 'Back up at next start'}
            description="Labby makes the backup before accepting writes. Requesting one does not restart the gateway."
            control={data.requested_at
              ? <OrbitButton disabled={busy} onClick={() => void change(setupApi.cancelBackup)}>Cancel request</OrbitButton>
              : <OrbitButton tone="primary" disabled={busy || !data.ready || location !== data.folder}
                  onClick={() => void change(setupApi.requestBackup)}>Request backup</OrbitButton>} />
        </>}
      </SettingsCard>
      {data && <SettingsCard title="Saved backups">
        {data.last?.problem && <p className="hs-not-reported" role="alert">Last backup failed. {data.last.problem}</p>}
        {!data.backups.length && <SettingsNotReported>No backups in this folder yet.</SettingsNotReported>}
        {data.backups.map(item => (
          <SettingsRow key={item.name} layout="stacked" label={item.name} description={item.path}
            control={<>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span>{item.complete ? item.files + ' files' : 'Incomplete'}</span>
                <OrbitButton disabled={busy || !data.ready} onClick={() => void change(() => setupApi.checkBackup(item.name))}>Check backup</OrbitButton>
              </div>
              {checked?.name === item.name && <p role={checked.ok ? 'status' : 'alert'}>{checked.says}</p>}
              {item.complete && <details>
                <summary className="min-h-9 cursor-pointer py-2">Restore offline</summary>
                <p>Before verifying or restoring, set <code>LABBY_RECOVERY_KEY_PATH</code> in your shell to the recovery key file’s absolute path.</p>
                <Steps steps={item.restore} />
              </details>}
            </>} />
        ))}
        {data.more && <p>Showing the 50 newest backups.</p>}
        {!!data.take_elsewhere.length && <SettingsRow layout="stacked" label="Encrypt and copy the newest backup" control={<Steps steps={data.take_elsewhere} />} />}
      </SettingsCard>}
    </>
  )
}
