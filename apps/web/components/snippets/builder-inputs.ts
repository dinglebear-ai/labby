import type { SnippetInputSpec, SnippetInputType } from '@/lib/types/snippets'
import type { ParameterSchema } from './tool-parameter-model'
import { containsSensitiveValue } from './execution-preview-model'
export function inputSpecFromSchema(schema: ParameterSchema): SnippetInputSpec {
  const supported = [
    'string',
    'integer',
    'number',
    'boolean',
    'object',
    'array',
  ]
  const ty =
    typeof schema.type === 'string' && supported.includes(schema.type)
      ? (schema.type as SnippetInputType)
      : 'json'
  // Frontmatter holds a description on one line and strips quotes at its ends.
  const description =
    typeof schema.description === 'string'
      ? schema.description.replace(/\s+/g, ' ').replace(/^[\s"]+|[\s"]+$/g, '')
      : ''
  return {
    ty,
    required: true,
    ...(description ? { description } : {}),
  }
}
function exampleType(value: unknown): SnippetInputType {
  if (typeof value === 'boolean' || typeof value === 'string')
    return typeof value as SnippetInputType
  if (typeof value === 'number')
    // The server reads integers as 64-bit.
    return Number.isInteger(value) && Math.abs(value) < 2 ** 63
      ? 'integer'
      : 'number'
  return 'json'
}

function acceptsExample(ty: SnippetInputType, value: unknown): boolean {
  if (value === null || ty === 'json') return true
  if (ty === 'array') return Array.isArray(value)
  if (ty === 'object') return typeof value === 'object' && !Array.isArray(value)
  return exampleType(value) === ty || (ty === 'number' && typeof value === 'number')
}

function withoutDefault(spec: SnippetInputSpec): SnippetInputSpec {
  const { default: omittedDefault, ...metadata } = spec
  void omittedDefault
  return { ...metadata, required: true }
}

/**
 * The inputs a built draft declares. A default always comes from the current
 * examples. `mappedInputs` is the plan's `inheritedInputSchema`: it lists every
 * input a step uses, so an input whose default was removed is still declared
 * (as required) while a step needs it, and is dropped otherwise.
 * `loadedInputs` is the same schema with missing tool schemas ignored: an
 * unchanged default stays unless what is known marks it as sensitive.
 */
export function builderInputSpecs(
  existing: Record<string, SnippetInputSpec>,
  examples: Record<string, unknown>,
  mappedInputs?: ParameterSchema,
  loadedInputs = mappedInputs,
): Record<string, SnippetInputSpec> {
  const has = (record: object, name: string) =>
    Object.prototype.hasOwnProperty.call(record, name)
  const sensitive = (name: string, value: unknown, inputs = mappedInputs) =>
    containsSensitiveValue(value, inputs?.properties?.[name], name)

  const kept = Object.entries(existing).flatMap(([name, spec]): [string, SnippetInputSpec][] => {
    if (!has(examples, name)) {
      // Without a default there was no example to remove.
      if (spec.default === undefined) return [[name, spec]]
      return !mappedInputs || has(mappedInputs.properties ?? {}, name)
        ? [[name, withoutDefault(spec)]]
        : []
    }
    const value = examples[name]
    const unchanged = JSON.stringify(value) === JSON.stringify(spec.default)
    if (sensitive(name, value, unchanged ? loadedInputs : mappedInputs))
      return [[name, spec.default === undefined ? spec : withoutDefault(spec)]]
    // A required input keeps its example for the first run only.
    if (spec.required && spec.default === undefined) return [[name, spec]]
    return [[name, {
      ...spec,
      ty: acceptsExample(spec.ty, value) ? spec.ty : exampleType(value),
      default: value,
      ...(value === null ? { nullable: true } : {}),
    }]]
  })
  const added = Object.entries(examples)
    .filter(([name]) => !has(existing, name))
    .map(([name, value]): [string, SnippetInputSpec] => [name, {
      ty: exampleType(value),
      ...(sensitive(name, value)
        ? { required: true }
        : { default: value, required: false }),
      ...(value === null ? { nullable: true } : {}),
    }])
  return Object.fromEntries([...kept, ...added])
}
export function inputSpecsFrontmatter(
  specs: Record<string, SnippetInputSpec>,
): string[] {
  return Object.entries(specs).flatMap(([name, spec]) => {
    if (!/^[A-Za-z0-9_-]{1,128}$/.test(name))
      throw new Error(`This input name can't be used: ${name}`)
    if (
      spec.description &&
      (/[\r\n]/.test(spec.description) ||
        spec.description.startsWith('"') ||
        spec.description.endsWith('"'))
    )
      throw new Error(
        `Input ${name} description must fit on one line without boundary quotes.`,
      )
    return [
      `  ${name}:`,
      `    type: ${spec.ty}`,
      ...(spec.required !== undefined
        ? [`    required: ${spec.required}`]
        : []),
      ...(spec.nullable !== undefined
        ? [`    nullable: ${spec.nullable}`]
        : []),
      ...(Object.prototype.hasOwnProperty.call(spec, 'default')
        ? [`    default: ${JSON.stringify(spec.default)}`]
        : []),
      ...(spec.description ? [`    description: ${spec.description}`] : []),
    ]
  })
}
