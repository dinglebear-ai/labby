export type EditorLanguage =
  | 'json'
  | 'yaml'
  | 'markdown'
  | 'bash'
  | 'toml'
  | 'dotenv'
  | 'javascript'
  | 'typescript'
  | 'text'

export type EditorDiagnosticSeverity = 'error' | 'warning' | 'info'

export interface EditorDiagnostic {
  from: number
  to: number
  severity: EditorDiagnosticSeverity
  message: string
}

export interface EditorAutocompleteItem {
  label: string
  type?: string
  detail?: string
  apply?: string
}

export type EditorValidator = (path: string, value: string) => EditorDiagnostic[] | Promise<EditorDiagnostic[]>
export type EditorAutocompleteProvider = (path: string, value: string) => EditorAutocompleteItem[] | Promise<EditorAutocompleteItem[]>

export interface EditorDocumentConfig {
  language: EditorLanguage
  validate?: EditorValidator
  autocomplete?: EditorAutocompleteProvider
}
