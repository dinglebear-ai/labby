import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { Checkbox } from '../components/ui/checkbox'
import { RadioGroup, RadioGroupItem } from '../components/ui/radio-group'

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

const dark = { ...tokens(':root'), ...tokens('.dark') }
const light = { ...dark, ...tokens('.light') }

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

/** The token behind the border colour that an unticked control is rendered with. */
function restingOutline(markup: string, slot: string): string {
  const classes = markup.match(new RegExp(`<button[^>]*data-slot="${slot}"[^>]*>`))?.[0].match(/class="([^"]*)"/)?.[1].split(/\s+/) ?? []
  const colors = classes.filter((name) => /^border-[a-z]/.test(name))
  assert.equal(colors.length, 1, `${slot} has one resting border colour, got ${colors}`)
  const color = globals.match(new RegExp(`--color-${colors[0].slice('border-'.length)}: var\\((--[\\w-]+)\\);`))
  assert.ok(color, `${colors[0]} is a defined colour`)
  return color[1]
}

const OUTLINES = {
  checkbox: restingOutline(renderToStaticMarkup(createElement(Checkbox)), 'checkbox'),
  radio: restingOutline(renderToStaticMarkup(createElement(RadioGroup, null, createElement(RadioGroupItem, { value: 'a' }))), 'radio-group-item'),
}

// A tool that is not exposed is listed at this opacity, with its checkbox (components/gateway/tool-exposure-table.tsx).
const FADED = 0.7
// The strongest accent tint used behind a selectable row: --aurora-tint-soft.
const TINT = 0.18

const island = tokens('.light [data-dark-island]')
const BOX_SURFACES = [...SURFACES, '--aurora-nav-bg', '--aurora-hover-bg']
const boxThemes: Array<[string, Record<string, string>, string[]]> = [
  ['dark', dark, BOX_SURFACES],
  ['light', light, BOX_SURFACES],
  // An island swaps only its panels and controls for the dark ones, and hovers with a tint of the accent.
  ['dark island in light', { ...light, ...island, '--aurora-hover-bg': dark['--aurora-hover-bg'] }, BOX_SURFACES.filter((name) => name in island)],
]

for (const [name, theme, surfaces] of boxThemes) {
  for (const [control, token] of Object.entries(OUTLINES)) {
    test(`${name}: the outline of an unticked ${control} stands out by 3:1 wherever it is shown`, () => {
      const outline = hex(theme, token)
      const hover = hex(theme, '--aurora-hover-bg')
      const accent = hex(theme, '--aurora-accent-primary')
      for (const surface of surfaces) {
        const base = hex(theme, surface)
        const places: Array<[string, Rgb, Rgb]> = [
          ['plain', outline, base],
          ['accent tint', outline, over(accent, TINT, base)],
          ['faded row', over(outline, FADED, base), base],
          ['faded row, hovered', over(outline, FADED, base), over(hover, FADED, base)],
        ]
        for (const [place, line, behind] of places) {
          const ratio = contrast(line, behind)
          assert.ok(ratio >= 3, `${token} on ${surface}, ${place}: ${ratio.toFixed(2)}`)
        }
      }
    })
  }
}
