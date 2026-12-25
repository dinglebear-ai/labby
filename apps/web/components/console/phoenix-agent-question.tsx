import { useId, useState, type FormEvent, type ReactNode } from 'react'
import { ExternalLink } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { RadioGroup, RadioGroupItem } from '@/components/ui/radio-group'
import { Textarea } from '@/components/ui/textarea'
import { PhoenixAskedBy } from './phoenix-approval-card'
import type { PhoenixAnswer, PhoenixAnswers, PhoenixLink, PhoenixPendingInput, PhoenixQuestion } from '@/lib/api/phoenix-agent-host-projection'

/** What is chosen and typed for one question so far. */
type Draft = { picked: string[]; typed: string }

const YES_OR_NO = [{ id: 'true', label: 'Yes' }, { id: 'false', label: 'No' }]

/** The browser checks these formats itself; any other is left to the agent. */
const INPUT_TYPES: Record<string, string> = { email: 'email', uri: 'url', date: 'date' }

const optionsOf = (question: PhoenixQuestion): NonNullable<PhoenixQuestion['options']> => question.kind === 'boolean' ? YES_OR_NO : question.options ?? []

function draftOf(question: PhoenixQuestion, answer?: PhoenixAnswer): Draft {
  const skipped = answer?.state === 'skipped'
  const value = skipped ? undefined : answer?.value.value ?? question.defaultValue
  const options = optionsOf(question)
  if (options.length) {
    const values = value === undefined ? [] : [value].flat().map(String)
    const freeform = skipped ? answer.freeformValues : answer && 'freeformValues' in answer.value ? answer.value.freeformValues : undefined
    return { picked: values.filter((id) => options.some((option) => option.id === id)), typed: freeform?.join(', ') ?? '' }
  }
  // A date field shows nothing for text that is no date, so it starts empty.
  const shown = question.format !== 'date' || /^\d{4}-\d{2}-\d{2}$/.test(String(value))
  return { picked: [], typed: value === undefined || !shown ? '' : String(value) }
}

function answerOf(question: PhoenixQuestion, { picked, typed }: Draft): PhoenixAnswer {
  const text = typed.trim()
  const freeform = text ? { freeformValues: [text] } : {}
  const submit = (value: Exclude<PhoenixAnswer, { state: 'skipped' }>['value']): PhoenixAnswer => ({ state: 'submitted', value })
  switch (question.kind) {
    case 'multi-select':
      // Choosing none is an answer where one is required.
      return picked.length || question.required ? submit({ kind: 'selected-many', value: picked, ...freeform }) : { state: 'skipped', ...freeform }
    case 'single-select':
      return picked.length ? submit({ kind: 'selected', value: picked[0], ...freeform }) : { state: 'skipped', ...freeform }
    case 'boolean':
      return picked.length ? submit({ kind: 'boolean', value: picked[0] === 'true' }) : { state: 'skipped' }
    case 'number':
    case 'integer':
      return text ? submit({ kind: 'number', value: Number(text) }) : { state: 'skipped' }
    default:
      return text ? submit({ kind: 'text', value: typed }) : { state: 'skipped' }
  }
}

function howMany({ min, max }: PhoenixQuestion): string {
  if (min && max) return min === max ? `Choose ${min}.` : `Choose ${min} to ${max}.`
  return min ? `Choose at least ${min}.` : max ? `Choose at most ${max}.` : 'Choose any that apply.'
}

/** One question, with its choices or a field to type in. */
function Question({ question, draft, onChange }: { question: PhoenixQuestion; draft: Draft; onChange: (draft: Draft) => void }) {
  const id = useId()
  const { kind, required } = question
  const many = kind === 'multi-select'
  const options = optionsOf(question)
  const label = <>
    {question.title && question.title !== question.message && <span className="phoenix-meta block">{question.title}</span>}
    {question.message}
  </>
  if (!many && kind !== 'boolean' && kind !== 'single-select') {
    const field = { id, value: draft.typed, required, className: 'mt-2', onChange: (event: { target: { value: string } }) => onChange({ ...draft, typed: event.target.value }) }
    const type = kind === 'text' ? INPUT_TYPES[question.format ?? ''] : 'number'
    return <div className="mt-1">
      <label htmlFor={id} className="text-sm font-medium break-words">{label}</label>
      {type === 'number' ? <Input {...field} type="number" step="any" min={question.min} max={question.max}/>
        : type ? <Input {...field} type={type}/> : <Textarea {...field}/>}
    </div>
  }
  const row = (option: NonNullable<PhoenixQuestion['options']>[number], control: ReactNode) =>
    <label key={option.id} className="phoenix-choice-row" data-state={draft.picked.includes(option.id) ? 'on' : 'off'}>
      {control}
      <span><strong>{option.label}{option.recommended && ' (recommended)'}</strong>{option.description && <small>{option.description}</small>}</span>
    </label>
  return <div role="group" aria-labelledby={id} className="mt-1">
    <div id={id} className="text-sm font-medium break-words">{label}{many && <span className="phoenix-meta block">{howMany(question)}</span>}</div>
    {many
      ? <div className="mt-2">{options.map((option) => row(option, <Checkbox checked={draft.picked.includes(option.id)} onCheckedChange={(on) => onChange({ ...draft, picked: options.map((each) => each.id).filter((each) => each === option.id ? on === true : draft.picked.includes(each)) })}/>))}</div>
      // Typing an answer takes the choice away. Choosing after that sends both, as some agents take a note with a choice.
      : <RadioGroup name={id} aria-labelledby={id} required={required && !draft.typed.trim()} value={draft.picked[0] ?? null} onValueChange={(picked) => onChange({ ...draft, picked: [picked] })} className="mt-2 gap-0">{options.map((option) => row(option, <RadioGroupItem value={option.id} onClick={() => { if (!required && draft.picked.includes(option.id)) onChange({ ...draft, picked: [] }) }}/>))}</RadioGroup>}
    {question.allowFreeformInput && <Input aria-label={many ? 'Add your own answer' : 'Your own answer'} placeholder={many ? 'Add your own answer' : 'Or type your own answer'} className="mt-2" value={draft.typed} onChange={(event) => onChange({ picked: many || !event.target.value.trim() ? draft.picked : [], typed: event.target.value })}/>}
  </div>
}

/** The agent's questions as a form. The browser checks what is required; the agent host checks the rest and asks again. Escape does not close the panel here, as that drops what was typed. */
function QuestionForm({ request, problem, onAnswer }: QuestionProps) {
  const questions = request.questions ?? []
  const [drafts, setDrafts] = useState(() => questions.map((question) => draftOf(question, request.answers?.[question.id])))
  const submit = (event: FormEvent) => {
    event.preventDefault()
    onAnswer('accept', Object.fromEntries(questions.map((question, index) => [question.id, answerOf(question, drafts[index])])))
  }
  return <form aria-label="Agent question" data-phoenix-approval="question" data-phoenix-question className="phoenix-approval" onSubmit={submit} onKeyDown={(event) => { if (event.key === 'Escape') event.preventDefault() }}>
    <span className="phoenix-eyebrow">QUESTION</span>
    <PhoenixAskedBy asker={request.asker}/>
    {request.message && <span className="text-sm font-medium break-words">{request.message}</span>}
    {questions.map((question, index) => <Question key={question.id} question={question} draft={drafts[index]} onChange={(draft) => setDrafts((all) => all.map((each, at) => at === index ? draft : each))}/>)}
    <Problem text={problem}/>
    <div className="flex flex-wrap gap-1.5">
      <Button type="submit" size="sm">{questions.length ? 'Answer' : 'Accept'}</Button>
      <Button type="button" size="sm" variant="outline" onClick={() => onAnswer('decline')}>Decline</Button>
    </div>
  </form>
}

type QuestionProps = {
  request: PhoenixPendingInput
  /** Why the last answer was not taken. */
  problem?: string
  onAnswer: (response: 'accept' | 'decline', answers?: PhoenixAnswers) => void
}

const Problem = ({ text }: { text?: string }) => text ? <p role="alert" className="text-xs text-aurora-status-error break-words">{text}</p> : null

/** The whole address, with the site that it goes to standing out. */
function Address({ link }: { link: PhoenixLink }) {
  if (!link.host) return <span className="phoenix-meta break-all">{link.url}</span>
  const start = link.url.indexOf('//') + 2
  return <span className="phoenix-meta break-all">{link.url.slice(0, start)}<strong className="text-aurora-text-primary">{link.host}</strong>{link.url.slice(start + link.host.length)}</span>
}

/** A question the agent waits on, or a link it asks the operator to open. */
export function PhoenixAgentQuestion({ request, problem, onAnswer }: QuestionProps) {
  const { link, message } = request
  if (!link) return <QuestionForm request={request} problem={problem} onAnswer={onAnswer}/>
  return <section aria-label="Link from the agent" data-phoenix-approval="link" data-phoenix-question className="phoenix-approval">
    <span className="phoenix-eyebrow">LINK TO OPEN</span>
    <PhoenixAskedBy asker={request.asker}/>
    <span className="text-sm font-medium break-words">{message}</span>
    <Address link={link}/>
    {link.warning && <span className="text-xs text-aurora-warn">{link.warning}</span>}
    <span className="phoenix-meta">{link.host ? 'The agent waits until you say that you opened it.' : 'The agent waits until you decline it or stop the turn.'}</span>
    <Problem text={problem}/>
    <div className="flex flex-wrap gap-1.5">
      {link.host && <>
        <Button asChild size="sm" data-visible-label><a href={link.url} target="_blank" rel="noopener noreferrer" aria-label={`Open ${link.host} in a new tab`}><ExternalLink aria-hidden="true" size={13}/>Open link</a></Button>
        <Button type="button" size="sm" variant="outline" onClick={() => onAnswer('accept')}>I opened it</Button>
      </>}
      <Button type="button" size="sm" variant="outline" onClick={() => onAnswer('decline')}>Decline</Button>
    </div>
  </section>
}
