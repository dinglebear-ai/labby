import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '')
const globals = read('./globals.css')

/** Custom properties of every top-level block with exactly this selector, later ones winning. */
function tokens(selector: string): Record<string, string> {
  const found: Record<string, string> = {}
  for (const block of globals.matchAll(/^([^{}@\n]+)\{([^{}]*)\}/gm)) {
    if (block[1].trim() !== selector) continue
    for (const [, name, value] of block[2].matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g)) found[name] = value.trim()
  }
  return found
}

const dark = tokens(':root')
const themes = { dark, light: { ...dark, ...tokens('.light') } }

type Rgb = [number, number, number]

function hex(theme: Record<string, string>, name: string): Rgb {
  let value = theme[name]
  while (value?.startsWith('var(')) value = theme[value.slice(4, -1).trim()]
  assert.match(value ?? '', /^#[0-9a-f]{6}$/i, `${name} resolves to a solid colour, got ${value}`)
  return [1, 3, 5].map((at) => Number.parseInt(value.slice(at, at + 2), 16)) as Rgb
}

function contrast(a: Rgb, b: Rgb): number {
  const luminance = (color: Rgb) => {
    const [r, g, blue] = color.map((channel) => {
      const s = channel / 255
      return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
    })
    return 0.2126 * r + 0.7152 * g + 0.0722 * blue
  }
  const [light, darker] = [luminance(a), luminance(b)].sort((x, y) => y - x)
  return (light + 0.05) / (darker + 0.05)
}

const SURFACES = ['--aurora-page-bg', '--aurora-panel-medium', '--aurora-panel-strong', '--aurora-control-surface']

for (const [name, theme] of Object.entries(themes)) {
  test(`${name}: an unticked checkbox or radio outline stands out by 3:1 on every surface`, () => {
    for (const surface of [...SURFACES, '--aurora-hover-bg']) {
      const ratio = contrast(hex(theme, '--aurora-control-outline'), hex(theme, surface))
      assert.ok(ratio >= 3, `${surface}: ${ratio.toFixed(2)}`)
    }
  })
}

test('checkboxes and radios draw the control outline', () => {
  for (const component of ['checkbox', 'radio-group']) {
    const source = readFileSync(new URL(`../components/ui/${component}.tsx`, import.meta.url), 'utf8')
    assert.match(source, /border-aurora-control-outline/)
    assert.doesNotMatch(source, /border-input/)
  }
  assert.match(globals, /--color-aurora-control-outline: var\(--aurora-control-outline\);/)
})
