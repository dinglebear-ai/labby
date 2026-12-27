import assert from 'node:assert/strict'
import test from 'node:test'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { SafeMarkdown } from './safe-markdown'

test('rewrites markdown links while preserving the shared URL safety gate', () => {
  const rewritten = renderToStaticMarkup(
    <SafeMarkdown
      text="[Next](./NEXT.md)"
      transformUrl={(url) => (url === './NEXT.md' ? '/docs?doc=NEXT.md' : url)}
    />,
  )

  assert.match(rewritten, /href="\/docs\?doc=NEXT\.md"/)

  const blocked = renderToStaticMarkup(
    <SafeMarkdown
      text="[Unsafe](./NEXT.md)"
      transformUrl={() => 'javascript:alert(1)'}
    />,
  )

  assert.doesNotMatch(blocked, /javascript:/i)
})

test('drops raw HTML, images, and unsafe URL schemes', () => {
  const rendered = renderToStaticMarkup(
    <SafeMarkdown
      text={[
        '<script>alert(1)</script>',
        '<img src="https://example.com/raw.png" onerror="alert(1)">',
        '![Markdown image](https://example.com/image.png)',
        '[Data](data:text/html,boom)',
        '[File](file:///tmp/secret)',
        '[Protocol relative](//evil.example/path)',
        '[HTTPS](https://example.com/docs)',
        '[Mail](mailto:docs@example.com)',
      ].join('\n\n')}
    />,
  )

  assert.doesNotMatch(rendered, /<script|<img|onerror="/i)
  assert.match(rendered, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/)
  assert.doesNotMatch(rendered, /data:text|file:\/\/|href="\/\/evil\.example/i)
  assert.match(rendered, /href="https:\/\/example\.com\/docs"/)
  assert.match(rendered, /href="mailto:docs@example.com"/)
})

function headingIds(text: string, sectionLinks = true) {
  const rendered = renderToStaticMarkup(<SafeMarkdown text={text} sectionLinks={sectionLinks} />)
  return [...rendered.matchAll(/<h[1-6]([^>]*)>/g)].map(([, attributes]) => attributes.match(/ id="([^"]*)"/)?.[1])
}

test('headings carry the anchors GitHub gives them', () => {
  const cases: Array<[string, string | undefined]> = [
    ['Plain Heading', 'plain-heading'],
    ['`labby serve` -- flags & env', 'labby-serve----flags--env'],
    ['Direct [client](./x.md) *packages*', 'direct-client-packages'],
    ['snake_case v1.2 (beta)?', 'snake_case-v12-beta'],
    ['R&amp;D \\<raw\\>', 'rd-raw'],
    ['Setup <a name="setup"></a>', 'setup-'],
    ['![Logo](x.png) Brand', '-brand'],
    ['Čeština 日本語 ١٢٣ e\u0301', 'čeština-日本語-١٢٣-e\u0301'],
    ['Ünï — dash … ½', 'ünï--dash--'],
    ['?!', undefined],
  ]
  for (const [heading, anchor] of cases) {
    assert.deepEqual(headingIds(`## ${heading}`), [anchor && `md-section-${anchor}`], heading)
  }
  assert.deepEqual(headingIds('Setext\n===\n\n> ### Quoted\n\n- # Listed\n\n```\n# Code\n```'), [
    'md-section-setext', 'md-section-quoted', 'md-section-listed',
  ])
})

test('repeated headings are numbered and every section id stays unique', () => {
  assert.deepEqual(headingIds('# Foo\n# Foo\n# Foo 1\n# Foo\n# foo'), [
    'md-section-foo', 'md-section-foo-1', 'md-section-foo-1-1', 'md-section-foo-2', 'md-section-foo-3',
  ])
  assert.deepEqual(headingIds('# Foo 1\n# Foo\n# Foo'), ['md-section-foo-1', 'md-section-foo', 'md-section-foo-2'])

  const many = headingIds('# Same\n'.repeat(3000))
  assert.equal(new Set(many).size, 3000)
  assert.equal(many.at(-1), 'md-section-same-2999')
})

test('no heading takes an id or a window property that something else owns', () => {
  const text = '# location\n# `__proto__`\n# constructor\n# fn-1\n# footnote-label\n\nText[^1]\n\n[^1]: Note'
  assert.deepEqual(headingIds(text), [
    'md-section-location', 'md-section-__proto__', 'md-section-constructor', 'md-section-fn-1', 'md-section-footnote-label',
    'footnote-label',
  ])
  const rendered = renderToStaticMarkup(<SafeMarkdown text={text} sectionLinks />)
  const ids = [...rendered.matchAll(/ id="([^"]*)"/g)].map(([, id]) => id)
  assert.equal(new Set(ids).size, ids.length)
})

test('headings get ids only where section links are asked for', () => {
  assert.deepEqual(headingIds('# Foo'), ['md-section-foo'])
  assert.deepEqual(headingIds('# Foo', false), [undefined])
  assert.deepEqual(headingIds('# Foo'), ['md-section-foo'])
})
