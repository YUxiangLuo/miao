import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from '@rstest/core'

const STYLES_DIR = resolve(process.cwd(), 'src/styles')
const CSS_FILES = ['theme.css', 'shell.css', 'components.css', 'views.css'] as const

function parseRootTokens(css: string): Record<string, string> {
  const rootMatch = /:root\s*\{([\s\S]*?)\n\}/.exec(css)
  if (!rootMatch) throw new Error('Missing :root block in theme.css')
  const map: Record<string, string> = {}
  const propRe = /--([a-z0-9-]+)\s*:\s*([^;]+);/gi
  let match: RegExpExecArray | null
  while ((match = propRe.exec(rootMatch[1])) !== null) {
    map[`--${match[1]}`] = match[2].trim()
  }
  return map
}

function hexToRgb(hex: string): [number, number, number] {
  const clean = hex.replace(/^#/, '').trim()
  const full = clean.length === 3
    ? clean.split('').map((c) => c + c).join('')
    : clean
  if (!/^[0-9a-f]{6}$/i.test(full)) {
    throw new Error(`Expected 6-digit hex color, got "${hex}"`)
  }
  return [
    Number.parseInt(full.slice(0, 2), 16),
    Number.parseInt(full.slice(2, 4), 16),
    Number.parseInt(full.slice(4, 6), 16),
  ]
}

function relativeLuminance([r, g, b]: [number, number, number]): number {
  const channel = (v: number) => {
    const s = v / 255
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
  }
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

function contrastRatio(fgHex: string, bgHex: string): number {
  const l1 = relativeLuminance(hexToRgb(fgHex))
  const l2 = relativeLuminance(hexToRgb(bgHex))
  const lighter = Math.max(l1, l2)
  const darker = Math.min(l1, l2)
  return (lighter + 0.05) / (darker + 0.05)
}

function hexToHueDegrees(hex: string): number {
  const [r8, g8, b8] = hexToRgb(hex)
  const r = r8 / 255
  const g = g8 / 255
  const b = b8 / 255
  const max = Math.max(r, g, b)
  const min = Math.min(r, g, b)
  const delta = max - min
  if (delta === 0) return 0
  let h = 0
  if (max === r) h = ((g - b) / delta) % 6
  else if (max === g) h = (b - r) / delta + 2
  else h = (r - g) / delta + 4
  const deg = h * 60
  return deg < 0 ? deg + 360 : deg
}

function hueDistance(a: number, b: number): number {
  const diff = Math.abs(a - b) % 360
  return diff > 180 ? 360 - diff : diff
}

function extractCssRuleBlocks(css: string): Array<{ selector: string; body: string }> {
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '')
  const blocks: Array<{ selector: string; body: string }> = []
  const ruleRe = /([^{}@]+)\{([^{}]*)\}/g
  let match: RegExpExecArray | null
  while ((match = ruleRe.exec(stripped)) !== null) {
    const selector = match[1].trim()
    const body = match[2].trim()
    if (selector && body) {
      blocks.push({ selector, body })
    }
  }
  return blocks
}

describe('Harbor Industrial Light Design System Contracts', () => {
  const themeCss = readFileSync(resolve(STYLES_DIR, 'theme.css'), 'utf8')
  const tokens = parseRootTokens(themeCss)

  it('eliminates all dark-mode blocks and enforces single Industrial Light color-scheme', () => {
    expect(themeCss).toContain('color-scheme: light;')
    for (const file of CSS_FILES) {
      const content = readFileSync(resolve(STYLES_DIR, file), 'utf8')
      expect(content).not.toMatch(/\[data-theme\s*=\s*["']dark["']\]/i)
      expect(content).not.toMatch(/prefers-color-scheme\s*:\s*dark/i)
    }
  })

  it('satisfies WCAG 2.1 AA (>= 4.5:1) text contrast across all light surfaces and soft semantic badges', () => {
    const lightSurfaces = [
      '--color-canvas',
      '--color-surface',
      '--color-surface-subtle',
      '--color-surface-hover',
      '--color-surface-active',
    ] as const

    const textTokens = [
      '--color-foreground',
      '--color-muted-foreground',
      '--color-subtle-foreground',
    ] as const

    for (const surfaceKey of lightSurfaces) {
      const bg = tokens[surfaceKey]
      for (const textKey of textTokens) {
        const fg = tokens[textKey]
        const ratio = contrastRatio(fg, bg)
        expect(ratio).toBeGreaterThanOrEqual(4.5)
      }
    }

    // Semantic, anchor, meta & cold-categorical foregrounds on surfaces and matching soft tints
    const semanticPairs: ReadonlyArray<[string, string]> = [
      ['--color-primary', '--color-surface'],
      ['--color-primary', '--color-canvas'],
      ['--color-primary', '--color-primary-soft'],
      ['--color-primary-foreground', '--color-primary'],
      ['--color-success', '--color-surface'],
      ['--color-success', '--color-success-soft'],
      ['--color-warning', '--color-surface'],
      ['--color-warning', '--color-warning-soft'],
      ['--color-destructive', '--color-surface'],
      ['--color-destructive', '--color-destructive-soft'],
      ['--color-destructive-foreground', '--color-destructive'],
      ['--color-anchor', '--color-surface'],
      ['--color-anchor', '--color-anchor-soft'],
      ['--color-meta-foreground', '--color-meta-bg'],
      ['--color-meta-foreground', '--color-surface'],
      ['--color-meta-foreground', '--color-surface-subtle'],
      ['--color-indigo', '--color-surface'],
      ['--color-indigo', '--color-indigo-soft'],
      ['--color-violet', '--color-surface'],
      ['--color-violet', '--color-violet-soft'],
      ['--color-teal', '--color-surface'],
      ['--color-teal', '--color-teal-soft'],
      ['--color-sky', '--color-surface'],
      ['--color-sky', '--color-sky-soft'],
      ['--color-traffic-down', '--color-surface'],
      ['--color-traffic-down', '--color-surface-subtle'],
      ['--color-traffic-down', '--color-canvas'],
      ['--color-traffic-up', '--color-surface'],
      ['--color-traffic-up', '--color-surface-subtle'],
      ['--color-traffic-up', '--color-canvas'],
    ]

    for (const [fgKey, bgKey] of semanticPairs) {
      const ratio = contrastRatio(tokens[fgKey], tokens[bgKey])
      expect(ratio).toBeGreaterThanOrEqual(4.5)
    }
  })

  it('enforces orthogonal color channels and blocks traffic-light status hues from static metadata primitives', () => {
    // 1. Pseudo-categorical warm/red tokens (--color-rose*, --color-orange*) are banned at token root
    for (const tokenName of Object.keys(tokens)) {
      expect(tokenName).not.toMatch(/^--color-(rose|orange)(?:-|$)/)
    }

    // 2. Every cold categorical hue stays >= 30deg away from traffic-light status hues (red/amber/green)
    const statusHues = [
      tokens['--color-destructive'],
      tokens['--color-warning'],
      tokens['--color-success'],
    ].map(hexToHueDegrees)

    const categoricalTokens = [
      '--color-indigo',
      '--color-violet',
      '--color-teal',
      '--color-sky',
    ] as const

    for (const key of categoricalTokens) {
      const catHue = hexToHueDegrees(tokens[key])
      for (const statusHue of statusHues) {
        expect(hueDistance(catHue, statusHue)).toBeGreaterThanOrEqual(30)
      }
    }

    // 2b. Bidirectional traffic telemetry channels stay disjoint from Proxy cobalt, Direct emerald, alerts & each other
    const trafficDownHue = hexToHueDegrees(tokens['--color-traffic-down'])
    const trafficUpHue = hexToHueDegrees(tokens['--color-traffic-up'])
    const routingAndStatusHues = [
      tokens['--color-primary'],
      tokens['--color-success-dot'],
      tokens['--color-warning-dot'],
      tokens['--color-destructive'],
    ].map(hexToHueDegrees)
    for (const refHue of routingAndStatusHues) {
      expect(hueDistance(trafficDownHue, refHue)).toBeGreaterThanOrEqual(30)
      expect(hueDistance(trafficUpHue, refHue)).toBeGreaterThanOrEqual(30)
    }
    expect(hueDistance(trafficDownHue, trafficUpHue)).toBeGreaterThanOrEqual(60)

    // 3. Static metadata & anchor primitives never reference status/primary/warm-red tokens
    const forbiddenTokenRe = /var\(--color-(success|warning|destructive|primary|rose|orange)(?:-[a-z-]+)?\)/i
    const staticPrimitiveRe = /(?:^|[\s>+~,])\.(region-pill|node-region-code|proto-badge|node-meta-mult|mono-tag)(?=$|[\s.:[>+~,])(?!\s*\))/
    const forbiddenVariantRe = /\.mono-tag\.(emerald|amber|crimson|cobalt|primary|orange|rose)\b/
    const perValueColorRe = /\.(region-pill\[data-region=|proto-badge\[data-proto=)/

    for (const file of ['components.css', 'views.css'] as const) {
      const css = readFileSync(resolve(STYLES_DIR, file), 'utf8')
      expect(css).not.toMatch(forbiddenVariantRe)
      expect(css).not.toMatch(perValueColorRe)

      for (const { selector, body } of extractCssRuleBlocks(css)) {
        // Ignore negation filters like :not(.region-pill)
        const cleanedSelector = selector.replace(/:not\([^)]*\)/g, '')
        if (!staticPrimitiveRe.test(cleanedSelector)) continue
        expect(
          body,
          `${file} rule "${selector}" must not borrow status/primary color tokens`,
        ).not.toMatch(forbiddenTokenRe)
      }
    }

    // 4. Unbranded site letter avatars consume status-free tokens rather than hardcoded hex palettes
    const connectionUi = readFileSync(resolve(process.cwd(), 'src/components/connectionUi.tsx'), 'utf8')
    const paletteBlock = /const LETTER_PALETTES[\s\S]*?\]/.exec(connectionUi)?.[0] ?? ''
    expect(paletteBlock).toBeTruthy()
    expect(paletteBlock).not.toMatch(/#[0-9a-f]{3,6}/i)
    expect(paletteBlock).not.toMatch(forbiddenTokenRe)
  })

  it('satisfies WCAG 1.4.11 (>= 3.0:1) contrast for strong control boundaries and focus rings', () => {
    const bgKeys = ['--color-canvas', '--color-surface', '--color-surface-subtle'] as const
    const controlKeys = [
      '--color-border-strong',
      '--color-focus-ring',
    ] as const

    for (const bgKey of bgKeys) {
      for (const ctrlKey of controlKeys) {
        const ratio = contrastRatio(tokens[ctrlKey], tokens[bgKey])
        expect(ratio).toBeGreaterThanOrEqual(3.0)
      }
    }
  })

  it('maintains a strictly monotonic 9-step z-index ladder with floating popovers above dialogs & drawers', () => {
    const ladder = [
      '--z-sticky',
      '--z-header-popover',
      '--z-fullscreen',
      '--z-sheet',
      '--z-dialog',
      '--z-lightbox',
      '--z-floating',
      '--z-tooltip',
      '--z-toast',
    ] as const

    const values = ladder.map((key) => {
      const n = Number.parseInt(tokens[key], 10)
      expect(Number.isFinite(n)).toBe(true)
      return n
    })

    for (let i = 1; i < values.length; i++) {
      expect(values[i]).toBeGreaterThan(values[i - 1])
    }
  })

  it('enforces a strict minimum 12px (0.75rem) typography floor across all stylesheets', () => {
    const fontSizeRe = /font-size\s*:\s*([^;]+);/gi
    for (const file of CSS_FILES) {
      const content = readFileSync(resolve(STYLES_DIR, file), 'utf8')
      let match: RegExpExecArray | null
      while ((match = fontSizeRe.exec(content)) !== null) {
        const raw = match[1].trim()
        const pxMatch = /^(\d+(?:\.\d+)?)px$/i.exec(raw)
        if (pxMatch) {
          expect(Number.parseFloat(pxMatch[1])).toBeGreaterThanOrEqual(12)
        }
        const remMatch = /^(\d+(?:\.\d+)?)rem$/i.exec(raw)
        if (remMatch) {
          expect(Number.parseFloat(remMatch[1])).toBeGreaterThanOrEqual(0.75)
        }
      }
    }
  })

  it('locks global sidebar/workspace grid alignment and keeps frameless desktop chrome clear of controls', () => {
    const shellCss = readFileSync(resolve(STYLES_DIR, 'shell.css'), 'utf8')
    const viewsCss = readFileSync(resolve(STYLES_DIR, 'views.css'), 'utf8')

    // 1. Structural grid tokens live on a strict 4px spatial rhythm
    for (const key of [
      '--shell-top-inset',
      '--shell-bottom-inset',
      '--shell-header-height',
      '--shell-section-gap',
      '--shell-card-x',
    ]) {
      const pxMatch = /^(\d+)px$/.exec(tokens[key] ?? '')
      expect(pxMatch).not.toBeNull()
      expect(Number.parseInt(pxMatch![1], 10) % 4).toBe(0)
    }

    // 2. Left sidebar and right workspace share the exact same top/bottom/header/gap tokens
    expect(shellCss).toMatch(/\.app-sidebar\s*\{[\s\S]*?padding:\s*var\(--shell-top-inset\)\s+\d+px\s+var\(--shell-bottom-inset\);/m)
    expect(shellCss).toMatch(/\.app-content\s*\{[\s\S]*?padding:\s*var\(--shell-top-inset\)/m)
    expect(shellCss).toMatch(/\.sidebar-brand\s*\{[\s\S]*?height:\s*var\(--shell-header-height\);/m)
    expect(shellCss).toMatch(/\.workspace-topbar\s*\{[\s\S]*?min-height:\s*var\(--shell-header-height\);/m)

    // 3. Frameless desktop window chrome stays clear of topbar tabs, top-right controls & right-edge drawers
    const chromeHeightMatch = /\.desktop-window-chrome\s*\{[\s\S]*?height:\s*(\d+)px;/m.exec(shellCss)
    expect(chromeHeightMatch).not.toBeNull()
    const chromeHeight = Number.parseInt(chromeHeightMatch![1], 10)

    const winBtnWidthMatch = /\.desktop-win-btn\s*\{[\s\S]*?width:\s*(\d+)px;/m.exec(shellCss)
    expect(winBtnWidthMatch).not.toBeNull()
    const winControlsWidth = Number.parseInt(winBtnWidthMatch![1], 10) * 3

    expect(shellCss).toMatch(/\.desktop-drag-strip\s*\{[\s\S]*?height:\s*var\(--shell-top-inset\);/m)

    const topbarRightMatch = /html\[data-desktop-shell="frameless"\]\s+\.workspace-topbar[\s\S]*?padding-right:\s*(\d+)px;/m.exec(shellCss)
    expect(topbarRightMatch).not.toBeNull()
    expect(Number.parseInt(topbarRightMatch![1], 10)).toBeGreaterThanOrEqual(winControlsWidth)

    const drawerTopMatch = /html\[data-desktop-shell="frameless"\]\s+\.modal-card\.drawer-panel\s*\{[\s\S]*?padding-top:\s*(\d+)px;/m.exec(shellCss)
    expect(drawerTopMatch).not.toBeNull()
    expect(Number.parseInt(drawerTopMatch![1], 10)).toBeGreaterThanOrEqual(chromeHeight + 12)

    // 4. Connection table column headers and virtualized rows share the exact same CSS Grid track list
    const headCols = /\.conn-table-head\s*\{[\s\S]*?grid-template-columns:\s*([^;]+);/m.exec(viewsCss)?.[1].trim()
    const rowCols = /\.conn-row-main\s*\{[\s\S]*?grid-template-columns:\s*([^;]+);/m.exec(viewsCss)?.[1].trim()
    expect(headCols).toBeTruthy()
    expect(rowCols).toBe(headCols)
  })
})
