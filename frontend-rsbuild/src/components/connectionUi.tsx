import { Show, createMemo } from 'solid-js'
import { iconForDomain, mainDomain } from './siteIcons'

const LETTER_PALETTES: ReadonlyArray<{ background: string; color: string; border: string }> = [
  { background: '#eff6ff', color: '#1d4ed8', border: '#bfdbfe' },
  { background: '#eef2ff', color: '#4338ca', border: '#c7d2fe' },
  { background: '#f5f3ff', color: '#6d28d9', border: '#ddd6fe' },
  { background: '#ecfdf3', color: '#15803d', border: '#bbf7d0' },
  { background: '#f0fdfa', color: '#0f766e', border: '#99f6e4' },
  { background: '#f0f9ff', color: '#0369a1', border: '#bae6fd' },
  { background: '#fff7ed', color: '#c2410c', border: '#fed7aa' },
  { background: '#fff1f2', color: '#be123c', border: '#fecdd3' },
]

function hashDomainPalette(domain: string) {
  const key = mainDomain(domain) || domain
  let hash = 0
  for (let i = 0; i < key.length; i++) {
    hash = ((hash << 5) - hash + key.charCodeAt(i)) | 0
  }
  return LETTER_PALETTES[Math.abs(hash) % LETTER_PALETTES.length]
}

export function AnimatedValue(props: { value: string | number; class?: string }) {
  return <span class={['value-anim', 'num', props.class]}>{props.value}</span>
}

export function SiteMark(props: { domain: string }) {
  const icon = createMemo(() => iconForDomain(props.domain))
  const isLetter = () => 'letter' in icon()
  const letterStyle = createMemo(() => {
    const palette = hashDomainPalette(props.domain)
    return {
      background: palette.background,
      color: palette.color,
      'border-color': palette.border,
    }
  })

  return (
    <div
      class={['site-icon', { letter: isLetter() }]}
      style={!isLetter()
        ? {
          background: (icon() as { background: string }).background,
          color: (icon() as { color: string }).color,
        }
        : letterStyle()}
      data-site={icon().id}
      title={icon().label}
      aria-hidden="true"
    >
      <Show
        when={!isLetter()}
        fallback={<span>{(icon() as { letter: string }).letter}</span>}
      >
        <svg viewBox={(icon() as { viewBox?: string }).viewBox || '0 0 24 24'} width="17" height="17">
          <path fill="currentColor" d={(icon() as { path: string }).path} />
        </svg>
      </Show>
    </div>
  )
}
