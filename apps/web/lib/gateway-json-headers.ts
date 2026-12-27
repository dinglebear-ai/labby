import { validateBearerTokenEnvName } from './gateway-env'

/** A bearer token as the server form takes it: the token itself, or the variable that holds it. */
export interface JsonBearer {
  source: 'paste' | 'env'
  value: string
}

export interface JsonHeaders {
  bearer: JsonBearer | null
  /** The Authorization value `bearer` was read from. */
  authorization: string | null
  /** Names of the headers that the server form has no field for. */
  unsupported: string[]
}

function parseBearer(value: unknown): JsonBearer | null {
  const token = typeof value === 'string' ? /^\s*Bearer\s+(\S+)\s*$/i.exec(value)?.[1] : undefined
  if (!token) return null
  const variable = /^\$\{(?:env:)?([^}]*)\}$/.exec(token)?.[1]
  if (variable) return validateBearerTokenEnvName(variable) === null ? { source: 'env', value: variable } : null
  // A placeholder that only the client the JSON came from can fill in.
  return token.includes('${') ? null : { source: 'paste', value: token }
}

const namesOf = (value: unknown, key: string): string[] => {
  if (value === undefined || value === null) return []
  return typeof value === 'object' && !Array.isArray(value) ? Object.keys(value) : [key]
}

/** Splits the headers of a pasted server entry into what the server form can hold and what it cannot. */
export function readJsonHeaders(config: Record<string, unknown>): JsonHeaders {
  const result: JsonHeaders = { bearer: null, authorization: null, unsupported: [] }
  for (const name of namesOf(config.headers, 'headers')) {
    const value = (config.headers as Record<string, unknown>)[name]
    // A stdio server is started with variables and sends no headers.
    const bearer = typeof config.url === 'string' && !result.bearer && name.trim().toLowerCase() === 'authorization' ? parseBearer(value) : null
    if (bearer) Object.assign(result, { bearer, authorization: value })
    else result.unsupported.push(name)
  }
  result.unsupported.push(...namesOf(config.headers_env, 'headers_env'))
  return result
}
