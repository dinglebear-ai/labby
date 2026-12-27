import test from 'node:test'
import assert from 'node:assert/strict'
import {
  builderInputSpecs,
  inputSpecFromSchema,
  inputSpecsFrontmatter,
} from './builder-inputs'
import { inheritedInputSchema } from './execution-preview-model'
test('guided edit preserves complete existing input contracts without requiring example values', () => {
  const existing = {
    required: {
      ty: 'number' as const,
      required: true,
      nullable: false,
      description: 'Current ratio',
    },
    optional: { ty: 'boolean' as const, required: false, default: false },
    nullable: { ty: 'json' as const, nullable: true, default: null },
  }
  const result = builderInputSpecs(existing, {
    required: 1,
    optional: false,
    nullable: null,
    newInput: 'value',
  })
  for (const name of Object.keys(existing))
    assert.deepEqual(result[name], existing[name as keyof typeof existing])
  assert.match(
    inputSpecsFrontmatter(result).join('\n'),
    /required:\n {4}type: number\n {4}required: true\n {4}nullable: false\n {4}description: Current ratio/,
  )
  assert.equal(
    Object.prototype.hasOwnProperty.call(result.required, 'default'),
    false,
  )
})
test('new required inputs preserve schema type without manufactured defaults and omit nested credentials', () => {
  assert.deepEqual(
    inputSpecFromSchema({ type: 'number', description: 'Ratio' }),
    { ty: 'number', required: true, description: 'Ratio' },
  )
  assert.deepEqual(
    builderInputSpecs({}, { settings: { password: 'secret' }, host: 'node' }),
    {
      settings: { ty: 'json', required: true },
      host: { ty: 'string', default: 'node', required: false },
    },
  )
})

test('mapped input sensitivity omits new and existing generic defaults from saved frontmatter', () => {
  const sensitivity = { type: 'object', properties: { value: { writeOnly: true }, settings: { properties: { value: { format: 'password' } } } } }
  const specs = builderInputSpecs({ value: { ty: 'string', default: 'old-secret', required: false, description: 'Credential alias' } }, { value: 'new-secret', settings: { value: 'nested-secret' }, host: 'node' }, sensitivity)
  assert.deepEqual(specs.value, { ty: 'string', required: true, description: 'Credential alias' })
  assert.deepEqual(specs.settings, { ty: 'json', required: true })
  assert.equal(specs.host.default, 'node')
  assert.doesNotMatch(inputSpecsFrontmatter(specs).join('\n'), /old-secret|new-secret|nested-secret/)
})

test('a changed example becomes the saved default of an input that is already declared', () => {
  const existing = {
    host: { ty: 'string' as const, required: false, default: 'old', description: 'Node' },
    ratio: { ty: 'number' as const, required: true, default: 0.5 },
    limit: { ty: 'integer' as const, required: false, default: 5 },
    tags: { ty: 'array' as const, required: false, default: ['a'] },
    note: { ty: 'string' as const, required: false },
  }
  assert.deepEqual(builderInputSpecs(existing, { host: 'new', ratio: 1, limit: 'all', tags: null, note: 'hi' }), {
    host: { ty: 'string', required: false, default: 'new', description: 'Node' },
    ratio: { ty: 'number', required: true, default: 1 },
    limit: { ty: 'string', required: false, default: 'all' },
    tags: { ty: 'array', required: false, default: null, nullable: true },
    note: { ty: 'string', required: false, default: 'hi' },
  })
})

test('a changed example with a nested credential is not saved as a default', () => {
  assert.deepEqual(
    builderInputSpecs({ settings: { ty: 'object', required: false, default: { host: 'node' } } }, { settings: { password: 'synthetic-private' } }),
    { settings: { ty: 'object', required: true } },
  )
})

test('a removed example drops its default and keeps the input only while a step uses it', () => {
  const plan = { version: 1 as const, steps: [{ id: 'read', tool: 'host::read', dependsOn: [], mapping: { list: ['$input.host'] } }] }
  const existing = {
    host: { ty: 'string' as const, required: false, default: 'old', description: 'Node' },
    unused: { ty: 'integer' as const, required: false, default: 0 },
    never: { ty: 'string' as const, required: true },
  }
  const { host, never } = builderInputSpecs(existing, {}, inheritedInputSchema(plan, {}))
  assert.deepEqual(host, { ty: 'string', required: true, description: 'Node' })
  assert.deepEqual(never, existing.never)
  assert.deepEqual(Object.keys(builderInputSpecs(existing, {}, inheritedInputSchema(plan, {}))), ['host', 'never'])
  assert.deepEqual(Object.keys(builderInputSpecs(existing, {}, inheritedInputSchema({ version: 1, steps: [] }, {}))), ['never'])
})

test('an example is judged on its own when the default it replaces held a credential', () => {
  assert.deepEqual(
    builderInputSpecs({ settings: { ty: 'object', required: false, default: { password: 'synthetic-private' } } }, { settings: { host: 'node' } }),
    { settings: { ty: 'object', required: false, default: { host: 'node' } } },
  )
})

test('a first-run credential leaves an optional input without a default as declared', () => {
  const existing = {
    token: { ty: 'string' as const, required: false },
    settings: { ty: 'object' as const, required: false },
  }
  assert.deepEqual(builderInputSpecs(existing, { token: 'synthetic-private', settings: { password: 'synthetic-private' } }), existing)
  assert.deepEqual(builderInputSpecs(existing, {}), existing)
})

test('a whole number beyond 64 bits is declared as a number', () => {
  const specs = builderInputSpecs({ limit: { ty: 'integer', required: false, default: 5 } }, { limit: 1e30, size: 2 ** 63, small: 2 ** 53 })
  assert.deepEqual([specs.limit.ty, specs.size.ty, specs.small.ty], ['number', 'number', 'integer'])
})

test('an input declared from a tool schema keeps its description on one line', () => {
  const spec = inputSpecFromSchema({ type: 'string', description: '"Node" to read.\n\n  Use a "short name"\n' })
  assert.equal(spec.description, 'Node" to read. Use a "short name')
  assert.match(inputSpecsFrontmatter({ host: spec }).join('\n'), /\n {4}description: Node" to read\. Use a "short name$/)
  assert.deepEqual(inputSpecFromSchema({ type: 'string', description: ' \n' }), { ty: 'string', required: true })
})

test('without a tool schema only an unchanged default that nothing marks as sensitive is kept', () => {
  const plan = { version: 1 as const, steps: [
    { id: 'read', tool: 'host::read', dependsOn: [], mapping: { hosts: ['$input.host'], filter: '$input.filter', password: '$input.phrase', note: '$input.shared' } },
    { id: 'send', tool: 'host::send', dependsOn: [], mapping: { body: '$input.shared' } },
  ] }
  const optional = (value: unknown) => ({ ty: 'json' as const, required: false, default: value })
  const required = { ty: 'json' as const, required: true }
  const existing = { host: optional(null), filter: optional({ a: [1] }), phrase: optional('synthetic-private'), shared: optional('synthetic-private') }
  const loaded = { send: { type: 'object', properties: { body: { type: 'string', writeOnly: true } } } }
  const build = (examples: Record<string, unknown>) => builderInputSpecs(existing, examples, inheritedInputSchema(plan, loaded), inheritedInputSchema(plan, loaded, 'ignore'))
  assert.deepEqual(build({ host: null, filter: { a: [1] }, phrase: 'synthetic-private', shared: 'synthetic-private' }), {
    host: { ...existing.host, nullable: true }, filter: existing.filter, phrase: required, shared: required,
  })
  assert.deepEqual(build({ host: 'new', filter: { a: [2] }, added: 1 }), {
    host: required, filter: required, phrase: required, shared: required, added: { ty: 'integer', required: false, default: 1 },
  })
})

test('an unchanged default is still judged by the descendants of a loaded tool schema', () => {
  const plan = { version: 1 as const, steps: [
    { id: 'read', tool: 'host::read', dependsOn: [], mapping: { options: '$input.settings' } },
    { id: 'send', tool: 'host::send', dependsOn: [], mapping: { config: '$input.settings' } },
  ] }
  const existing = { settings: { ty: 'json' as const, required: false, default: { value: 'synthetic-private' } } }
  const build = (value: { type: string; format?: string }) => {
    const loaded = { send: { type: 'object', properties: { config: { type: 'object', properties: { value } } } } }
    return builderInputSpecs(existing, { settings: { value: 'synthetic-private' } }, inheritedInputSchema(plan, loaded), inheritedInputSchema(plan, loaded, 'ignore'))
  }
  assert.deepEqual(build({ type: 'string', format: 'password' }), { settings: { ty: 'json', required: true } })
  assert.deepEqual(build({ type: 'string' }), existing)
})
