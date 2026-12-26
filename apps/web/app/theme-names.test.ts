import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join, relative } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

import { compile } from 'tailwindcss'

const root = fileURLToPath(new URL('..', import.meta.url))
const require = createRequire(import.meta.url)

/** Every stylesheet and component the app ships, without its comments. */
const sources = new Map(['app', 'components', 'hooks', 'lib'].flatMap((folder) => readdirSync(join(root, folder), { recursive: true, withFileTypes: true }))
  .filter((entry) => entry.isFile() && /\.(css|tsx?)$/.test(entry.name) && !/\.test\.tsx?$/.test(entry.name))
  .map((entry) => join(entry.parentPath, entry.name))
  .map((path) => [relative(root, path), readFileSync(path, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '')]))
const globals = sources.get('app/globals.css')!

/** Custom properties of every top-level block with exactly this selector, later ones winning. */
function tokens(selector: string): Record<string, string> {
  const found: Record<string, string> = {}
  for (const block of globals.matchAll(/^([^{}@\n]+)\{([^{}]*)\}/gm)) {
    if (block[1].trim() !== selector) continue
    for (const [, name, value] of block[2].matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g)) found[name] = value.trim()
  }
  return found
}

const dark = { ...tokens(':root'), ...tokens('.dark') }
const light = { ...dark, ...tokens('.light') }
const island = tokens('.light [data-dark-island]')

async function tailwind() {
  return compile(globals, {
    base: join(root, 'app'),
    async loadStylesheet(id, base) {
      const path = id === 'tailwindcss' ? require.resolve('tailwindcss/index.css')
        : id === 'tw-animate-css' ? join(root, 'node_modules/tw-animate-css/dist/tw-animate.css')
          : join(base, id)
      return { path, base: dirname(path), content: readFileSync(path, 'utf8') }
    },
  })
}

test('every Aurora utility class in the web code produces CSS', async () => {
  const used = new Map<string, string>()
  for (const [path, source] of sources) {
    if (path.endsWith('.css')) continue
    for (const [name] of source.matchAll(/[^\s'"`{}<]*[a-z]-(?:aurora|axon)-[^\s'"`{}<]*/g)) {
      // A variable, or a name completed by an expression, is not a class of its own.
      if (/(^|[^\w-])--|-$/.test(name)) continue
      used.set(name.replace(/^>/, ''), path)
    }
  }
  assert.ok(used.size > 200, `found ${used.size} classes`)
  const { build } = await tailwind()
  let before = build([])
  const missing: string[] = []
  for (const [name, path] of used) {
    const after = build([name])
    if (after === before) missing.push(`${name} (${path})`)
    before = after
  }
  assert.deepEqual(missing, [])
})

test('every variable the web code reads is defined', () => {
  // Set at run time: by Radix on its own elements, by the chart container per series, and by Tailwind itself.
  const RUNTIME = /^--(?:radix-|color-|spacing$)/
  const everywhere = new Set([...sources.values()].flatMap((source) => [
    ...source.matchAll(/(--[\w-]+)['"\]]*\s*:/g),
    ...source.matchAll(/variable:\s*['"](--[\w-]+)/g), // next/font
  ].map((match) => match[1])))
  const missing: string[] = []
  for (const [path, source] of sources) {
    // `var(--name)`, and Tailwind's `(--name)` and `(image:--name)`; a fallback makes the name optional.
    for (const [, name] of source.matchAll(/\((?:[a-z]+:)?(--[\w-]*\w)\s*\)/g)) {
      const themed = /^--(?:aurora|axon|gw\d)-/.test(name)
      // A theme name read outside the file that sets it has to come from the theme itself.
      if (themed ? !(name in dark) && !source.includes(`${name}:`) : !everywhere.has(name) && !RUNTIME.test(name)) missing.push(`${name} (${path})`)
    }
  }
  assert.deepEqual([...new Set(missing)], [])
})

test('a dark island in light mode declares again what is mixed from its colours', () => {
  // A variable that reads another is resolved on the element that declares it: inherited, these would stay light.
  for (const name of ['--aurora-border-subtle', '--aurora-chart-grid', '--aurora-focus-ring-strong', '--aurora-selected-bg', '--gw0-0_46']) {
    assert.equal(island[name], dark[name], name)
  }
})

test('a shadow made of one variable takes a whole shadow, not a colour', () => {
  for (const [path, source] of sources) {
    for (const [, name] of source.matchAll(/shadow-\[var\((--[\w-]+)\)\]/g)) {
      assert.match(dark[name] ?? '', /^(?:inset )?0 /, `${name} (${path})`)
    }
  }
})

type Rgb = [number, number, number]

/** A token's colour over the surface behind it: hex, `var()`, or a `color-mix()` with a colour or `transparent`. */
function paint(theme: Record<string, string>, value: string, behind: Rgb): Rgb {
  const alias = value.match(/^var\((--[\w-]+)\)$/)?.[1]
  if (alias) return paint(theme, theme[alias] ?? '', behind)
  const mix = value.match(/^color-mix\(in srgb, (.+?) ([\d.]+)%, (.+)\)$/)
  if (mix) {
    const share = Number.parseFloat(mix[2]) / 100
    const rest = mix[3] === 'transparent' ? behind : paint(theme, mix[3], behind)
    return paint(theme, mix[1], behind).map((channel, index) => channel * share + rest[index] * (1 - share)) as Rgb
  }
  assert.match(value, /^#[0-9a-f]{6}$/i)
  return [1, 3, 5].map((at) => Number.parseInt(value.slice(at, at + 2), 16)) as Rgb
}

function contrast(a: Rgb, b: Rgb): number {
  const [low, high] = [a, b].map((color) => {
    const [red, green, blue] = color.map((channel) => channel / 255 <= 0.03928 ? channel / 255 / 12.92 : ((channel / 255 + 0.055) / 1.055) ** 2.4)
    return 0.2126 * red + 0.7152 * green + 0.0722 * blue
  }).sort((x, y) => x - y)
  return (high + 0.05) / (low + 0.05)
}

/** What a utility named `aurora-…` paints with. */
function utility(name: string): string {
  const value = globals.match(new RegExp(`--color-${name}: ([^;]+);`))?.[1]
  assert.ok(value, `${name} is a defined colour`)
  return value
}

const BLACK: Rgb = [0, 0, 0]
const SURFACES = ['aurora-page-bg', 'aurora-panel-medium', 'aurora-panel-strong', 'aurora-control-surface']

for (const [themeName, theme] of Object.entries({ dark, light, 'dark island in light': { ...light, ...island } })) {
  // An island has panels and controls of its own, and no page behind them.
  const surfaces = theme === dark || theme === light ? SURFACES : SURFACES.filter((name) => `--${name}` in island)
  const solid = (name: string, behind: Rgb = BLACK) => paint(theme, utility(name), behind)

  test(`${themeName}: text reads at 4.5:1 on selected, tinted and lowered fills, on every surface`, () => {
    const pairs: Array<[string, string[]]> = [
      ['aurora-selected-bg', ['aurora-accent-strong', 'aurora-text-primary', 'aurora-text-muted']],
      ['aurora-accent-soft', ['aurora-text-primary', 'aurora-text-dim']],
      ['aurora-error-surface', ['aurora-error']],
      ['aurora-success-surface', ['aurora-success']],
      ...['aurora-panel', 'aurora-panel-low', 'aurora-raised', 'aurora-surface-muted'].map((fill): [string, string[]] => [fill, ['aurora-text-primary', 'aurora-text-muted', 'aurora-text-secondary', 'aurora-text-subtle', 'aurora-status-error', 'aurora-status-success']]),
    ]
    for (const surface of surfaces) {
      for (const [fill, texts] of pairs) {
        const behind = solid(fill, solid(surface))
        for (const text of texts) {
          const ratio = contrast(solid(text), behind)
          assert.ok(ratio >= 4.5, `${text} on ${fill} over ${surface}: ${ratio.toFixed(2)}`)
        }
      }
    }
  })

  test(`${themeName}: a selected row and a subtle line can be told from the surface behind them`, () => {
    for (const surface of ['aurora-panel-medium', 'aurora-panel-strong', 'aurora-control-surface']) {
      const behind = solid(surface)
      assert.ok(contrast(solid('aurora-selected-bg', behind), behind) >= 1.1, `selected on ${surface}`)
      const line = contrast(solid('aurora-border-subtle', behind), behind)
      assert.ok(line > 1.05, `subtle line on ${surface}: ${line.toFixed(2)}`)
      assert.ok(line < contrast(solid('aurora-border-default'), behind), `subtle line is quieter than the border on ${surface}`)
    }
  })
}
