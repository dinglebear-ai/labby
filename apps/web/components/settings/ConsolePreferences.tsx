'use client'


export type ConsoleTheme = 'dark' | 'light' | 'system'
const CONSOLE_THEMES: ReadonlyArray<[ConsoleTheme, string]> = [['dark', 'Dark'], ['light', 'Light'], ['system', 'System']]

export function isConsoleTheme(value: unknown): value is ConsoleTheme {
  return value === 'dark' || value === 'light' || value === 'system'
}

export function ConsoleThemeControl({ theme, onTheme }: { theme?: ConsoleTheme; onTheme: (theme: ConsoleTheme) => void }) {
  return <div role="group" aria-label="Console theme" className="orbit-chips">
    {CONSOLE_THEMES.map(([value, label]) =>
      <button key={value} type="button" aria-pressed={theme === value} onClick={() => onTheme(value)} className="orbit-filter-chip focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">{label}</button>
    )}
  </div>
}
