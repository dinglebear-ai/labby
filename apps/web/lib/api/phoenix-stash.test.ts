import test from 'node:test'
import assert from 'node:assert/strict'

import { stashCompletions, stashFileType, stashWord } from './phoenix-stash.ts'

const file = (display_name: string, more: { content_type?: string; folder?: string } = {}) => ({ file_id: display_name, uri: `stash://me/files/${display_name}`, display_name, size_bytes: 2048, created_at: 1, updated_at: 1, owned: true, ...more })
const typed = (text: string, offset = text.length) => ({ text, offset })

test('the name after “@” is read up to the cursor, with its spaces when it is in quotes', () => {
  assert.deepEqual(stashWord(typed('see @re')), { name: 're', start: 4, end: 7 })
  assert.deepEqual(stashWord(typed('@')), { name: '', start: 0, end: 1 })
  assert.deepEqual(stashWord(typed('see @"my no" now', 11)), { name: 'my no', start: 4, end: 12 })
  for (const text of ['/web', 'a@b.c', '@"my notes" and']) assert.equal(stashWord(typed(text)), undefined, text)
})

test('a file without a type of its own is told by its name', () => {
  assert.equal(stashFileType(file('a.PNG', { content_type: 'application/octet-stream' })), 'image/png')
  assert.equal(stashFileType(file('a.png', { content_type: 'image/webp' })), 'image/webp')
  assert.equal(stashFileType(file('blob')), 'application/octet-stream')
})

test('at most eight files are offered, each as a link that Labby can open', async (t) => {
  const { fetch: had } = globalThis
  t.after(() => { globalThis.fetch = had })
  const asked: string[] = []
  globalThis.fetch = async (input) => {
    asked.push(String(input))
    return Response.json({ files: [file('my notes.pdf', { folder: 'work' }), ...Array.from({ length: 9 }, (_, n) => file(`${n}.md`))], next_cursor: null })
  }
  const items = await stashCompletions(typed('see @"my'), new AbortController().signal)
  assert.deepEqual(asked, ['/v1/stash?query=my'])
  assert.equal(items.length, 8)
  const { stash, ...first } = items[0]!
  assert.equal(stash?.file_id, 'my notes.pdf')
  assert.deepEqual(first, {
    label: 'my notes.pdf', detail: 'work · 2.0 KB', kind: 'stash', insert: '@"my notes.pdf"', start: 4, end: 8,
    attachment: { type: 'resource', uri: 'stash://me/files/my notes.pdf', label: 'my notes.pdf', displayKind: 'stash', contentType: 'application/pdf' },
  })
  assert.equal(items[1]!.insert, '@0.md')
})
