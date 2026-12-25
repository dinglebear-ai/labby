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

const over = (top: Rgb, alpha: number, base: Rgb) => top.map((channel, index) => channel * alpha + base[index] * (1 - alpha)) as Rgb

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

/** The declarations of one rule, by its whole selector. */
function rule(css: string, selector: string): string {
  const at = css.indexOf(`\n${selector} {`)
  assert.notEqual(at, -1, `${selector} exists`)
  return css.slice(at, css.indexOf('}', at))
}

for (const [name, theme] of Object.entries(themes)) {
  test(`${name}: an unticked checkbox or radio outline stands out by 3:1 on every surface`, () => {
    for (const surface of [...SURFACES, '--aurora-hover-bg']) {
      const ratio = contrast(hex(theme, '--aurora-control-outline'), hex(theme, surface))
      assert.ok(ratio >= 3, `${surface}: ${ratio.toFixed(2)}`)
    }
  })

  test(`${name}: accent and status text reads at 4.5:1 on every surface`, () => {
    for (const color of ['--aurora-accent-primary', '--aurora-accent-strong', '--aurora-success', '--aurora-warn', '--aurora-error', '--aurora-accent-pink', '--aurora-protocol', '--aurora-text-muted']) {
      for (const surface of SURFACES) {
        const ratio = contrast(hex(theme, color), hex(theme, surface))
        assert.ok(ratio >= 4.5, `${color} on ${surface}: ${ratio.toFixed(2)}`)
      }
    }
  })

  test(`${name}: text on a filled accent or status control reads at 4.5:1`, () => {
    const pairs = [
      ['--primary-foreground', '--primary'],
      ['--sidebar-primary-foreground', '--sidebar-primary'],
      ['--info-foreground', '--info'],
      ['--success-foreground', '--success'],
      ['--success-foreground', '--aurora-success'],
      ['--destructive-foreground', '--destructive'],
      // .orbit-btn-primary, at rest and on hover
      ['--aurora-page-bg', '--aurora-accent-primary'],
      ['--aurora-page-bg', '--aurora-accent-strong'],
    ]
    for (const [text, fill] of pairs) {
      const ratio = contrast(hex(theme, text), hex(theme, fill))
      assert.ok(ratio >= 4.5, `${text} on ${fill}: ${ratio.toFixed(2)}`)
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

test('map labels, chips and inspector figures follow the light theme', () => {
  for (const selector of ['.light .orbit-ring-label', '.light .orbit-moon', '.light .orbit-moon-title', '.light .orbit-chip', '.light .orbit-insp-big span']) rule(globals, selector)
  assert.match(rule(globals, '.light .orbit-ring-label'), /color: var\(--aurora-text-muted\)/)
  const alpha = Number(rule(globals, '.orbit-ring-label').match(/color: rgba\(103, 203, 250, ([\d.]+)\)/)?.[1])
  const page = hex(themes.dark, '--aurora-page-bg')
  assert.ok(contrast(over([103, 203, 250], alpha, page), page) >= 4.5)
  assert.doesNotMatch(globals, /\.orbit-chip-count \{[^}]*opacity/)
})

test('finished setup steps and switch thumbs use a colour that is defined', () => {
  const settings = read('./orbit/home-settings.css')
  const used = [...settings.matchAll(/var\((--[\w-]+)\)/g)].map((match) => match[1])
  const known = new Set([...globals.matchAll(/(--[\w-]+)\s*:/g), ...settings.matchAll(/(--[\w-]+)\s*:/g)].map((match) => match[1]))
  assert.deepEqual([...new Set(used)].filter((name) => !known.has(name)), [])
})

test('log column headers are opaque, so scrolled lines never show through', () => {
  // The dark sheet makes panel tokens translucent, so the tint sits on the solid page colour.
  assert.match(rule(read('./orbit/observe.css'), '[data-observe-page] .observe-log-head'), /background: linear-gradient\([^;]*\) var\(--aurora-page-bg\)/)
  const embedded = readFileSync(new URL('../components/logs/logs-page-content.tsx', import.meta.url), 'utf8')
  const header = embedded.match(/data-log-header="1" className="([^"]*)"/)?.[1] ?? ''
  assert.match(header, /(^| )bg-aurora-page-bg( |$)/)
  assert.doesNotMatch(globals, /html:not\(\.light\) \.orbit-sheet \{[^}]*--aurora-page-bg/)
})
