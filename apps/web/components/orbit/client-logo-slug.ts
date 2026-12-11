/**
 * Which @lobehub/icons-static-svg icon an MCP client's reported name maps to.
 * Order matters: "Claude Code" must match before "Claude". A client with no
 * known brand returns undefined and keeps its coloured orb.
 */
const RULES: ReadonlyArray<readonly [RegExp, string]> = [
  [/claude[\s_-]*code/i, 'claudecode-color'],
  [/claude/i, 'claude-color'],
  [/codex/i, 'codex-color'],
  [/antigravity/i, 'antigravity-color'],
  [/gemini/i, 'geminicli-color'],
  [/opencode/i, 'opencode'],
  [/cursor/i, 'cursor'],
  [/windsurf/i, 'windsurf'],
  [/\bcline\b/i, 'cline'],
  [/goose/i, 'goose'],
  [/copilot/i, 'copilot-color'],
  [/kiro/i, 'kiro-color'],
  [/\broo\b|roo[\s-]*code/i, 'roocode'],
  [/trae/i, 'trae-color'],
  [/qwen/i, 'qwen-color'],
]

export type ClientLogoSlug = (typeof RULES)[number][1]

export function clientLogoSlug(name: string): ClientLogoSlug | undefined {
  return RULES.find(([pattern]) => pattern.test(name))?.[1]
}
