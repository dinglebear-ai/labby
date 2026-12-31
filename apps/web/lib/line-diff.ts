// Compares two texts line by line, for a person who waits for it: a comparison
// that would take too long gives up and shows the part that differs as replaced.

export interface DiffLine {
  kind: 'same' | 'added' | 'removed'
  text: string
  /** Its number before, from 1. */
  before?: number
  /** Its number after, from 1. */
  after?: number
  /** The last line of its text, which has no line break at its end. */
  open?: true
}

export interface LineDiff {
  lines: DiffLine[]
  added: number
  removed: number
  /** Too much differs to match the lines in between, so all of them show as replaced. */
  coarse?: true
}

/** More lines removed and added than this are not matched. The memory it takes grows with its square. */
const MOST_CHANGES = 1_500

interface Side { lines: string[]; keys: string[]; open: boolean }

function side(text: string): Side {
  const lines = text.split('\n')
  const open = lines.at(-1) !== ''
  if (!open) lines.pop()
  // A last line without a line break is not the same line as one with it.
  return { lines, open, keys: lines.map((line, index) => open && index === lines.length - 1 ? line + '\n' : line) }
}

/**
 * Which lines of `a` and `b` are the same, as pairs of places in order (Myers'
 * greedy search), or nothing when more than `MOST_CHANGES` differ.
 */
function matches(a: string[], b: string[], most: number): Array<[number, number]> | undefined {
  const limit = Math.min(most, a.length + b.length)
  // The furthest place in `a` on each diagonal; the ones with nothing yet are never the further one.
  const furthest = new Int32Array(2 * limit + 3).fill(-1)
  const zero = limit + 1
  furthest[zero + 1] = 0
  const steps: Int32Array[] = []
  for (let step = 0; step <= limit; step++) {
    steps.push(furthest.slice(zero - step - 1, zero + step + 2))
    for (let diagonal = -step; diagonal <= step; diagonal += 2) {
      const at = zero + diagonal
      const down = diagonal === -step || (diagonal !== step && furthest[at - 1] < furthest[at + 1])
      let x = down ? furthest[at + 1] : furthest[at - 1] + 1
      let y = x - diagonal
      while (x < a.length && y < b.length && a[x] === b[y]) { x++; y++ }
      furthest[at] = x
      if (x === a.length && y === b.length) return walkBack(steps, a.length, b.length)
    }
  }
  return undefined
}

function walkBack(steps: Int32Array[], x: number, y: number): Array<[number, number]> {
  const pairs: Array<[number, number]> = []
  for (let step = steps.length - 1; step >= 0; step--) {
    const furthest = steps[step]
    const diagonal = x - y
    const at = step + 1 + diagonal
    const down = diagonal === -step || (diagonal !== step && furthest[at - 1] < furthest[at + 1])
    const fromX = down ? furthest[at + 1] : furthest[at - 1]
    const fromY = fromX - (down ? diagonal + 1 : diagonal - 1)
    while (x > fromX && y > fromY && x > 0 && y > 0) pairs.push([--x, --y])
    x = fromX
    y = fromY
  }
  return pairs.reverse()
}

export function diffLines(before: string, after: string, most = MOST_CHANGES): LineDiff {
  const [old, now] = [side(before), side(after)]
  const { length: oldLength } = old.keys
  const { length: newLength } = now.keys
  let head = 0
  while (head < oldLength && head < newLength && old.keys[head] === now.keys[head]) head++
  let tail = 0
  while (tail < oldLength - head && tail < newLength - head && old.keys[oldLength - 1 - tail] === now.keys[newLength - 1 - tail]) tail++
  const found = matches(old.keys.slice(head, oldLength - tail), now.keys.slice(head, newLength - tail), most)

  const lines: DiffLine[] = []
  let [x, y] = [0, 0]
  const last = (which: Side, index: number) => which.open && index === which.lines.length - 1 ? { open: true as const } : {}
  const until = (nextX: number, nextY: number) => {
    // What went shows above what came in its place.
    while (x < nextX) { lines.push({ kind: 'removed', text: old.lines[x], before: x + 1, ...last(old, x) }); x++ }
    while (y < nextY) { lines.push({ kind: 'added', text: now.lines[y], after: y + 1, ...last(now, y) }); y++ }
  }
  const same = (atX: number, atY: number) => {
    until(atX, atY)
    lines.push({ kind: 'same', text: old.lines[atX], before: atX + 1, after: atY + 1, ...last(old, atX) })
    x++
    y++
  }
  for (let index = 0; index < head; index++) same(index, index)
  for (const [atX, atY] of found ?? []) same(head + atX, head + atY)
  for (let index = tail; index > 0; index--) same(oldLength - index, newLength - index)
  until(oldLength, newLength)
  const count = (kind: DiffLine['kind']) => lines.reduce((sum, line) => sum + (line.kind === kind ? 1 : 0), 0)
  return { lines, added: count('added'), removed: count('removed'), ...(found ? {} : { coarse: true as const }) }
}

/** A run of lines to show, or of unchanged ones to fold away. `from` is the place of its first line. */
export type DiffPart = { folded: boolean; from: number; lines: DiffLine[] }

/** Unchanged lines further than `context` from a change, folded where that hides more than the fold itself takes. */
export function foldUnchanged(lines: DiffLine[], context = 3): DiffPart[] {
  const parts: DiffPart[] = []
  const add = (folded: boolean, from: number, to: number) => {
    if (from >= to) return
    const previous = parts.at(-1)
    // A text can have more lines than a call takes arguments.
    if (previous && !previous.folded && !folded) for (let at = from; at < to; at++) previous.lines.push(lines[at])
    else parts.push({ folded, from, lines: lines.slice(from, to) })
  }
  for (let at = 0; at < lines.length;) {
    let end = at
    const changed = lines[at].kind !== 'same'
    while (end < lines.length && (lines[end].kind !== 'same') === changed) end++
    const from = changed || at === 0 ? at : at + context
    const to = changed || end === lines.length ? end : end - context
    if (changed || to - from < 4) add(false, at, end)
    else {
      add(false, at, from)
      add(true, from, to)
      add(false, to, end)
    }
    at = end
  }
  return parts
}
