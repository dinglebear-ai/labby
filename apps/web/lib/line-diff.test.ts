import test from 'node:test'
import assert from 'node:assert/strict'

import { diffLines, foldUnchanged, type DiffLine } from './line-diff.ts'

const short = (lines: DiffLine[]) => lines.map(({ kind, text }) => ({ same: ' ', added: '+', removed: '-' })[kind] + text)

test('a changed line shows as removed and added between the lines around it, with their numbers', () => {
  const { lines, added, removed } = diffLines('one\ntwo\nthree\n', 'one\n2\nand a half\nthree\n')
  assert.deepEqual(short(lines), [' one', '-two', '+2', '+and a half', ' three'])
  assert.deepEqual(lines.map(({ before, after }) => [before, after]), [[1, 1], [2, undefined], [undefined, 2], [undefined, 3], [3, 4]])
  assert.deepEqual([added, removed], [2, 1])
})

test('new, deleted, empty and equal texts', () => {
  assert.deepEqual(short(diffLines('', 'a\nb\n').lines), ['+a', '+b'])
  assert.deepEqual(short(diffLines('a\nb\n', '').lines), ['-a', '-b'])
  assert.deepEqual(diffLines('', ''), { lines: [], added: 0, removed: 0 })
  assert.deepEqual(diffLines('a\n\n', 'a\n\n').added, 0)
  assert.deepEqual(short(diffLines('a', 'a').lines), [' a'])
})

test('a line break that comes or goes at the end is a change', () => {
  const { lines } = diffLines('a\nb', 'a\nb\n')
  assert.deepEqual(short(lines), [' a', '-b', '+b'])
  assert.deepEqual(lines.map((line) => line.open ?? false), [false, true, false])
})

/** The length of the longest common subsequence, worked out the slow way. */
function common(a: string[], b: string[]): number {
  let row = new Array<number>(b.length + 1).fill(0)
  for (const line of a) {
    const next = [0]
    b.forEach((other, index) => next.push(line === other ? row[index] + 1 : Math.max(row[index + 1], next[index])))
    row = next
  }
  return row[b.length]
}

test('any two texts can be read back from their comparison, which is as short as can be', () => {
  let seed = 7
  const random = (below: number) => { seed = (seed * 1_103_515_245 + 12_345) % 2_147_483_648; return Math.floor((seed / 2_147_483_648) * below) }
  const text = () => Array.from({ length: random(14) }, () => 'abcd'[random(4)] + (random(9) ? '\n' : '')).join('')
  for (let round = 0; round < 3_000; round++) {
    const [before, after] = [text(), text()]
    const { lines, added, removed, coarse } = diffLines(before, after)
    const back = (kind: 'added' | 'removed') => lines.filter((line) => line.kind !== kind).map((line) => line.text + (line.open ? '' : '\n')).join('')
    assert.deepEqual([back('added'), back('removed'), coarse], [before, after, undefined])
    const keys = (value: string) => value.match(/[^\n]*\n|[^\n]+$/g) ?? []
    const most = common(keys(before), keys(after))
    assert.deepEqual([removed, added], [keys(before).length - most, keys(after).length - most], JSON.stringify([before, after]))
  }
})

test('texts with too much between them show the part that differs as replaced', () => {
  const numbered = (from: string) => Array.from({ length: 40 }, (_, index) => `${from}${index}\n`).join('')
  const { lines, coarse } = diffLines(`top\n${numbered('a')}end\n`, `top\n${numbered('b')}end\n`, 20)
  assert.equal(coarse, true)
  assert.deepEqual([lines[0].kind, lines[1].kind, lines[40].kind, lines[41].kind, lines.at(-1)?.kind], ['same', 'removed', 'removed', 'added', 'same'])
  assert.equal(lines.length, 82)
})

test('two large texts that have nothing in common are compared in a moment', () => {
  const large = (from: string) => Array.from({ length: 20_000 }, (_, index) => from + index).join('\n')
  const started = performance.now()
  assert.equal(diffLines(large('a'), large('b')).coarse, true)
  assert.ok(performance.now() - started < 5_000)
})

test('long unchanged parts fold, and short ones stay', () => {
  const plain = (count: number, name: string) => Array.from({ length: count }, (_, index) => `${name}${index}\n`).join('')
  const { lines } = diffLines(`${plain(10, 'a')}x\n${plain(9, 'b')}y\n${plain(20, 'c')}`, `${plain(10, 'a')}X\n${plain(9, 'b')}Y\n${plain(20, 'c')}`)
  const parts = foldUnchanged(lines)
  assert.deepEqual(parts.map((part) => [part.folded, part.from, part.lines.length]), [[true, 0, 7], [false, 7, 19], [true, 26, 17]])
  assert.deepEqual(parts.flatMap((part) => part.lines), lines)
  assert.deepEqual(foldUnchanged([]), [])
})
