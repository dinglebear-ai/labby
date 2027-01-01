import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { DISCARD, HostError, addChangeset, changesetFile, scriptedAgentHost, type ScriptedAgentHost } from '../../lib/testing/agent-host-script.ts'
import { PhoenixAgentHost, __setPhoenixHostForTests } from '../../lib/api/phoenix-agent-host.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

const SESSION = 'ahp-session:/s1'
const CHANGESET = 'ahp-changeset:/c1'

/** Phoenix on the chat “Shared chat” of a scripted host. */
async function openPhoenix(t: TestContext, prepare: (host: ScriptedAgentHost, contents: Record<string, string | object>) => void, retries: number[] = [300, 5]) {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const host = scriptedAgentHost()
  /** What stands at each address: a text, or a whole answer. */
  const contents: Record<string, string | object> = {}
  const reads: string[] = []
  host.answers.resourceRead = ({ uri }) => {
    reads.push(String(uri))
    const content = contents[String(uri)]
    if (content === undefined) throw new HostError(-32008, `not the content of a changed file: ${uri}`)
    return typeof content === 'string' ? { data: content, encoding: 'utf-8', size: content.length } : content
  }
  prepare(host, contents)
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], retries)
  __setPhoenixHostForTests(phoenix)
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability/>)
  t.after(async () => {
    await view.unmount()
    await phoenix.shutdown()
    __setPhoenixHostForTests(undefined)
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  })
  const settle = (ms = 30) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  const when = async (ready: () => boolean) => {
    for (let step = 0; step < 250 && !ready(); step += 1) await settle(20)
    assert.ok(ready(), String(ready))
  }
  const labelled = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].filter((button) => (button.getAttribute('aria-label') ?? button.textContent?.trim()) === label)
  const press = async (label: string) => {
    const [button] = labelled(label)
    assert.ok(button, `no button ${label}`)
    await act(async () => { button.focus(); button.click() })
    await settle()
  }
  const escape = async () => {
    await act(async () => { (document.activeElement ?? document.body).dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Escape' }) as unknown as Event) })
    await settle()
  }
  await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  await settle()
  await press('Switch Phoenix thread')
  await press('Shared chat')
  const entry = () => document.querySelector<HTMLButtonElement>('.phoenix-changes-entry')
  const dialog = () => document.querySelector<HTMLElement>('.phoenix-changes')
  const question = () => document.querySelector<HTMLElement>('[role=alertdialog]')
  return {
    host, contents, reads, phoenix, settle, when, press, escape, entry, dialog, question, labelled,
    openList: async () => {
      await when(() => entry() !== null)
      await act(async () => { entry()!.focus(); entry()!.click() })
      await settle()
    },
    files: () => [...document.querySelectorAll('.phoenix-change')].map((row) => row.querySelector('.phoenix-change-path')?.textContent),
    show: async (path: string) => {
      const row = [...document.querySelectorAll<HTMLButtonElement>('.phoenix-change')].find((each) => each.querySelector('.phoenix-change-path')?.textContent === path)
      assert.ok(row, `no file ${path}`)
      await act(async () => { row.focus(); row.click() })
      await settle()
    },
    lines: () => [...document.querySelectorAll('.phoenix-diff tbody tr')].map((row) => [...row.querySelectorAll('td')].map((cell) => cell.textContent?.trim()).join('|')),
    detail: () => document.querySelector('.phoenix-change-detail')?.textContent ?? '',
    discards: () => host.requests.filter(({ method }) => method === 'invokeChangesetOperation').map(({ params }) => params),
  }
}

const usual = (host: ScriptedAgentHost, contents: Record<string, string | object>) => {
  addChangeset(host, [changesetFile('src/main.rs', { diff: { added: 2, removed: 1 } })])
  contents['labby-changeset-blob:/src/main.rs'] = 'one\ntwo\nthree\n'
  contents['file:///work/app/src/main.rs'] = 'one\n2\nand\nthree\n'
}

test('the open chat says how many files changed, and shows what changed in one', async (t) => {
  const panel = await openPhoenix(t, usual)
  await panel.when(() => panel.entry()?.textContent?.includes('1 file changed') === true)
  assert.match(panel.entry()!.textContent!, /2 lines added, .*1 removed/)
  await panel.openList()
  assert.deepEqual(panel.files(), ['src/main.rs'])
  assert.match(panel.dialog()!.textContent!, /\/work\/app/)
  assert.deepEqual(panel.reads, [], 'contents are read for a file that is opened only')
  await panel.show('src/main.rs')
  assert.deepEqual(panel.lines(), ['1|1|Unchanged|one', '2||−Removed|two', '|2|+Added|2', '|3|+Added|and', '3|4|Unchanged|three'])
  assert.equal(document.querySelector('.phoenix-diff')?.getAttribute('tabindex'), '0', 'the keyboard can scroll it')
})

test('a file that changes while it is shown is read again, and shell edits show', async (t) => {
  const panel = await openPhoenix(t, usual)
  await panel.openList()
  await panel.show('src/main.rs')
  let answer = () => {}
  panel.host.answers.resourceRead = ({ uri }) => new Promise((resolve) => { const last = answer; answer = () => { last(); resolve({ data: uri === 'file:///work/app/src/main.rs' ? 'one\ntwo\nthree\nfour\n' : 'one\ntwo\nthree\n', encoding: 'utf-8', size: 9 }) } })
  panel.host.tell(CHANGESET, { type: 'changeset/fileSet', file: changesetFile('src/main.rs', { nonce: 'n2' }) }, { type: 'changeset/fileSet', file: changesetFile('made-in-a-shell.txt', { before: false, nonce: 's' }) })
  await panel.when(() => panel.files().length === 2)
  assert.deepEqual(panel.files(), ['made-in-a-shell.txt', 'src/main.rs'])
  assert.deepEqual(panel.lines(), [], 'the old difference is gone at once')
  assert.match(panel.detail(), /Reading the change/)
  await act(async () => answer())
  await panel.settle()
  assert.deepEqual(panel.lines(), ['1|1|Unchanged|one', '2|2|Unchanged|two', '3|3|Unchanged|three', '|4|+Added|four'])
})

test('a late answer for a file that was left does not show for the next one', async (t) => {
  const answers: Record<string, () => void> = {}
  const panel = await openPhoenix(t, (host) => {
    addChangeset(host, [changesetFile('a.txt', { before: false }), changesetFile('b.txt', { before: false })])
    host.answers.resourceRead = ({ uri }) => new Promise((resolve) => { answers[String(uri).slice(-5)] = () => resolve({ data: `text of ${uri}\n`, encoding: 'utf-8', size: 9 }) })
  })
  await panel.openList()
  await panel.show('a.txt')
  await panel.show('b.txt')
  await act(async () => answers['a.txt']())
  await panel.settle()
  assert.deepEqual(panel.lines(), [])
  await act(async () => answers['b.txt']())
  await panel.settle()
  assert.deepEqual(panel.lines(), ['|1|+Added|text of file:///work/app/b.txt'])
})

test('new, deleted, binary, large and unreadable files each say what they are', async (t) => {
  const panel = await openPhoenix(t, (host, contents) => {
    addChangeset(host, [
      changesetFile('big.log', { size: 5 << 20, diff: null }),
      changesetFile('gone.txt', { after: false }),
      changesetFile('new.txt', { before: false }),
      changesetFile('odd.txt'),
      changesetFile('pic.png', { diff: null }),
      changesetFile('same.sh', { diff: { added: 0, removed: 0 } }),
    ])
    contents['labby-changeset-blob:/gone.txt'] = 'it was\n'
    contents['file:///work/app/new.txt'] = 'it is'
    contents['labby-changeset-blob:/pic.png'] = { data: 'AAAA', encoding: 'base64', size: 3 }
    contents['file:///work/app/pic.png'] = { data: 'AAAB', encoding: 'base64', size: 3 }
    contents['labby-changeset-blob:/same.sh'] = contents['file:///work/app/same.sh'] = 'ls\n'
  })
  await panel.openList()
  const kinds = [...document.querySelectorAll('.phoenix-change-kind')].map((kind) => kind.textContent)
  assert.deepEqual(kinds, ['Changed', 'Deleted', 'New', 'Changed', 'Changed', 'Changed'])
  await panel.show('big.log')
  assert.match(panel.detail(), /too large to show here \(5\.0 MB\)/)
  assert.deepEqual(panel.reads, [], 'a file that is too large is not fetched')
  await panel.show('gone.txt')
  assert.deepEqual(panel.lines(), ['1||−Removed|it was'])
  await panel.show('new.txt')
  assert.deepEqual(panel.lines(), ['|1|+Added|it is No line break at the end'])
  await panel.show('odd.txt')
  assert.match(panel.detail(), /could not be read: not the content of a changed file/)
  panel.contents['labby-changeset-blob:/odd.txt'] = 'a\n'
  panel.contents['file:///work/app/odd.txt'] = 'b\u202e\n'
  await panel.press('Read it again')
  assert.deepEqual(panel.lines(), ['1||−Removed|a', '|1|+Added|b[U+202E]'])
  await panel.show('pic.png')
  assert.match(panel.detail(), /no text file/)
  await panel.show('same.sh')
  assert.match(panel.detail(), /The text is the same/)
})

test('unchanged parts are folded until they are asked for', async (t) => {
  const numbered = Array.from({ length: 40 }, (_, index) => `line ${index + 1}\n`)
  const panel = await openPhoenix(t, (host, contents) => {
    usual(host, contents)
    contents['labby-changeset-blob:/src/main.rs'] = numbered.join('')
    contents['file:///work/app/src/main.rs'] = numbered.with(19, 'changed\n').join('')
  })
  await panel.openList()
  await panel.show('src/main.rs')
  assert.equal(panel.lines()[0], 'Show 16 unchanged lines')
  assert.equal(panel.lines().length, 10)
  await panel.press('Show 16 unchanged lines')
  assert.deepEqual([panel.lines()[0], panel.lines().length], ['1|1|Unchanged|line 1', 25])
  assert.equal(document.activeElement?.className.includes('phoenix-diff'), true, 'the keyboard stays with the text')
})

test('looking, nothing changed and a folder that cannot be read', async (t) => {
  const panel = await openPhoenix(t, (host) => { addChangeset(host, [], { status: 'computing' }) })
  await panel.when(() => panel.entry()?.textContent === 'Looking for file changes…')
  panel.host.tell(CHANGESET, { type: 'changeset/statusChanged', status: 'ready' })
  await panel.when(() => panel.entry()?.textContent === 'No file changes')
  panel.host.tell(CHANGESET, { type: 'changeset/statusChanged', status: 'recomputing' })
  await panel.when(() => panel.entry()?.textContent === 'Looking for file changes…')
  panel.host.tell(CHANGESET, { type: 'changeset/statusChanged', status: 'error', error: { errorType: 'gitFailed', message: 'git did not answer in 60 seconds' } })
  await panel.when(() => panel.entry()?.textContent === 'File changes could not be read')
  await panel.openList()
  assert.match(panel.dialog()!.querySelector('[role=alert]')!.textContent!, /git did not answer in 60 seconds/)
})

test('a folder outside git is no error, and a chat with no other folder says nothing of file changes', async (t) => {
  const outside = { type: 'changeset/statusChanged', status: 'error', error: { errorType: 'notARepository', message: 'this folder is not in a git repository' } }
  const panel = await openPhoenix(t, (host, contents) => { usual(host, contents); addChangeset(host, [], { folder: '/work/notes', id: 'c2' }) })
  await panel.when(() => panel.entry()?.textContent?.includes('1 file changed') === true)
  panel.host.tell('ahp-changeset:/c2', outside)
  await panel.openList()
  const notes = () => document.querySelector('[aria-label="Changes in /work/notes"]')!
  await panel.when(() => /not a git repository/.test(notes().textContent!))
  assert.equal(panel.dialog()!.querySelector('[role=alert]'), null)
  panel.host.tell(CHANGESET, { type: 'changeset/fileRemoved', fileId: changesetFile('src/main.rs').id })
  await panel.when(() => panel.entry()?.textContent === 'No file changes')
  panel.host.tell(CHANGESET, outside)
  await panel.settle()
  assert.ok(panel.dialog(), 'an open list stays')
  await panel.escape()
  await panel.when(() => panel.entry() === null)
})

test('the list of a chat that is closed elsewhere does not look for ever', async (t) => {
  const panel = await openPhoenix(t, usual)
  await panel.openList()
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  panel.host.notify('root/sessionRemoved', { channel: 'ahp-root://', session: SESSION })
  await panel.when(() => /no file changes of this chat any more/.test(panel.question()?.textContent ?? ''))
  await panel.press('Go back')
  assert.match(panel.dialog()!.textContent!, /no file changes of this chat any more/)
  assert.doesNotMatch(panel.dialog()!.textContent!, /Looking for file changes/)
})

test('Discard waits until what is there now is drawn', async (t) => {
  const panel = await openPhoenix(t, (host, contents) => {
    usual(host, contents)
    addChangeset(host, [changesetFile('odd.txt', { folder: '/work/docs' })], { folder: '/work/docs', id: 'c2' })
    host.answers.invokeChangesetOperation = () => ({})
  })
  const button = () => panel.labelled('Discard changes…')[0]
  await panel.openList()
  await panel.show('odd.txt')
  // Some never can, such as a link that leads nowhere in the place of a file.
  assert.match(panel.detail(), /could not be read/)
  await panel.press('Discard changes…')
  assert.match(panel.question()!.textContent!, /Phoenix could not show its contents\./)
  await panel.press('Cancel')
  await panel.show('src/main.rs')
  assert.equal(button().disabled, false)
  const read = panel.host.answers.resourceRead
  let answer = () => {}
  panel.host.answers.resourceRead = (params) => new Promise((resolve) => { const last = answer; answer = () => { last(); resolve(read(params)) } })
  panel.host.tell(CHANGESET, { type: 'changeset/fileSet', file: changesetFile('src/main.rs', { nonce: 'n2' }) })
  await panel.when(() => /Reading the change/.test(panel.detail()))
  assert.equal(button().disabled, true)
  await act(async () => answer())
  await panel.when(() => button().disabled === false)
  await panel.press('Discard changes…')
  assert.doesNotMatch(panel.question()!.textContent!, /could not show/)
  await panel.press('Discard changes')
  assert.deepEqual(panel.discards().map(({ target }) => (target as { nonce: string }).nonce), ['n2'])
})

test('a chat without a folder says nothing of file changes', async (t) => {
  const panel = await openPhoenix(t, () => {})
  await panel.settle(100)
  assert.equal(panel.entry(), null)
})

test('the folders are looked at only while the chat is open and the page is seen', async (t) => {
  const panel = await openPhoenix(t, usual)
  const watched = () => panel.host.watched('ahp-changeset:').length
  await panel.when(() => watched() === 1)
  const hide = async (hidden: boolean) => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: hidden })
    await act(async () => { document.dispatchEvent(new window.Event('visibilitychange') as unknown as Event) })
  }
  t.after(() => Reflect.deleteProperty(document, 'hidden'))
  await hide(true)
  await panel.when(() => watched() === 0)
  await hide(false)
  await panel.when(() => watched() === 1)
  await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  await panel.when(() => watched() === 0)
})

test('discarding asks first, names the file and the folder, and starts on Cancel', async (t) => {
  const panel = await openPhoenix(t, (host, contents) => { usual(host, contents); host.answers.invokeChangesetOperation = () => ({}) })
  await panel.openList()
  assert.equal(panel.labelled('Discard changes…').length, 0, 'the change is looked at first')
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  const said = panel.question()!.textContent!
  assert.match(said, /Discard the changes in main\.rs\?.*This cannot be undone.*src\/main\.rs.*\/work\/app/)
  assert.match(panel.question()!.className, /max-h-\[calc\(100svh-1rem\)\] overflow-y-auto/, 'a small screen can scroll to the answers')
  assert.equal(document.activeElement?.textContent, 'Cancel')
  await panel.press('Cancel')
  assert.deepEqual([panel.question(), panel.discards()], [null, []])
  await panel.press('Discard changes…')
  await panel.press('Discard changes')
  assert.deepEqual(panel.discards(), [{ channel: CHANGESET, operationId: 'revert', target: { kind: 'resource', resource: 'file:///work/app/src/main.rs', nonce: 'n1' } }])
  assert.equal(panel.question(), null)
  assert.match(panel.dialog()!.textContent!, /Discarded the changes in src\/main\.rs\./)
})

test('that a new file is deleted is said once, also for a host that does not say it', async (t) => {
  const panel = await openPhoenix(t, (host, contents) => {
    addChangeset(host, [changesetFile('new.txt', { before: false })])
    contents['file:///work/app/new.txt'] = 'n\n'
  })
  await panel.openList()
  const deletions = async () => {
    await panel.press('Discard changes…')
    const said = panel.question()!.textContent!
    await panel.press('Cancel')
    return said.match(/deleted/g)?.length
  }
  await panel.show('new.txt')
  assert.equal(await deletions(), 1)
  const older = { ...DISCARD, confirmation: 'Discard the uncommitted changes in this file? This cannot be undone.' }
  panel.host.tell(CHANGESET, { type: 'changeset/operationsChanged', operations: [older] })
  await panel.settle()
  assert.equal(await deletions(), 1)
})

test('Escape leaves the question, then the list, then Phoenix, one at a time', async (t) => {
  const panel = await openPhoenix(t, usual)
  await panel.openList()
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  await panel.escape()
  assert.deepEqual([panel.question(), panel.dialog() !== null], [null, true])
  await panel.escape()
  assert.deepEqual([panel.dialog(), document.querySelector('[data-phoenix-panel]') !== null], [null, true])
  assert.equal(document.activeElement === panel.entry(), true, 'the keyboard goes back to where the list was opened')
  assert.deepEqual(panel.discards(), [])
})

test('a file that changes while the question is open is not discarded', async (t) => {
  const panel = await openPhoenix(t, usual)
  await panel.openList()
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  panel.host.tell(CHANGESET, { type: 'changeset/fileSet', file: changesetFile('src/main.rs', { nonce: 'n2' }) })
  await panel.when(() => panel.question()?.querySelector('[role=alert]') !== null)
  assert.match(panel.question()!.textContent!, /changed while this question was open\. Look at it again/)
  assert.deepEqual([...panel.question()!.querySelectorAll('button')].map((button) => button.textContent), ['Go back'])
  await panel.press('Go back')
  assert.deepEqual(panel.discards(), [])
  await panel.press('Discard changes…')
  panel.host.tell(CHANGESET, { type: 'changeset/fileRemoved', fileId: changesetFile('src/main.rs').id })
  await panel.when(() => /no changes here any more/.test(panel.question()?.textContent ?? ''))
})

test('a refusal says why, and is not tried again', async (t) => {
  const panel = await openPhoenix(t, (host, contents) => {
    usual(host, contents)
    host.answers.invokeChangesetOperation = () => { throw new HostError(-32600, 'a merge left this file with conflicts; settle the merge first') }
  })
  await panel.openList()
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  await panel.press('Discard changes')
  assert.match(panel.question()!.querySelector('[role=alert]')!.textContent!, /Not discarded: a merge left this file with conflicts/)
  assert.deepEqual([...panel.question()!.querySelectorAll('button')].map((button) => button.textContent), ['Go back'])
  assert.equal(panel.discards().length, 1)
})

test('a discard without an answer is not called one that did not happen', async (t) => {
  const panel = await openPhoenix(t, (host, contents) => { usual(host, contents); host.patience = 500; host.answers.invokeChangesetOperation = () => new Promise(() => undefined) })
  await panel.openList()
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  await panel.press('Discard changes')
  await panel.when(() => panel.question()?.querySelector('[role=alert]') !== null)
  assert.match(panel.question()!.textContent!, /may or may not have been discarded/)
  assert.doesNotMatch(panel.question()!.textContent!, /Not discarded/)
  assert.equal(panel.host.log.filter((line) => line === `subscribe ${CHANGESET}`).length, 2, 'the list is asked for anew')
})

test('a folder that cannot be read while the question is open does not say that the file has no changes', async (t) => {
  const panel = await openPhoenix(t, usual)
  await panel.openList()
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  panel.host.tell(CHANGESET, { type: 'changeset/statusChanged', status: 'error', error: { errorType: 'tooManyFiles', message: 'more than 3000 files are changed' } }, { type: 'changeset/fileRemoved', fileId: changesetFile('src/main.rs').id })
  await panel.when(() => /cannot be read now: more than 3000 files are changed/.test(panel.question()?.textContent ?? ''))
  assert.doesNotMatch(panel.question()!.textContent!, /no changes here/)
  panel.host.tell(CHANGESET, { type: 'changeset/statusChanged', status: 'recomputing' })
  await panel.when(() => panel.question()?.querySelector('[role=alert]') === null)
  assert.equal([...panel.question()!.querySelectorAll('button')].at(-1)!.disabled, true, 'nobody knows yet')
})

test('one discard at a time, and none while the connection is down', async (t) => {
  let done = () => {}
  const panel = await openPhoenix(t, (host, contents) => { usual(host, contents); host.answers.invokeChangesetOperation = () => new Promise((resolve) => { done = () => resolve({}) }) }, [600, 5])
  await panel.openList()
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  await panel.press('Discard changes')
  assert.deepEqual([...panel.question()!.querySelectorAll('button')].map((button) => [button.textContent, button.disabled]), [['Cancel', true], ['Discarding…', true]])
  await panel.escape()
  assert.ok(panel.question(), 'it stays until the host has answered')
  await act(async () => done())
  await panel.settle()
  assert.equal(panel.question(), null)
  await panel.press('Discard changes…')
  panel.host.drop()
  await panel.when(() => /connection to the agent service is back/.test(panel.question()?.textContent ?? ''))
  assert.equal([...panel.question()!.querySelectorAll('button')].at(-1)!.disabled, true)
  await panel.press('Cancel')
  assert.match(panel.dialog()!.textContent!, /may be out of date/)
  assert.equal(panel.labelled('Discard changes…')[0]?.disabled, true)
  await panel.when(() => panel.labelled('Discard changes…')[0]?.disabled === false)
  assert.doesNotMatch(panel.dialog()!.textContent!, /may be out of date/)
})

test('after a restart of the host the question is not answered for a file that was read before', async (t) => {
  const panel = await openPhoenix(t, usual)
  await panel.openList()
  await panel.show('src/main.rs')
  await panel.press('Discard changes…')
  panel.host.state = {}
  panel.host.channels = {}
  addChangeset(panel.host, [changesetFile('src/main.rs')], { id: 'c2' })
  panel.host.drop()
  await panel.when(() => /was read again/.test(panel.question()?.textContent ?? ''))
  assert.deepEqual([...panel.question()!.querySelectorAll('button')].map((button) => button.textContent), ['Go back'])
})

test('another chat shows its own changes only', async (t) => {
  const panel = await openPhoenix(t, (host, contents) => {
    usual(host, contents)
    host.sessions.push({ resource: 'ahp-session:/s2', title: 'Second chat', provider: 'claude', status: 1 })
    addChangeset(host, [changesetFile('x.md', { folder: '/work/docs', diff: null }), changesetFile('y.md', { folder: '/work/docs', diff: null })], { session: 'ahp-session:/s2', folder: '/work/docs', id: 'c2' })
  })
  await panel.when(() => panel.entry()?.textContent?.includes('1 file changed') === true)
  await panel.press('Switch Phoenix thread')
  await panel.press('Second chat')
  await panel.when(() => panel.entry()?.textContent?.includes('2 files changed') === true)
  await panel.when(() => panel.host.watched('ahp-changeset:').join() === 'ahp-changeset:/c2')
  assert.equal(SESSION in panel.host.state, true)
})
