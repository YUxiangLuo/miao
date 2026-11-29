import { Show, createSignal, onSettled } from 'solid-js'
import type { JSX } from '@solidjs/web'

interface TauriInternalsLike {
  invoke: (cmd: string, payload?: Record<string, unknown>) => Promise<unknown>
}

declare global {
  interface Window {
    __HARBOR_DESKTOP_SHELL__?: boolean
    __TAURI_INTERNALS__?: TauriInternalsLike
  }
}

export function isFramelessDesktopShell(): boolean {
  if (typeof window === 'undefined') return false
  return Boolean(
    window.__HARBOR_DESKTOP_SHELL__
    || document.documentElement?.dataset.desktopShell === 'frameless',
  )
}

async function invokeWindowCommand<T = void>(command: string): Promise<T | undefined> {
  const invoke = window.__TAURI_INTERNALS__?.invoke
  if (typeof invoke !== 'function') return undefined
  try {
    return (await invoke(`plugin:window|${command}`)) as T
  } catch {
    return undefined
  }
}

export function DesktopWindowChrome(): JSX.Element {
  const enabled = () => isFramelessDesktopShell()
  const [maximized, setMaximized] = createSignal(false)
  const [scrolled, setScrolled] = createSignal(false)

  onSettled(() => {
    if (!enabled() || typeof window === 'undefined') return

    document.documentElement.dataset.desktopShell = 'frameless'

    let disposed = false
    let resizeRaf = 0

    const syncMaximized = async () => {
      const value = await invokeWindowCommand<boolean>('is_maximized')
      if (!disposed && typeof value === 'boolean') {
        setMaximized(value)
      }
    }

    const handleResize = () => {
      if (resizeRaf) return
      resizeRaf = window.requestAnimationFrame(() => {
        resizeRaf = 0
        void syncMaximized()
      })
    }

    const handleScroll = () => {
      setScrolled(window.scrollY > 4)
    }

    void syncMaximized()
    handleScroll()

    window.addEventListener('resize', handleResize)
    window.addEventListener('scroll', handleScroll, { passive: true })

    return () => {
      disposed = true
      if (resizeRaf) window.cancelAnimationFrame(resizeRaf)
      window.removeEventListener('resize', handleResize)
      window.removeEventListener('scroll', handleScroll)
    }
  })

  const handleMinimize = () => {
    void invokeWindowCommand('minimize')
  }

  const handleToggleMaximize = async () => {
    await invokeWindowCommand('toggle_maximize')
    const value = await invokeWindowCommand<boolean>('is_maximized')
    if (typeof value === 'boolean') {
      setMaximized(value)
    }
  }

  const handleClose = () => {
    void invokeWindowCommand('close')
  }

  return (
    <Show when={enabled()}>
      <div
        class={['desktop-window-chrome', { 'is-scrolled': scrolled() }]}
        role="presentation"
      >
        <div
          class="desktop-drag-strip"
          data-tauri-drag-region="true"
          aria-hidden="true"
        />

        <div
          class="desktop-window-controls"
          data-tauri-drag-region="false"
          role="group"
          aria-label="窗口控制"
        >
          <button
            type="button"
            class="desktop-win-btn"
            aria-label="最小化窗口"
            title="最小化"
            onClick={handleMinimize}
          >
            <svg width="11" height="11" viewBox="0 0 11 11" fill="none" aria-hidden="true">
              <path d="M1.5 5.5h8" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
            </svg>
          </button>

          <button
            type="button"
            class="desktop-win-btn"
            aria-label={maximized() ? '还原窗口' : '最大化窗口'}
            title={maximized() ? '还原' : '最大化'}
            onClick={() => { void handleToggleMaximize() }}
          >
            <Show
              when={maximized()}
              fallback={
                <svg width="11" height="11" viewBox="0 0 11 11" fill="none" aria-hidden="true">
                  <rect x="1.75" y="1.75" width="7.5" height="7.5" rx="1" stroke="currentColor" stroke-width="1.2" />
                </svg>
              }
            >
              <svg width="11" height="11" viewBox="0 0 11 11" fill="none" aria-hidden="true">
                <rect x="1.5" y="3.25" width="6.25" height="6.25" rx="0.9" stroke="currentColor" stroke-width="1.15" />
                <path d="M3.5 3.25V2.25A0.75 0.75 0 0 1 4.25 1.5H8.75A0.75 0.75 0 0 1 9.5 2.25V6.75A0.75 0.75 0 0 1 8.75 7.5H7.75" stroke="currentColor" stroke-width="1.15" />
              </svg>
            </Show>
          </button>

          <button
            type="button"
            class="desktop-win-btn close"
            aria-label="关闭窗口到托盘"
            title="收起到托盘"
            onClick={handleClose}
          >
            <svg width="11" height="11" viewBox="0 0 11 11" fill="none" aria-hidden="true">
              <path d="M2 2l7 7M9 2l-7 7" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
            </svg>
          </button>
        </div>
      </div>
    </Show>
  )
}
