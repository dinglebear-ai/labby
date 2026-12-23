'use client'

import * as React from 'react'
import { Bot, FileCode2, Layers, PencilLine, Sparkles } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { ArtifactComposer } from '@/components/library/artifact-composer'
import { OrbitBadge, OrbitPageHead, OrbitToolbar, type OrbitTone } from '@/components/orbit/orbit-page'
import { CatalogTile, CatalogTiles } from './catalog-tile'

type CreateChoice = {
  id: string
  icon: React.ReactNode
  tone: OrbitTone
  title: string
  badge: string
  description: string
  foot: string
  /** The composer below, or the page that owns this kind of thing. */
  href: string
}

/** The prototype's Create cards, each wired to the place that really makes it. */
export const CREATE_CHOICES: readonly CreateChoice[] = [
  { id: 'skill', icon: <Sparkles />, tone: 'pink', title: 'Skill', badge: 'Composer', description: 'Frontmatter, markdown and validation as you type. The composer also writes agents, commands, hooks, MCP and prompts.', foot: 'Opens the composer below', href: '#create-composer' },
  { id: 'snippet', icon: <FileCode2 />, tone: 'accent', title: 'Snippet', badge: 'Workflow builder', description: 'Chain tool calls with parameter forms, or save a Code Mode run.', foot: 'Opens Snippets', href: '/snippets/' },
  { id: 'loadout', icon: <Layers />, tone: 'accent', title: 'Loadout', badge: 'Pick tools', description: 'Choose the tools a caller gets, from every server at once.', foot: 'Opens Loadouts', href: '/loadouts/' },
  { id: 'agent', icon: <Bot />, tone: 'pink', title: 'Agent', badge: 'Definition', description: 'Instructions, model and loadout for an agent you can run or schedule.', foot: 'Opens Agents', href: '/agents/' },
]

export function matchCreateChoices(query: string): readonly CreateChoice[] {
  const needle = query.trim().toLowerCase()
  if (!needle) return CREATE_CHOICES
  return CREATE_CHOICES.filter(choice => `${choice.title} ${choice.badge} ${choice.description}`.toLowerCase().includes(needle))
}

/** Catalog · Create: the prototype's cards page, with the real composer under it. */
export function CatalogCreatePage() {
  const [filter, setFilter] = React.useState('')
  const choices = matchCreateChoices(filter)
  return (
    <>
      <AppHeader icon={<PencilLine className="size-[18px] text-aurora-accent-pink" />} breadcrumbs={[{ label: 'Create' }]} />
      <ArtifactComposer
        renderHead={head => (
          <>
            <OrbitPageHead
              eyebrow="Catalog"
              title="Create"
              sub="Author something new. Drafts validate as you type and save to your library."
            />
            <OrbitToolbar search={filter} onSearch={setFilter} placeholder="What do you want to make?" />
            {choices.length ? (
              <CatalogTiles label="Creation workspace">
                {choices.map(choice => (
                  <CatalogTile
                    key={choice.id}
                    icon={choice.icon}
                    tone={choice.tone}
                    title={choice.title}
                    badge={{ tone: 'neutral', label: choice.badge }}
                    description={choice.description}
                    foot={[choice.foot]}
                    href={choice.href}
                  />
                ))}
              </CatalogTiles>
            ) : <div className="orbit-empty">Nothing matches. Clear the filter to see everything.</div>}
            <div className="orbit-card-head" style={{ padding: '6px 0 0' }} data-create-composer-head>
              <span className="flex min-w-0 items-center gap-3">
                <h2 className="orbit-card-title">{`${head.kind} · ${head.sourceFormat} source`}</h2>
                <OrbitBadge tone={head.badge.tone}>{head.badge.label}</OrbitBadge>
              </span>
              <span className="orbit-page-actions">{head.actions}</span>
            </div>
          </>
        )}
      />
    </>
  )
}
