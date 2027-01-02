import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { ArtifactFrontmatterPreview } from './artifact-frontmatter-preview'

const metadata = { name: 'repo-triage', description: '<script>literal</script>', tags: ['review', 'github'], license: 'MIT', compatibility: '', allowedTools: 'Read Search' }
test('frontmatter preview uses composed fields as literal text, not executable HTML', () => {
  const html = renderToStaticMarkup(<ArtifactFrontmatterPreview kind="Skill" metadata={metadata} />)
  assert.match(html, /name: &quot;repo-triage&quot;/)
  assert.doesNotMatch(html, /tags:/)
  assert.match(html, /license: &quot;MIT&quot;/)
  assert.match(html, /allowed-tools: &quot;Read Search&quot;/)
  assert.match(html, /&lt;script&gt;literal&lt;\/script&gt;/)
  assert.doesNotMatch(html, /<script>/i)
  assert.match(html, /aria-label="Copy the top of the file"/)
})
test('non-Markdown artifacts do not acquire invented YAML frontmatter', () => {
  assert.equal(renderToStaticMarkup(<ArtifactFrontmatterPreview kind="MCP" metadata={metadata} />), '')
})
