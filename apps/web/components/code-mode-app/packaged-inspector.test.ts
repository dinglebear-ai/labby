import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

import { Window } from 'happy-dom'

const packaged = readFileSync(new URL('../../../../crates/labby/src/mcp/assets/code_mode_app.html', import.meta.url), 'utf8')
const URI = 'ui://demo/app.html'

/** Runs the packaged page's own script against a stand-in for its bundled MCP Apps bridge. */
async function renderPackagedWidget(content: Record<string, unknown>): Promise<Element> {
  const window = new Window()
  const [, body] = packaged.split(/<body[^>]*>/)
  window.document.body.innerHTML = body.slice(0, body.indexOf('<script>'))
  const [, script] = packaged.split('const { App } = globalThis.ExtApps;')
  const trace = { kind: 'code_mode_execute_trace', call_count: 1, calls: [{ id: 'demo::show', ok: true, elapsed_ms: 1, ui: { resourceUri: URI } }] }
  class App {
    ontoolresult?: (result: unknown) => void
    readServerResource = async () => ({ contents: [{ uri: URI, mimeType: 'text/html;profile=mcp-app', ...content }] })
    connect = async () => this.ontoolresult?.({ structuredContent: trace })
  }
  const run = new Function('App', 'window', 'document', 'navigator', 'requestAnimationFrame', script.slice(0, script.indexOf('</script>')))
  run(App, window, window.document, window.navigator, (callback: () => void) => setTimeout(callback, 0))
  await new Promise((resolve) => setTimeout(resolve, 20))
  const frame = window.document.querySelector('#externalMcpBody iframe')
  assert.ok(frame, 'the widget is shown')
  return frame as unknown as Element
}

const OPENING = /^<!doctype html><meta http-equiv="Content-Security-Policy" content="([^"]*)">/

/** Checks a frame's own limits and that its document opens with a policy; returns both. */
function isolatedFrame(frame: Element) {
  assert.deepEqual((frame.getAttribute('sandbox') ?? '').split(' ').sort(), ['allow-forms', 'allow-scripts'])
  assert.equal(frame.getAttribute('referrerpolicy'), 'no-referrer')
  assert.equal(frame.getAttribute('src'), null)
  const srcdoc = frame.getAttribute('srcdoc') ?? ''
  const policy = OPENING.exec(srcdoc)?.[1]
  assert.ok(policy, 'the policy is the first thing in the document')
  return { srcdoc, policy, document: new new Window().DOMParser().parseFromString(srcdoc, 'text/html') as unknown as Document }
}

const directives = (policy: string) => Object.fromEntries(policy.split('; ').map((directive) => {
  const [name, ...sources] = directive.split(' ')
  return [name, sources.join(' ')]
}))

/** The policy that holds for the widget, the same on both documents. */
async function widgetPolicy(csp?: unknown) {
  const outer = isolatedFrame(await renderPackagedWidget({ text: '<p>widget</p>', ...(csp === undefined ? {} : { _meta: { ui: { csp } } }) }))
  const inner = isolatedFrame(outer.document.querySelector('iframe')!)
  assert.equal(inner.policy, outer.policy)
  return directives(outer.policy)
}

const CLOSED = {
  'default-src': "'none'",
  'script-src': "'unsafe-inline'",
  'style-src': "'unsafe-inline'",
  'img-src': 'data: blob:',
  'media-src': 'data: blob:',
  'font-src': 'data:',
  'connect-src': "'none'",
  'frame-src': "'none'",
  'form-action': "'none'",
  'base-uri': "'none'",
  webrtc: "'block'",
}

test('a widget in the packaged inspector that declares no domains reaches none', async () => {
  assert.deepEqual(await widgetPolicy(), CLOSED)
  assert.deepEqual(await widgetPolicy({ connectDomains: [], resourceDomains: 'https://cdn.example.com', frameDomains: null }), CLOSED)
})

test('a widget in the packaged inspector reaches the outside domains it declares', async () => {
  assert.deepEqual(await widgetPolicy({
    connectDomains: ['https://api.example.com', 'wss://*.live.example.com:8443'],
    resourceDomains: ['https://CDN.example.com/'],
    frameDomains: ['https://player.example.com'],
    baseUriDomains: ['https://base.example.com'],
  }), {
    ...CLOSED,
    'script-src': "'unsafe-inline' https://cdn.example.com",
    'style-src': "'unsafe-inline' https://cdn.example.com",
    'img-src': 'data: blob: https://cdn.example.com',
    'media-src': 'data: blob: https://cdn.example.com',
    'font-src': 'data: https://cdn.example.com',
    'connect-src': 'https://api.example.com wss://*.live.example.com:8443',
    'frame-src': 'https://player.example.com',
  })
})

test('a declared entry that is not one outside origin is dropped', async () => {
  const entries = [
    '*', 'https:', 'https://*', 'https://*.com', "'unsafe-eval'", "'self'", 'data:', '',
    'https://a.example.com; script-src *', 'https://a.example.com *', 'https://a.example.com"><script>', 'https://a.example.com\n*',
    'https://a.example.com/path', 'https://user@a.example.com', 'http://a.example.com', 'ws://a.example.com',
    'https://localhost', 'https://localhost:8765', 'https://app.localhost', 'https://nas.local', 'https://api.internal', 'https://router.home.arpa',
    'https://intranet', 'https://127.0.0.1', 'https://192.168.1.10:8443', 'https://[::1]', 'https://0x7f.1', 'https://2130706433',
    7, null, { host: 'a.example.com' },
  ]
  assert.deepEqual(await widgetPolicy({ connectDomains: entries, resourceDomains: entries, frameDomains: entries }), CLOSED)
})

test('widget markup in the packaged inspector stays inside the inner frame and reaches it unchanged', async () => {
  const documents = [
    '"></iframe><script>outside()</script><iframe srcdoc="',
    "'></iframe><img src=x>",
    '&quot;&gt;&lt;/iframe&gt;<b>entity</b> &amp;quot; &#34;&#x22;',
    '--></style></script></title></textarea></head></body></html><p>closed everything</p>',
    '<!doctype html><html lang="en"><head><meta http-equiv="Content-Security-Policy" content="default-src *"></head><body>own policy</body></html>',
    '<main data-x="a&b" title=\'$& $1 $`\'>dollar and ampersand</main>',
  ]
  for (const text of documents) {
    const outer = isolatedFrame(await renderPackagedWidget({ text }))
    const elements = [...outer.document.querySelectorAll('*')].map((element) => element.tagName)
    assert.deepEqual(elements.filter((name) => !['HTML', 'HEAD', 'BODY'].includes(name)), ['META', 'STYLE', 'IFRAME'], text)
    const inner = isolatedFrame(outer.document.querySelector('iframe')!)
    assert.equal(inner.srcdoc.replace(OPENING, ''), text)
  }
})
