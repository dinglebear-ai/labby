import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import test from 'node:test'

import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { AURORA_MESSAGE_SURFACE, AURORA_STAT_PANEL, controlTone, pillTone } from '../components/aurora/tokens'
import { DetailIconButton } from '../components/gateway/gateway-detail-chrome'
import { EmptyState } from '../components/gateway/empty-state'
import { AURORA_GATEWAY_DISABLED_ROW, AURORA_GATEWAY_ROW, gatewayActionTone } from '../components/gateway/gateway-theme'
import { GatewayTableSkeleton } from '../components/gateway/table-skeleton'
import { LogsPageContent } from '../components/logs/logs-page-content'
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

// A row with a control in it may be shown at this opacity.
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

/** The declarations of one rule, by its whole selector. */
function rule(css: string, selector: string): string {
  const at = css.indexOf(`\n${selector} {`)
  assert.notEqual(at, -1, `${selector} exists`)
  return css.slice(at, css.indexOf('}', at))
}

for (const [name, theme] of Object.entries({ dark, light })) {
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

test('map labels, chips and inspector figures follow the light theme', () => {
  for (const selector of ['.light .orbit-ring-label', '.light .orbit-moon', '.light .orbit-moon-title', '.light .orbit-chip', '.light .orbit-insp-big span']) rule(globals, selector)
  assert.match(rule(globals, '.light .orbit-ring-label'), /color: var\(--aurora-text-muted\)/)
  const alpha = Number(rule(globals, '.orbit-ring-label').match(/color: rgba\(103, 203, 250, ([\d.]+)\)/)?.[1])
  const page = hex(dark, '--aurora-page-bg')
  assert.ok(contrast(over([103, 203, 250], alpha, page), page) >= 4.5)
  assert.doesNotMatch(globals, /\.orbit-chip-count \{[^}]*opacity/)
})

test('finished setup steps and switch thumbs use a colour that is defined', () => {
  const settings = read('./orbit/home-settings.css')
  const used = [...settings.matchAll(/var\((--[\w-]+)\)/g)].map((match) => match[1])
  const known = new Set([...globals.matchAll(/(--[\w-]+)\s*:/g), ...settings.matchAll(/(--[\w-]+)\s*:/g)].map((match) => match[1]))
  assert.deepEqual([...new Set(used)].filter((name) => !known.has(name)), [])
})

test('light: coloured text reads at 4.5:1 on hovered rows, navigation and badges tinted with its own colour', () => {
  const BADGE_TINT = 0.15 // the strongest tint behind coloured text, e.g. bg-aurora-success/15
  for (const color of ['--aurora-accent-primary', '--aurora-accent-strong', '--aurora-success', '--aurora-warn', '--aurora-error', '--aurora-accent-pink', '--aurora-accent-pink-strong', '--aurora-protocol', '--aurora-protocol-strong']) {
    const text = hex(light, color)
    for (const surface of ['--aurora-hover-bg', '--aurora-nav-bg']) {
      const ratio = contrast(text, hex(light, surface))
      assert.ok(ratio >= 4.5, `${color} on ${surface}: ${ratio.toFixed(2)}`)
    }
    for (const surface of SURFACES) {
      const ratio = contrast(text, over(text, BADGE_TINT, hex(light, surface)))
      assert.ok(ratio >= 4.5, `${color} on its tint over ${surface}: ${ratio.toFixed(2)}`)
    }
  }
})

test('the send icon in Phoenix reads on its fill in both themes', () => {
  const phoenix = read('./orbit/phoenix.css')
  for (const [selector, theme] of [['.phoenix-send', dark], ['.light .phoenix-send', light]] as const) {
    const ink = rule(phoenix, selector).match(/[^-]color: (#[0-9a-f]{6})/)?.[1]
    const ratio = contrast(hex({ ink: ink! }, 'ink'), hex(theme, '--aurora-accent-pink'))
    assert.ok(ratio >= 4.5, `${selector}: ${ratio.toFixed(2)}`)
  }
})

/** The colour stops of a `linear-gradient(...)` token, each laid over the base it is drawn on. */
function stops(theme: Record<string, string>, name: string, base: Rgb): Rgb[] {
  const value = theme[name]
  assert.match(value ?? '', /^linear-gradient\(/, `${name} is a gradient, got ${value}`)
  const found = [...value.matchAll(/rgba\((\d+), (\d+), (\d+), ([\d.]+)\)|var\((--[\w-]+)\)/g)]
  assert.equal(found.length, 2, `${name} has two stops`)
  return found.map(([, r, g, b, alpha, token]) => (token ? hex(theme, token) : over([Number(r), Number(g), Number(b)], Number(alpha), base)))
}

test('text on the shared control, tile and row fills reads at 4.5:1 in both themes', () => {
  const inherited = '--aurora-text-primary'
  const shared: Array<[string, string, string[]]> = [
    ['control', gatewayActionTone(), ['--aurora-error', '--aurora-accent-strong', '--aurora-text-muted']],
    ['accent control', gatewayActionTone('accent'), [inherited]],
    ['plain control', controlTone(), []],
    ['message', AURORA_MESSAGE_SURFACE, [inherited, '--aurora-text-muted']],
    ['active pill', pillTone(true), []],
    ['inactive pill', pillTone(false), []],
    ['stat', AURORA_STAT_PANEL, [inherited, '--aurora-success', '--aurora-error', '--aurora-text-muted']],
    ['row', AURORA_GATEWAY_ROW, [inherited, '--aurora-text-muted']],
    ['disabled row', AURORA_GATEWAY_DISABLED_ROW, []],
  ]
  for (const [name, classes, placed] of shared) {
    const fills = [...classes.matchAll(/bg-\(image:(--[\w-]+)\)/g)].map((match) => match[1])
    assert.ok(fills.length > 0, `${name} takes its fill from the theme: ${classes}`)
    const own = classes.match(/(?:^| )text-(aurora-[\w-]+)/)?.[1]
    for (const [themeName, theme] of Object.entries({ dark, light })) {
      for (const fill of fills) {
        for (const behind of stops(theme, fill, hex(theme, '--aurora-panel-medium'))) {
          for (const text of own ? [`--${own}`, ...placed] : placed) {
            const ratio = contrast(hex(theme, text), behind)
            assert.ok(ratio >= 4.5, `${themeName} ${name}: ${text} on ${fill}: ${ratio.toFixed(2)}`)
          }
        }
      }
    }
  }
})

test('the server list has no fill fixed to the dark theme around its text', () => {
  const empty = renderToStaticMarkup(createElement(EmptyState, { title: 'None', description: 'None yet', action: { label: 'Add', onClick() {} } }))
  const skeleton = renderToStaticMarkup(createElement(GatewayTableSkeleton, {}))
  const filters = read('../components/gateway/gateway-filters.tsx')
  for (const source of [empty, skeleton, filters]) assert.doesNotMatch(source, /bg-\[[^\]]*rgba?\(\d/)
})

test('selected and primary controls of the palette and the server page read at 4.5:1 in both themes', () => {
  const palette = read('../components/palette/palette-styles.tsx')
  const color = (selector: string, property: string) => rule(palette, `[data-palette] ${selector}`).match(new RegExp(`\\n  ${property}: ([^;]+);`))?.[1] ?? ''
  const detail = renderToStaticMarkup(createElement(DetailIconButton, { tone: 'accent' })).match(/text-\[(var\(--[\w-]+\))\]/)?.[1] ?? ''
  for (const [name, theme] of Object.entries({ dark, light })) {
    const token = (value: string) => hex({ ...theme, value }, 'value')
    const accent = hex(theme, '--aurora-accent-primary')
    // The palette's primary button and the server page's accent button: at rest and at their strongest hover tint.
    const tints = [0.09, 0.16].map((tint) => over(accent, tint, hex(theme, '--aurora-panel-strong')))
    const pairs: Array<[string, Rgb, Rgb]> = [
      ['selected pill', token(color(".pal-pill[aria-pressed='true']", 'color')), token(color(".pal-pill[aria-pressed='true']", 'background'))],
      ...tints.flatMap((fill): Array<[string, Rgb, Rgb]> => [
        ['primary button', token(color(".pal-btn[data-primary='1']", 'color')), fill],
        ['server page button', token(detail), fill],
      ]),
    ]
    for (const [place, text, fill] of pairs) {
      const ratio = contrast(text, fill)
      assert.ok(ratio >= 4.5, `${name} ${place}: ${ratio.toFixed(2)}`)
    }
    const thumb = contrast(token(color(".pal-switch[aria-checked='true'] .pal-switch-thumb", 'background')), accent)
    assert.ok(thumb >= 3, `${name} switch thumb: ${thumb.toFixed(2)}`)
  }
})

test('map connections, packets, note dots and one-colour client logos stand out by 3:1 in both themes', () => {
  const AT_REST = Number(rule(globals, '.orbit-edge').match(/stroke-opacity: ([\d.]+)/)?.[1])
  for (const [name, theme] of Object.entries({ dark, light })) {
    const page = hex(theme, '--aurora-page-bg')
    const marks: Array<[string, string, number]> = [
      ['.orbit-edge.client', 'stroke', AT_REST], ['.orbit-edge.ok', 'stroke', AT_REST], ['.orbit-edge.warn', 'stroke', AT_REST],
      ['.orbit-particle.client', 'fill', 1], ['.orbit-particle.ok', 'fill', 1], ['.orbit-particle.warn', 'fill', 1],
      ['.orbit-map-note-dot', 'background', 1], ['.orbit-map-note-dot.error', 'background', 1], ['.orbit-map-note-dot.warn', 'background', 1], ['.orbit-map-note-dot.pink', 'background', 1],
    ]
    for (const [selector, property, alpha] of marks) {
      const value = rule(globals, selector).match(new RegExp(`${property}: (#[0-9a-f]{6}|var\\(--[\\w-]+\\))`))?.[1] ?? ''
      const ratio = contrast(over(hex({ ...theme, value }, 'value'), alpha, page), page)
      assert.ok(ratio >= 3, `${name} ${selector}: ${ratio.toFixed(2)}`)
    }
  }
  const logo = rule(globals, '.orbit-client-logo')
  const [disc, ink] = ['background', '--orbit-logo-ink'].map((name) => logo.match(new RegExp(`\\n  ${name}: (#[0-9a-f]{6});`))?.[1] ?? '')
  assert.ok(contrast(hex({ disc }, 'disc'), hex({ ink }, 'ink')) >= 3)
  assert.match(globals, /\.orbit-client-logo \.mono \{[^}]*background: var\(--orbit-logo-ink\)/)
  // Phoenix drops the disc, so there the logo takes the theme's own ink.
  for (const [body] of read('./orbit/phoenix.css').matchAll(/[^}]*orbit-client-logo[^}]*\{[^}]*background: none[^}]*\}/g)) {
    assert.match(body, /--orbit-logo-ink: var\(--aurora-text-primary\)/)
  }
})

/** The column header of each log stream: the tint and the colour under it, its height, and the height the stream reserves for it. */
function logStreams() {
  const token = (value = '') => value.match(/var\((--[\w-]+)\)/)?.[1] ?? ''
  const observe = read('./orbit/observe.css')
  const head = rule(observe, '[data-observe-page] .observe-log-head')
  const [, tint, base] = head.match(/\n {2}background: (linear-gradient\(.*\) )?(var\(.*\));/) ?? []
  const embedded = renderToStaticMarkup(createElement(LogsPageContent, { embedded: true }))
  const header = ` ${embedded.match(/data-log-header="1" class="([^"]*)"/)?.[1]} `
  const color = globals.match(new RegExp(`--color-${header.match(/ bg-(aurora-[\w-]+) /)?.[1]}: (.*);`))?.[1]
  return [
    {
      name: 'the Logs page', tint: token(tint), base: token(base),
      height: head.match(/\n {2}min-height: (\d+)px;/)?.[1],
      reserved: rule(observe, '[data-observe-page] .observe-log-scroll').match(/scroll-padding-top: (\d+)px;/)?.[1],
    },
    {
      // An arbitrary colour would win over the named one; a gradient lies on top of it.
      name: 'the server page', tint: token(header.match(/ bg-\[(linear-gradient\(.*?)\] /)?.[1]), base: token(header.match(/ bg-\[(var\(.*?)\] /)?.[1] ?? color),
      height: header.match(/ h-(\d+) /)?.[1],
      reserved: embedded.match(/role="log"[^>]* class="[^"]*\bscroll-pt-(\d+)\b/)?.[1],
    },
  ]
}

for (const [at, name] of ['the Logs page', 'the server page'].entries()) {
  test(`${name}: the log column header is opaque and readable in both themes, so scrolled lines never show through`, () => {
    // Inside the dark sheet panel tokens are see-through, so the colour under the tint has to be a solid one there too.
    const sheet = { ...dark, ...tokens('html:not(.light) .orbit-sheet') }
    assert.match(sheet['--aurora-panel-medium'], /^rgba/)
    const { tint, base } = logStreams()[at]
    for (const [themeName, theme] of Object.entries({ sheet, light })) {
      const solid = hex(theme, base)
      const [r, g, b, alpha] = theme[tint]?.match(/^rgba\((\d+), (\d+), (\d+), ([\d.]+)\)$/)?.slice(1).map(Number) ?? [...hex(theme, tint), 1]
      const ratio = contrast(hex(theme, '--aurora-text-muted'), over([r, g, b], alpha, solid))
      assert.ok(ratio >= 4.5, `${themeName}: ${ratio.toFixed(2)}`)
    }
  })
}

test('a log line reached from below stops under the column header, not behind it', () => {
  for (const { name, height, reserved } of logStreams()) {
    assert.ok(height, `${name}: the header has a fixed height`)
    assert.equal(reserved, height, name)
  }
})

test('default form controls retain a visible outline and switch thumb in light mode', () => {
  for (const component of ['input', 'textarea', 'select', 'toggle', 'switch']) {
    const source = read('../components/ui/' + component + '.tsx')
    assert.match(source, /border-aurora-control-outline/, component)
  }
  for (const surface of SURFACES) assert.ok(contrast(hex(light, '--aurora-control-outline'), hex(light, surface)) >= 3, surface)
  const source = read('../components/ui/switch.tsx')
  assert.match(source, /data-\[state=unchecked\]:bg-aurora-control-outline/)
  assert.match(source, /data-\[state=checked\]:bg-primary-foreground/)
  for (const theme of [dark, light]) {
    assert.ok(contrast(hex(theme, '--aurora-control-outline'), hex(theme, '--aurora-control-surface')) >= 3)
    assert.ok(contrast(hex(theme, '--primary-foreground'), hex(theme, '--aurora-accent-primary')) >= 3)
  }
})

test('server inventory selected category has theme-relative readable fill', () => {
  const source = read('../components/orbit/pages/gateway/server-detail-page.tsx')
  const selected = source.match(/inventoryFilter === value\s*\? '([^']+)'/)?.[1] ?? ''
  assert.match(selected, /bg-aurora-accent-primary\/14/)
  assert.match(selected, /text-aurora-accent-strong/)
  for (const theme of [dark, light]) for (const surface of SURFACES) {
    const fill = over(hex(theme, '--aurora-accent-primary'), 0.14, hex(theme, surface))
    assert.ok(contrast(hex(theme, '--aurora-accent-strong'), fill) >= 4.5, surface)
  }
})

test('Phoenix activity hues read against their tinted background in both themes', () => {
  const timeline = read('../components/console/phoenix-event-timeline.tsx')
  const kinds = ['subagent', 'hook', 'web', 'skill', 'error']
  for (const [name, theme] of Object.entries({ dark, light })) {
    for (const kind of kinds) {
      const line = timeline.match(new RegExp('^  ' + kind + ':.*$', 'm'))?.[0] ?? ''
      const token = '--phoenix-event-' + kind
      assert.ok(line.includes('text-[color:var(' + token + ')]'), kind + ' uses a theme-relative hue')
      for (const surface of SURFACES) {
        const base = hex(theme, surface)
        const foreground = hex(theme, token)
        const ratio = contrast(foreground, over(foreground, 0.1, base))
        assert.ok(ratio >= 4.5, name + ' ' + kind + ' on ' + surface + ': ' + ratio.toFixed(2))
      }
    }
  }
})

test('custom connection placeholders retain the readable muted color', () => {
  for (const path of ['../components/gateway/gateway-custom-connection-form.tsx', '../components/gateway/gateway-form-dialog.tsx']) {
    assert.ok(/placeholder:text-aurora-text-muted(?: |')/.test(read(path)), path)
    assert.ok(!/placeholder:text-aurora-text-muted\/[0-9]+/.test(read(path)), path)
  }
})

test('packaged inspector light accent and status text remains readable on its own surfaces', () => {
  const asset = read('../../../crates/labby/src/mcp/assets/code_mode_app.html')
  // Read just the static CSS; the packaged application's script is never run.
  const css = asset.match(/<style>([\s\S]*?)<\/style>/)?.[1] ?? ''
  const scheme = css.match(/html\.light\{([^}]+)\}/)?.[1] ?? ''
  const theme = Object.fromEntries([...scheme.matchAll(/(--[\w-]+):\s*(#[0-9a-f]{6})(?:;|$)/gi)].map(([, name, value]) => [name, value]))
  const roles = [
    ['--aurora-accent-primary', '.info{color:var(--aurora-accent-primary)}', 0.05],
    ['--aurora-accent-strong', '.action-label{', 0.05],
    ['--aurora-success', '.ok{color:var(--aurora-success)}', 0.10],
    ['--aurora-warn', '.trunc{', 0.09],
  ] as const
  const surfaces = ['--aurora-page-bg', '--aurora-panel-strong', '--aurora-panel-strong-top', '--aurora-control-surface', '--aurora-hover-bg']
  const failures: string[] = []
  for (const [token, selector, alpha] of roles) {
    const role = css.slice(css.indexOf(selector), css.indexOf('}', css.indexOf(selector)) + 1)
    assert.ok(role.includes('color:var(' + token + ')'), selector + ' keeps its text color')
    const text = hex(theme, token)
    for (const surface of surfaces) {
      const base = hex(theme, surface)
      for (const [place, behind] of [['plain', base], ['own tint', over(text, alpha, base)]] as const) {
        const ratio = contrast(text, behind)
        if (ratio < 4.5) failures.push(token + ' on ' + surface + ' (' + place + '): ' + ratio.toFixed(2))
      }
    }
  }
  assert.deepEqual(failures, [], 'all packaged light text is at least 4.5:1')
  for (const [token] of roles) assert.equal(theme[token], light[token], token + ' uses the reviewed web palette')
})

test('text is not faded below 4.5:1 anywhere', () => {
  const found: string[] = []
  const failures: string[] = []
  for (const folder of ['../components', '.']) {
    for (const entry of readdirSync(new URL(folder, import.meta.url), { recursive: true, encoding: 'utf8' })) {
      if (!/\.(tsx?|css)$/.test(entry) || /\.test\./.test(entry)) continue
      for (const line of read(`${folder}/${entry}`).split('\n')) {
        // A mix with the text colours is ink, unless the line paints a surface.
        const mixed = /background|border|shadow|gradient/i.test(line) ? [] : [...line.matchAll(/color-mix\(in srgb, ?var\(--(aurora-text-(?:muted|primary))\) (\d+)%, ?transparent\)/g)]
        const named = [...line.matchAll(/[\s'":]text-((?:aurora-[a-z-]+)|muted-foreground)\/(\d+)/g)]
        for (const [, token, percent] of [...mixed, ...named]) {
          found.push(token)
          for (const [name, theme] of Object.entries({ dark, light })) for (const surface of SURFACES) {
            const base = hex(theme, surface)
            const ratio = contrast(over(hex(theme, `--${token}`), Number(percent) / 100, base), base)
            if (ratio < 4.5) failures.push(`${folder}/${entry}: ${token} at ${percent}% on ${surface}, ${name}: ${ratio.toFixed(2)}`)
          }
        }
      }
    }
  }
  assert.ok(found.length > 0, 'faded text is still recognised')
  assert.deepEqual(failures, [])
})

test('a tool that is not exposed is listed in full strength', () => {
  const table = read('../components/gateway/tool-exposure-table.tsx')
  assert.doesNotMatch(table, /exposed \?[^\n]*opacity-\d/)
  assert.doesNotMatch(read('../components/gateway/exposure-policy-editor.tsx'), /<Badge[^>]*opacity-\d/)
})

test('the text editor takes its syntax colours from the theme', () => {
  const colors = [...read('../components/ui/text-surface-theme.ts').matchAll(/\{ tag: .*? color: '([^']+)'/g)].map((match) => match[1])
  assert.ok(colors.length > 0)
  for (const color of new Set(colors)) {
    const token = color.match(/^var\((--aurora-[\w-]+)\)$/)?.[1]
    assert.ok(token, `${color} follows the theme`)
    for (const theme of [dark, light]) for (const surface of SURFACES) assert.ok(contrast(hex(theme, token), hex(theme, surface)) >= 4.5, `${token} on ${surface}`)
  }
})
