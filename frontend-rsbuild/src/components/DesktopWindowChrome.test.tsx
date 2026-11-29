import { render, screen, waitFor } from '@solidjs/testing-library'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, rs } from '@rstest/core'
import { DesktopWindowChrome, isFramelessDesktopShell } from './DesktopWindowChrome'

describe('DesktopWindowChrome', () => {
  afterEach(() => {
    delete window.__HARBOR_DESKTOP_SHELL__
    delete window.__TAURI_INTERNALS__
    delete document.documentElement.dataset.desktopShell
  })

  it('renders nothing in regular web browsers', () => {
    expect(isFramelessDesktopShell()).toBe(false)
    const { container } = render(() => <DesktopWindowChrome />)
    expect(container.querySelector('.desktop-window-chrome')).toBeNull()
  })

  it('renders top drag strip and invokes Tauri window controls in frameless desktop shell', async () => {
    let isMaximized = false
    const invoke = rs.fn(async (cmd: string) => {
      if (cmd === 'plugin:window|is_maximized') return isMaximized
      if (cmd === 'plugin:window|toggle_maximize') {
        isMaximized = !isMaximized
      }
      return undefined
    })

    window.__HARBOR_DESKTOP_SHELL__ = true
    window.__TAURI_INTERNALS__ = { invoke }

    const user = userEvent.setup()
    const { container } = render(() => <DesktopWindowChrome />)

    expect(container.querySelector('.desktop-drag-strip')).toHaveAttribute('data-tauri-drag-region', 'true')
    expect(container.querySelector('.desktop-window-controls')).toHaveAttribute('data-tauri-drag-region', 'false')

    await user.click(screen.getByRole('button', { name: '最小化窗口' }))
    expect(invoke).toHaveBeenCalledWith('plugin:window|minimize')

    await user.click(screen.getByRole('button', { name: '最大化窗口' }))
    expect(invoke).toHaveBeenCalledWith('plugin:window|toggle_maximize')
    await waitFor(() => {
      expect(screen.getByRole('button', { name: '还原窗口' })).toBeInTheDocument()
    })

    await user.click(screen.getByRole('button', { name: '关闭窗口到托盘' }))
    expect(invoke).toHaveBeenCalledWith('plugin:window|close')
  })
})
