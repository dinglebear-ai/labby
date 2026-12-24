/** `.env` variable prefixes and the service each belongs to, for detecting a service in pasted env text. */
export const SERVICE_ENV_PREFIXES: Record<string, string> = {
  APPRISE: 'apprise',
  ARCANE: 'arcane',
  BYTESTASH: 'bytestash',
  GOTIFY: 'gotify',
  LINKDING: 'linkding',
  MEMOS: 'memos',
  OPENAI: 'openai',
  QDRANT: 'qdrant',
  TAILSCALE: 'tailscale',
  TEI: 'tei',
  UNIFI: 'unifi',
  UNRAID: 'unraid',
}
