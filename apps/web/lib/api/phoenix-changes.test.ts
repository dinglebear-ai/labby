import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'

import { HostError, addChangeset, changesetFile, scriptedAgentHost } from '../testing/agent-host-script.ts'
import { PhoenixAgentHost } from './phoenix-agent-host.ts'
import { MOST_READ, changeTotals, changedFiles, contentOf, PhoenixDiscardError } from './phoenix-changes.ts'

const SESSION = 'ahp-session:/s1'
const CHANGESET = 'ahp-changeset:/c1'

/** Phoenix with one chat read, whose folder has the changes of `prepare`. */
async function openChat(t: TestContext, prepare: (host: ReturnType<typeof scriptedAgentHost>) => void, retries: number[] = [5, 5, 5]) {
  const host = scriptedAgentHost()
  prepare(host)
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], retries)
  t.after(() => phoenix.shutdown())
  await phoenix.read(SESSION)
  const when = (ready: () => boolean) => t.waitFor(() => assert.ok(ready(), String(ready)), { timeout: 5_000 })
  return { host, phoenix, when, files: () => (phoenix.fileChanges(SESSION) ?? []).flatMap((folder) => changedFiles(folder).map((file) => file.path)) }
}

test('a file reads by its path in the folder, as new, deleted or changed, with its lines and nonce', () => {
  const files = [
    changesetFile('src/b c.rs', { diff: { added: 3, removed: 1 } }),
    changesetFile('a.txt', { before: false, diff: null, size: 99 }),
    changesetFile('gone.txt', { after: false, nonce: '' }),
    changesetFile('lib.rs', { folder: '/work/apple' }),
  ]
  const folder = { uri: CHANGESET, label: '', folder: '/work/app', state: { status: 'ready', files } as never }
  assert.deepEqual(changedFiles(folder), [
    { id: 'file:///work/apple/lib.rs', path: '/work/apple/lib.rs', kind: 'changed', added: 1, removed: 1, nonce: 'n1', before: 'labby-changeset-blob:/lib.rs', after: 'file:///work/apple/lib.rs', size: 10 },
    { id: 'file:///work/app/a.txt', path: 'a.txt', kind: 'new', nonce: 'n1', after: 'file:///work/app/a.txt', size: 99 },
    { id: 'file:///work/app/gone.txt', path: 'gone.txt', kind: 'deleted', added: 1, removed: 1, before: 'labby-changeset-blob:/gone.txt' },
    { id: 'file:///work/app/src/b%20c.rs', path: 'src/b c.rs', kind: 'changed', added: 3, removed: 1, nonce: 'n1', before: 'labby-changeset-blob:/src/b c.rs', after: 'file:///work/app/src/b%20c.rs', size: 10 },
  ])
  assert.deepEqual(changeTotals([folder, { ...folder, state: undefined }]), { files: 4, added: 5, removed: 3 })
})

test('contents are text, binary or too large, also from a host that sends the whole file', () => {
  assert.deepEqual(contentOf({ data: 'a', encoding: 'utf-8', size: 1 }), { kind: 'text', text: 'a' })
  assert.deepEqual(contentOf({ data: 'AAAA', encoding: 'base64', size: 9 }), { kind: 'binary' })
  assert.deepEqual(contentOf({ data: 'a', encoding: 'utf-8', size: MOST_READ + 1 }), { kind: 'large', size: MOST_READ + 1 })
  assert.equal(contentOf({ data: 'a'.repeat(MOST_READ + 1), encoding: 'utf-8' }).kind, 'large')
})

test('the changes are subscribed to only while somebody follows them, and kept up to date', async (t) => {
  const { host, phoenix, when, files } = await openChat(t, (host) => { addChangeset(host, [changesetFile('a.rs')]) })
  assert.deepEqual(phoenix.fileChanges(SESSION), [{ uri: CHANGESET, label: 'Uncommitted changes', folder: '/work/app' }])
  assert.deepEqual(host.watched('ahp-changeset:'), [])
  const [first, second] = [phoenix.followChanges(SESSION), phoenix.followChanges(SESSION)]
  await when(() => files().length === 1)
  assert.equal(phoenix.fileChanges(SESSION), phoenix.fileChanges(SESSION), 'the same object until it differs')
  host.tell(CHANGESET, { type: 'changeset/fileSet', file: changesetFile('b.rs') }, { type: 'changeset/fileRemoved', fileId: changesetFile('a.rs').id })
  await when(() => files().join() === 'b.rs')
  first()
  first()
  assert.deepEqual(host.watched('ahp-changeset:'), [CHANGESET])
  second()
  await when(() => host.watched('ahp-changeset:').length === 0)
  assert.deepEqual(files(), [], 'what was seen before does not pass for what is there now')
  host.channels[CHANGESET] = { status: 'ready', files: [] }
  phoenix.followChanges(SESSION)
  await when(() => phoenix.fileChanges(SESSION)?.[0].state?.status === 'ready')
  assert.deepEqual(files(), [])
})

test('one that is let go before the host answered does not stay subscribed', async (t) => {
  let answer = () => {}
  const { host, phoenix, when } = await openChat(t, (host) => {
    addChangeset(host, [])
    const state = host.channels[CHANGESET]
    const { subscribe } = { subscribe: async ({ channel }: { channel?: string }) => ({ snapshot: { resource: channel, fromSeq: 0, state } }) }
    host.answers.subscribe = async (params) => {
      if (!params.channel?.startsWith('ahp-changeset:')) return { snapshot: { resource: params.channel, fromSeq: 0, state: params.channel?.startsWith('ahp-chat:') ? { resource: params.channel, turns: [] } : { lifecycle: 'ready', chats: [], defaultChat: 'ahp-chat:/s1', ...host.state[SESSION] } } }
      await new Promise<void>((resolve) => { answer = resolve })
      return subscribe(params)
    }
  })
  phoenix.followChanges(SESSION)()
  await when(() => host.watched('ahp-changeset:').length === 1)
  answer()
  await when(() => host.watched('ahp-changeset:').length === 0)
})

test('changes come back after a dropped connection, by the address they have then', async (t) => {
  const { host, phoenix, when, files } = await openChat(t, (host) => { addChangeset(host, [changesetFile('a.rs')]) }, [400, 5])
  phoenix.followChanges(SESSION)
  await when(() => files().length === 1)
  // A restarted Labby names its changesets anew.
  host.state = {}
  host.channels = {}
  addChangeset(host, [changesetFile('b.rs')], { id: 'c2' })
  host.drop()
  await when(() => !phoenix.online())
  await assert.rejects(phoenix.discardChange(CHANGESET, { id: 'file:///work/app/a.rs', nonce: 'n1' }), /nothing was changed/)
  await when(() => phoenix.online() && files().join() === 'b.rs')
  assert.equal(phoenix.fileChanges(SESSION)?.[0].uri, 'ahp-changeset:/c2')
})

test('a folder that comes or goes is followed as well', async (t) => {
  const { host, phoenix, when, files } = await openChat(t, (host) => { addChangeset(host, [changesetFile('a.rs')]) })
  phoenix.followChanges(SESSION)
  await when(() => files().length === 1)
  host.channels['ahp-changeset:/c2'] = { status: 'ready', files: [changesetFile('x.md', { folder: '/work/docs' })] }
  host.tell(SESSION, { type: 'session/changesetsChanged', changesets: [{ label: 'Uncommitted changes in docs', uriTemplate: 'ahp-changeset:/c2', description: '/work/docs', changeKind: 'uncommitted' }] })
  await when(() => files().join() === 'x.md')
  await when(() => host.watched('ahp-changeset:').join() === 'ahp-changeset:/c2')
})

test('a changeset that cannot be opened says why, and is tried again when somebody comes back to it', async (t) => {
  const { host, phoenix, when } = await openChat(t, (host) => { addChangeset(host, []); delete host.channels[CHANGESET] })
  const stop = phoenix.followChanges(SESSION)
  await when(() => phoenix.fileChanges(SESSION)?.[0].error === 'channel not found: ahp-changeset:/c1')
  host.channels[CHANGESET] = { status: 'ready', files: [] }
  stop()
  phoenix.followChanges(SESSION)
  await when(() => phoenix.fileChanges(SESSION)?.[0].state?.status === 'ready')
  assert.equal(phoenix.fileChanges(SESSION)?.[0].error, undefined)
})

test('a chat without a folder has no changes to follow', async (t) => {
  const { host, phoenix } = await openChat(t, () => {})
  phoenix.followChanges(SESSION)
  assert.equal(phoenix.fileChanges(SESSION), undefined)
  assert.deepEqual(host.watched('ahp-changeset:'), [])
})

test('contents are read in one part of a limited size', async (t) => {
  const { host, phoenix } = await openChat(t, (host) => { host.answers.resourceRead = () => ({ data: 'hi', encoding: 'utf-8', size: 2 }) })
  assert.deepEqual(await phoenix.readContent('file:///work/app/a.rs'), { kind: 'text', text: 'hi' })
  assert.deepEqual(host.requests.at(-1)?.params, { channel: 'ahp-root://', uri: 'file:///work/app/a.rs', encoding: 'utf-8', position: 0, length: MOST_READ })
})

test('one file is discarded as it was shown, and a refusal says why', async (t) => {
  const { host, phoenix } = await openChat(t, (host) => { host.answers.invokeChangesetOperation = () => ({}) })
  const file = { id: 'file:///work/app/a.rs', nonce: 'seen' }
  await phoenix.discardChange(CHANGESET, file)
  assert.deepEqual(host.requests.at(-1)?.params, { channel: CHANGESET, operationId: 'revert', target: { kind: 'resource', resource: file.id, nonce: 'seen' } })
  const refusal = async (error: Error) => {
    host.answers.invokeChangesetOperation = () => { throw error }
    return phoenix.discardChange(CHANGESET, file).then(() => undefined, (reason: PhoenixDiscardError) => {
      assert.equal(reason.unknown, false)
      return [reason instanceof PhoenixDiscardError, reason.message, reason.changed]
    })
  }
  assert.deepEqual(await refusal(new HostError(-32011, 'this file has changed since it was shown')), [true, 'this file has changed since it was shown', true])
  assert.deepEqual(await refusal(new HostError(-32600, 'this is a link, and only plain files can be put back')), [true, 'this is a link, and only plain files can be put back', false])
})

test('when the connection drops during a discard, nobody knows whether it happened', async (t) => {
  const { host, phoenix, when } = await openChat(t, (host) => { host.answers.invokeChangesetOperation = () => new Promise(() => undefined) })
  const answer = assert.rejects(phoenix.discardChange(CHANGESET, { id: 'x', nonce: 'n' }), /may or may not have been discarded/)
  await when(() => host.log.some((line) => line.startsWith('invokeChangesetOperation')))
  host.drop()
  await answer
  assert.equal(host.requests.filter(({ method }) => method === 'invokeChangesetOperation').length, 1, 'it is not asked again')
})

test('a discard without an answer is told apart from a refusal, and the list is asked for anew', async (t) => {
  const { host, phoenix, when, files } = await openChat(t, (host) => {
    host.patience = 500
    addChangeset(host, [changesetFile('a.rs')])
    host.answers.invokeChangesetOperation = () => new Promise(() => undefined)
  })
  phoenix.followChanges(SESSION)
  await when(() => files().length === 1)
  host.channels[CHANGESET] = { status: 'ready', files: [] }
  const reason = await phoenix.discardChange(CHANGESET, { id: 'x', nonce: 'n' }).catch((reason: unknown) => reason)
  assert.ok(reason instanceof PhoenixDiscardError && reason.unknown)
  await when(() => phoenix.fileChanges(SESSION)?.[0].state?.files.length === 0)
  assert.deepEqual(host.watched('ahp-changeset:'), [CHANGESET])
})

test('a changeset whose answer does not come in time is let go, since the host can still take it up', async (t) => {
  const { host, phoenix, when } = await openChat(t, (host) => { host.patience = 500; addChangeset(host, []); host.mute = [CHANGESET] })
  phoenix.followChanges(SESSION)
  await when(() => phoenix.fileChanges(SESSION)?.[0].error !== undefined)
  assert.match(phoenix.fileChanges(SESSION)![0].error!, /did not answer/)
  await when(() => host.watched('ahp-changeset:').length === 0)
})

test('a chat that was closed elsewhere has no changes to wait for', async (t) => {
  const { host, phoenix, when, files } = await openChat(t, (host) => { addChangeset(host, [changesetFile('a.rs')]) })
  phoenix.followChanges(SESSION)
  await when(() => files().length === 1)
  host.notify('root/sessionRemoved', { channel: 'ahp-root://', session: SESSION })
  await when(() => phoenix.fileChanges(SESSION) === undefined)
})
