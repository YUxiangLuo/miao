import { Show, createMemo } from 'solid-js'
import { iconForDomain, mainDomain } from './siteIcons'

// Status-free cold categorical & neutral anchor tokens only (never borrow red/amber/green/primary)
const LETTER_PALETTES: ReadonlyArray<{ background: string; color: string; border: string }> = [
  { background: 'var(--color-indigo-soft)', color: 'var(--color-indigo)', border: 'var(--color-indigo-border)' },
  { background: 'var(--color-violet-soft)', color: 'var(--color-violet)', border: 'var(--color-violet-border)' },
  { background: 'var(--color-sky-soft)', color: 'var(--color-sky)', border: 'var(--color-sky-border)' },
  { background: 'var(--color-teal-soft)', color: 'var(--color-teal)', border: 'var(--color-teal-border)' },
  { background: 'var(--color-anchor-soft)', color: 'var(--color-anchor)', border: 'var(--color-anchor-border)' },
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
