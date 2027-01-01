import { useMemo } from 'react'
import { Button } from '@/components/ui/button'
import type { PhoenixApprovalOption, PhoenixAsker, PhoenixPendingApproval } from '@/lib/api/phoenix-agent-host-projection'

type Field = { label: string; value: string }

/** More than these are easier to read, and to draw, as the one text that was sent. */
const MAX_FIELDS = 200
const MAX_DEPTH = 5

/** What fits in the box on a 320 px wide screen. The space around a field takes half a row. */
const ROWS = 17
const FIELD_ROWS = 0.5
const ROW_CHARACTERS = 30

/** Control, format and unassigned characters, unusual spaces, and others that draw nothing. Line breaks, tabs and plain spaces stay as they are. */
const HIDDEN = /(?![ \n\t])[\p{C}\p{Z}\p{Default_Ignorable_Code_Point}\u2800]/gu

/** An agent's text with what could hide or reorder a part of it written as its code. */
export const visible = (text: string) => text.replace(HIDDEN, (mark) => `[U+${mark.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}]`)

/** The rows a text can take on a narrow screen. Letters outside Latin count as wide ones, such as Chinese. */
const rowsOf = (text: string) => text.split('\n').reduce((rows, line) => rows + Math.max(1, Math.ceil((line.length + (line.match(/\t/g)?.length ?? 0) * 7 + (line.match(/[^\0-\u02ff]/g)?.length ?? 0)) / ROW_CHARACTERS)), 0)

/** Input by field, with its texts as they are. Input that reads differently once parsed, such as a repeated key or a very large number, stays the text that was sent. */
function fieldsOf(input: string): Field[] {
  const whole = [{ label: 'input', value: input }]
  const fields: Field[] = []
  const add = (value: unknown, path: string[]) => {
    if (fields.length > MAX_FIELDS) return
    const entries = value && typeof value === 'object' ? Object.entries(value) : []
    const nested = !Array.isArray(value) || value.some((each) => each && typeof each === 'object')
    if (entries.length && nested && path.length < MAX_DEPTH) for (const [key, each] of entries) add(each, [...path, key])
    else fields.push({ label: path.join('.') || 'input', value: typeof value === 'string' && value.trim() ? value : JSON.stringify(value) })
  }
  try {
    const parsed: unknown = JSON.parse(input)
    if (!parsed || typeof parsed !== 'object' || JSON.stringify(parsed) !== input) return whole
    add(parsed, [])
  } catch {
    // It is not JSON, or it is nested too deep to take apart.
    return whole
  }
  return fields.length > MAX_FIELDS ? whole : fields
}

/** The fields as they show, and what to say of them. */
function read(sent: Array<string | undefined>) {
  const fields = sent.flatMap((each) => each ? fieldsOf(each) : [])
  const shown = fields.map(({ label, value }) => ({ label: visible(label), value: visible(value) }))
  return {
    shown,
    hidden: shown.some(({ label, value }, index) => label !== fields[index].label || value !== fields[index].value),
    characters: fields.reduce((sum, { value }) => sum + value.length, 0),
    rows: shown.reduce((sum, { label, value }) => sum + FIELD_ROWS + rowsOf(label) + rowsOf(value), 0),
  }
}

/** Which other chat of the session asks. Its name is an agent's text too. */
export function PhoenixAskedBy({ asker }: { asker?: PhoenixAsker }) {
  if (!asker) return null
  const name = asker.name && <strong className="text-aurora-text-primary">{visible(asker.name)}</strong>
  return <span data-phoenix-asker className="phoenix-meta wrap-anywhere">
    {asker.subagent ? name ? <>Asked by the subagent {name}</> : 'Asked by a subagent' : name ? <>Asked in the chat {name}</> : 'Asked by another chat of this session'}
  </span>
}

/** A tool call that waits for the operator, or its result, with everything it was given and gave back. All of it is the agent's text, so none of it is read as markup. */
export function PhoenixApprovalCard({ approval, onAnswer }: { approval: PhoenixPendingApproval; onAnswer: (option: PhoenixApprovalOption) => void }) {
  const { asker, title, detail, result, input, edits, options } = approval
  const { shown, hidden, characters, rows } = useMemo(() => read([result, input, edits]), [result, input, edits])
  const marked = hidden || [title, detail ?? '', asker?.name ?? '', ...options.map((option) => option.label)].some((text) => visible(text) !== text)
  return <section aria-label="Approval request" data-phoenix-approval="pending" className="phoenix-approval">
    <span className="phoenix-eyebrow">APPROVAL NEEDED</span>
    <PhoenixAskedBy asker={asker}/>
    <span className="phoenix-approval-action whitespace-pre-wrap">{visible(title)}</span>
    {detail && detail !== title ? <span className="phoenix-meta whitespace-pre-wrap wrap-anywhere">{visible(detail)}</span> : null}
    {result !== undefined && <span className="phoenix-meta">The tool already ran. Approve to give the agent this result, or deny to keep it back.</span>}
    {shown.length > 0
      ? <div role="group" aria-label={result === undefined ? 'Input of this call' : 'Result and input of this call'} tabIndex={0} className="aurora-scrollbar flex max-h-72 flex-col gap-2 overflow-y-auto rounded-lg border border-aurora-border-default bg-aurora-control-surface p-2.5 focus-visible:outline-2 focus-visible:outline-aurora-accent-primary">
        {shown.map(({ label, value }, index) => <div key={index} className="shrink-0">
          <div className="phoenix-meta whitespace-pre-wrap wrap-anywhere">{label}</div>
          <pre dir="ltr" className="m-0 font-mono text-xs whitespace-pre-wrap wrap-anywhere text-aurora-text-primary">{value}</pre>
        </div>)}
      </div>
      : <span className="text-xs text-aurora-warn">No input came with this call, so Phoenix cannot show what it does.</span>}
    {rows > ROWS && <span className="phoenix-meta">Scroll to read all {characters.toLocaleString()} characters.</span>}
    {marked && <span className="text-xs text-aurora-warn">Hidden characters are shown by their code, such as [U+202E].</span>}
    {!options.some((option) => option.kind === 'approve') && <span className="text-xs text-aurora-warn">This request came with no answer that approves it, so it can only be denied.</span>}
    <div className="flex flex-wrap gap-1.5">{options.map((option) => <Button key={option.id === undefined ? `plain ${option.kind}` : `option ${option.id}`} type="button" size="sm" variant={option.kind === 'approve' ? 'default' : 'outline'} onClick={() => onAnswer(option)}>{visible(option.label)}</Button>)}</div>
  </section>
}
