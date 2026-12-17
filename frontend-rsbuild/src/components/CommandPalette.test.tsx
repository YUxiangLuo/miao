import { fireEvent, render, screen } from '@solidjs/testing-library'
import { createSignal, flush } from 'solid-js'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, rs } from '@rstest/core'
import { CommandPalette, useCommandShortcut } from './CommandPalette'
import type { useAppController } from '../hooks/useAppController'

const FLAG_US = '\u{1F1FA}\u{1F1F8}'
const FLAG_JP = '\u{1F1EF}\u{1F1F5}'

type AppController = ReturnType<typeof useAppController>

function createMockApp(overrides: Partial<Record<string, unknown>> = {}): AppController {
  return {
    activeNav: () => 'nodes',
    nodesTab: () => 'pool',
    setActiveNav: rs.fn(),
    setNodesTab: rs.fn(),
    selectRoutingTab: rs.fn(),
    navigateToNodes: rs.fn(),
    navigateToRouting: rs.fn(),
    openNodeModal: rs.fn(),
    handleRefreshSubscriptions: rs.fn().mockResolvedValue(undefined),
    handleSwitchProxy: rs.fn().mockResolvedValue(true),
    handleSetNodeSelect: rs.fn().mockResolvedValue(undefined),
    primaryGroupName: () => 'proxy',
    primaryGroup: () => ({
      type: 'Selector',
      now: `${FLAG_JP} 东京高速 01`,
      all: [`${FLAG_JP} 东京高速 01`, `${FLAG_US} 洛杉矶原生 02`],
    }),
    delays: () => ({ [`${FLAG_JP} 东京高速 01`]: 36, [`${FLAG_US} 洛杉矶原生 02`]: 128 }),
    subs: () => [{ url: 'https://sub.example.com', success: true, node_count: 12, disabled_count: 0, state: 'ready' }],
    terminals: () => [{ ip: '192.168.8.21', name: 'MacBook Pro', department: '桌面设备' }],
    accessPorts: () => [{ id: 'p1', name: '独立浏览器 01', port: 20101, outbound: 'uk-line', has_auth: false, blocked: false }],
    status: () => ({
      ready: true,
      running: true,
      initializing: false,
      node_select: 'manual',
      requested_node_select: 'manual',
    }),
    ...overrides,
  } as unknown as AppController
}

describe('useCommandShortcut', () => {
  it('invokes toggle callback on Ctrl+K and Meta+K', () => {
    const onToggle = rs.fn()
    function Harness() {
      useCommandShortcut(onToggle)
      return <div>shortcut-ready</div>
    }
    render(() => <Harness />)

    fireEvent.keyDown(window, { key: 'k', ctrlKey: true })
    expect(onToggle).toHaveBeenCalledTimes(1)

    fireEvent.keyDown(window, { key: 'K', metaKey: true })
    expect(onToggle).toHaveBeenCalledTimes(2)
  })
})

describe('CommandPalette', () => {
  it('navigates across the 5 workspaces and deep-links into sub-tabs', async () => {
    const user = userEvent.setup()
    const app = createMockApp()
    const onClose = rs.fn()

    render(() => (
      <CommandPalette
        open
        onClose={onClose}
        app={app}
      />
    ))

    expect(screen.getByRole('dialog', { name: '命令面板' })).toBeInTheDocument()
    expect(screen.getByRole('option', { name: /前往 总览/ })).toBeInTheDocument()
    await user.click(screen.getByRole('option', { name: /前往 节点源管理/ }))
    expect(app.navigateToNodes).toHaveBeenCalledWith('sources')
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('triggers Overview jump, route-mode toggle, and start/stop service actions with initializing/pending guards', async () => {
    const user = userEvent.setup()
    const handleOpenSetRouteModeConfirm = rs.fn()
    const handleOpenStopServiceConfirm = rs.fn()
    const handleStartService = rs.fn().mockResolvedValue(undefined)
    const onClose = rs.fn()

    const runningApp = createMockApp({
      handleOpenSetRouteModeConfirm,
      handleOpenStopServiceConfirm,
      handleStartService,
      pendingActions: () => new Set<string>(),
      status: () => ({
        ready: true,
        running: true,
        initializing: false,
        route_mode: 'rule',
        node_select: 'manual',
        requested_node_select: 'manual',
      }),
    })

    const { unmount } = render(() => (
      <CommandPalette open onClose={onClose} app={runningApp} />
    ))

    await user.click(screen.getByRole('option', { name: /前往 总览/ }))
    expect(runningApp.setActiveNav).toHaveBeenCalledWith('overview')

    await user.click(screen.getByRole('option', { name: /切换为全局代理/ }))
    expect(handleOpenSetRouteModeConfirm).toHaveBeenCalledWith('global')

    await user.click(screen.getByRole('option', { name: /停止代理服务/ }))
    expect(handleOpenStopServiceConfirm).toHaveBeenCalledTimes(1)
    unmount()

    // Initializing / pending guards suppress conflicting actions
    const initApp = createMockApp({
      handleOpenSetRouteModeConfirm,
      handleStartService,
      pendingActions: () => new Set<string>(['routeMode']),
      status: () => ({
        ready: false,
        running: false,
        initializing: true,
        route_mode: 'rule',
        node_select: 'manual',
        requested_node_select: 'manual',
      }),
    })
    const { unmount: unmountInit } = render(() => (
      <CommandPalette open onClose={onClose} app={initApp} />
    ))
    expect(screen.queryByRole('option', { name: /启动代理服务/ })).toBeNull()
    expect(screen.queryByRole('option', { name: /切换为全局代理/ })).toBeNull()
    unmountInit()

    // Stopped and idle exposes start-service action
    const stoppedApp = createMockApp({
      handleStartService,
      pendingActions: () => new Set<string>(),
      status: () => ({
        ready: false,
        running: false,
        initializing: false,
        route_mode: 'global',
        node_select: 'manual',
        requested_node_select: 'manual',
      }),
    })
    render(() => <CommandPalette open onClose={onClose} app={stoppedApp} />)
    await user.click(screen.getByRole('option', { name: /启动代理服务/ }))
    expect(handleStartService).toHaveBeenCalledTimes(1)
  })

  it('deep-links independent access port entries into routing ports tab', async () => {
    const user = userEvent.setup()
    const app = createMockApp()
    const onClose = rs.fn()

    render(() => (
      <CommandPalette
        open
        onClose={onClose}
        app={app}
      />
    ))

    await user.click(screen.getByRole('option', { name: /独立端口 · 独立浏览器 01/ }))
    expect(app.navigateToRouting).toHaveBeenCalledWith('ports')
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('filters commands by keyword and executes quick actions via keyboard Enter', async () => {
    const user = userEvent.setup()
    const app = createMockApp()
    const onClose = rs.fn()

    render(() => (
      <CommandPalette
        open
        onClose={onClose}
        app={app}
      />
    ))

    const input = screen.getByRole('textbox', { name: '搜索命令或节点' })
    await user.type(input, 'SOCKS5')
    const options = screen.getAllByRole('option')
    expect(options).toHaveLength(1)
    expect(options[0]).toHaveTextContent('添加 SOCKS5 节点')

    await user.keyboard('{Enter}')
    expect(app.openNodeModal).toHaveBeenCalledWith('socks')
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('switches default exit nodes with ArrowDown + Enter and supports Escape / backdrop dismissal', async () => {
    const user = userEvent.setup()
    const handleSelectExitNode = rs.fn().mockResolvedValue(true)
    const app = createMockApp({ handleSelectExitNode })
    const [open, setOpen] = createSignal(true)

    const { container } = render(() => (
      <CommandPalette
        open={open()}
        onClose={() => setOpen(false)}
        app={app}
      />
    ))

    const input = screen.getByRole('textbox', { name: '搜索命令或节点' })
    await user.type(input, '切换出口')
    const exitOptions = screen.getAllByRole('option')
    expect(exitOptions).toHaveLength(2)
    expect(exitOptions[0]).toHaveTextContent('JP')
    expect(exitOptions[0]).toHaveTextContent('东京高速 01')
    expect(exitOptions[1]).toHaveTextContent('US')
    expect(exitOptions[1]).toHaveTextContent('洛杉矶原生 02')

    await user.keyboard('{ArrowDown}{Enter}')
    expect(handleSelectExitNode).toHaveBeenCalledWith('proxy', `${FLAG_US} 洛杉矶原生 02`)
    expect(open()).toBe(false)

    setOpen(true)
    flush()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    await user.keyboard('{Escape}')
    expect(open()).toBe(false)

    setOpen(true)
    flush()
    const backdrop = container.querySelector('.cmd-backdrop')!
    await user.click(backdrop)
    expect(open()).toBe(false)
  })

  it('hides VPS quick action when vps_supported is false while keeping link import', async () => {
    const user = userEvent.setup()
    const app = createMockApp({
      status: () => ({
        ready: true,
        running: true,
        initializing: false,
        node_select: 'manual',
        requested_node_select: 'manual',
        vps_supported: false,
        platform: 'windows',
      }),
    })
    const onClose = rs.fn()

    render(() => (
      <CommandPalette
        open
        onClose={onClose}
        app={app}
      />
    ))

    expect(screen.queryByRole('option', { name: /SSH 部署 VPS 节点/ })).toBeNull()
    await user.click(screen.getByRole('option', { name: /粘贴分享链接添加节点/ }))
    expect(app.openNodeModal).toHaveBeenCalledWith('link')
    expect(onClose).toHaveBeenCalledTimes(1)
  })
})
