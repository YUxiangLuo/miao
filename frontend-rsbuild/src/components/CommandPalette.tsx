import { For, Show, createEffect, createMemo, createSignal, onSettled } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { scrollIntoViewSafe, usePresence } from '../motion'
import { formatDelay } from '../utils'
import type { NodesTabKey, RoutingTabKey } from '../hooks/useAppData'
import type { useAppController } from '../hooks/useAppController'
import { cleanNodeDisplay } from './SelectPopover'
import {
  ActivityIcon,
  GlobeIcon,
  LayoutDashboardIcon,
  ListPlusIcon,
  MonitorSmartphoneIcon,
  NetworkIcon,
  PlayIcon,
  RefreshCwIcon,
  RocketIcon,
  RouteIcon,
  RssIcon,
  SearchIcon,
  ServerIcon,
  SettingsIcon,
  SparklesIcon,
  SquareIcon,
  ZapIcon,
  type IconProps,
} from './icons'

export interface CommandPaletteProps {
  open: boolean
  onClose: () => void
  app: ReturnType<typeof useAppController>
}

type ControllerWithAliases = ReturnType<typeof useAppController> & {
  proxyNodes?: () => string[]
  handleSelectProxy?: (groupName: string, nodeName: string) => unknown
  handleSelectExitNode?: (groupName: string, nodeName: string) => unknown
}

interface CommandEntry {
  id: string
  group: string
  label: string
  keywords: string
  icon?: (props: IconProps) => ReturnType<typeof GlobeIcon>
  code?: string | null
  badge?: string
  activeDot?: boolean
  run: () => void
}

interface CommandRenderRow {
  entry: CommandEntry
  showGroupTitle: boolean
}

export function useCommandShortcut(onToggle: () => void): void {
  onSettled(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault()
        onToggle()
      }
    }
    window.addEventListener('keydown', handleKeyDown)
    return () => {
      window.removeEventListener('keydown', handleKeyDown)
    }
  })
}

export function CommandPalette(props: CommandPaletteProps): JSX.Element {
  const [query, setQuery] = createSignal('')
  const [activeIndex, setActiveIndex] = createSignal(0)
  const [dialogEl, setDialogEl] = createSignal<HTMLElement | null>(null)
  let inputEl: HTMLInputElement | undefined
  let listEl: HTMLDivElement | undefined

  const presence = usePresence({
    open: () => props.open,
    element: dialogEl,
    exitDurationToken: 'fast',
  })

  const ctrl = () => props.app as ControllerWithAliases

  const jumpNodes = (tab: NodesTabKey) => {
    const app = ctrl()
    if (typeof app.navigateToNodes === 'function') {
      app.navigateToNodes(tab)
    } else {
      app.setNodesTab?.(tab)
      app.setActiveNav('nodes')
    }
  }

  const jumpRouting = (tab?: RoutingTabKey) => {
    const app = ctrl()
    if (typeof app.navigateToRouting === 'function') {
      app.navigateToRouting(tab)
    } else {
      if (tab) app.selectRoutingTab?.(tab)
      app.setActiveNav('routing')
    }
  }

  const sharedExitNodes = createMemo<string[]>(() => {
    const app = ctrl()
    if (!app.status().ready) return []
    if (typeof app.proxyNodes === 'function') return app.proxyNodes()
    return app.primaryGroup?.()?.all ?? []
  })

  const currentExitNode = createMemo(() => ctrl().primaryGroup?.()?.now ?? '')

  const switchSharedExit = (nodeName: string) => {
    const app = ctrl()
    const group = app.primaryGroupName?.() || 'proxy'
    if (typeof app.handleSelectExitNode === 'function') {
      void app.handleSelectExitNode(group, nodeName)
      return
    }
    if (typeof app.handleSelectProxy === 'function') {
      void app.handleSelectProxy(group, nodeName)
      return
    }
    const requested = app.status().requested_node_select || app.status().node_select || 'manual'
    if (requested !== 'manual' && typeof app.handleSetNodeSelect === 'function') {
      void app.handleSetNodeSelect('manual').then(() => app.handleSwitchProxy(group, nodeName))
      return
    }
    void app.handleSwitchProxy(group, nodeName)
  }

  const allCommands = createMemo<CommandEntry[]>(() => {
    const app = ctrl()
    const nodesTab = app.nodesTab?.() ?? 'pool'
    const entries: CommandEntry[] = [
      {
        id: 'nav:overview',
        group: '页面导航',
        label: '前往 总览',
        keywords: 'overview dashboard home 总览 首页 全局 状态 流量 概览',
        icon: LayoutDashboardIcon,
        badge: app.activeNav() === 'overview' ? '当前' : undefined,
        run: () => app.setActiveNav('overview'),
      },
      {
        id: 'nav:nodes',
        group: '页面导航',
        label: '前往 代理节点',
        keywords: 'nodes 代理节点 节点 出口 选路 测速 proxies',
        icon: GlobeIcon,
        badge: app.activeNav() === 'nodes' && nodesTab === 'pool' ? '当前' : undefined,
        run: () => jumpNodes('pool'),
      },
      {
        id: 'nav:sources',
        group: '页面导航',
        label: '前往 节点源管理（订阅与手动节点）',
        keywords: 'sources 节点源 订阅 手动节点 线路 subs',
        icon: RssIcon,
        badge: app.activeNav() === 'nodes' && nodesTab === 'sources' ? '当前' : undefined,
        run: () => jumpNodes('sources'),
      },
      {
        id: 'nav:routing',
        group: '页面导航',
        label: '前往 分流隔离',
        keywords: 'routing 分流隔离 分流 隔离 局域网 设备 独立端口 规则 lan terminals ports rules',
        icon: RouteIcon,
        badge: app.activeNav() === 'routing' ? '当前' : undefined,
        run: () => jumpRouting(),
      },
      {
        id: 'nav:connections',
        group: '页面导航',
        label: '前往 实时连接',
        keywords: 'connections 实时连接 连接 流量 监控 连通性',
        icon: ActivityIcon,
        badge: app.activeNav() === 'connections' ? '当前' : undefined,
        run: () => app.setActiveNav('connections'),
      },
      {
        id: 'nav:settings',
        group: '页面导航',
        label: '前往 系统设置',
        keywords: 'settings 系统设置 设置 ai deepseek 助手 引擎 更新 版本 动效 定时刷新',
        icon: SettingsIcon,
        badge: app.activeNav() === 'settings' ? '当前' : undefined,
        run: () => app.setActiveNav('settings'),
      },
      ...(app.ai
        ? [
            {
              id: 'act:ai-toggle',
              group: '快捷操作',
              label: app.ai.drawerOpen() ? '收起 AI 助手' : '打开 AI 助手',
              keywords: 'ai assistant copilot deepseek 助手 对话 排障 侧栏',
              icon: SparklesIcon,
              badge: '⌘J',
              run: () => app.ai.toggleDrawer(),
            },
            {
              id: 'act:ai-diagnose',
              group: '快捷操作',
              label: 'AI 全面体检当前代理与分流',
              keywords: 'ai diagnose 体检 排查 诊断 测速 deepseek 网络',
              icon: SparklesIcon,
              badge: 'AI',
              run: () => {
                void app.ai.triggerPrompt(
                  '请帮我全面体检当前代理服务状态、默认出口节点延迟和分流隔离健康度，并给出优化建议。',
                )
              },
            },
          ]
        : []),
      ...(typeof app.handleOpenSetRouteModeConfirm === 'function'
        && !app.pendingActions?.().has('routeMode')
        ? [{
            id: 'act:route-mode',
            group: '快捷操作',
            label: app.status().route_mode === 'global' ? '切换为规则分流' : '切换为全局代理',
            keywords: 'route mode global rule 规则分流 全局代理 分流模式 切换',
            icon: RouteIcon,
            badge: app.status().route_mode === 'global' ? '当前全局' : '当前规则',
            run: () => app.handleOpenSetRouteModeConfirm(
              app.status().route_mode === 'global' ? 'rule' : 'global',
            ),
          }]
        : []),
      ...(app.status().running || app.status().ready
        ? (typeof app.handleOpenStopServiceConfirm === 'function'
            && !app.pendingActions?.().has('stopService')
            ? [{
                id: 'act:stop-service',
                group: '快捷操作',
                label: '停止代理服务',
                keywords: 'stop service 停止 服务 暂停 内核',
                icon: SquareIcon,
                run: () => app.handleOpenStopServiceConfirm(),
              }]
            : [])
        : (typeof app.handleStartService === 'function'
            && !app.status().initializing
            && !app.pendingActions?.().has('startService')
            ? [{
                id: 'act:start-service',
                group: '快捷操作',
                label: '启动代理服务',
                keywords: 'start service 启动 服务 运行 内核',
                icon: PlayIcon,
                run: () => { void app.handleStartService() },
              }]
            : [])),
      {
        id: 'act:link',
        group: '快捷操作',
        label: '粘贴分享链接添加节点',
        keywords: '导入 分享链接 vless hy2 hysteria2 trojan ss vmess tuic link node',
        icon: ListPlusIcon,
        badge: '导入',
        run: () => app.openNodeModal('link'),
      },
      {
        id: 'act:socks5',
        group: '快捷操作',
        label: '添加 SOCKS5 节点',
        keywords: 'socks5 手动 代理 节点 新增',
        icon: ServerIcon,
        badge: 'SOCKS5',
        run: () => app.openNodeModal('socks'),
      },
      ...(app.status().vps_supported !== false
        ? [{
            id: 'act:vps',
            group: '快捷操作',
            label: 'SSH 部署 VPS 节点',
            keywords: 'ssh vps 部署 云服务器 hysteria2',
            icon: RocketIcon,
            badge: 'VPS',
            run: () => app.openNodeModal('vps'),
          }]
        : []),
      {
        id: 'act:refresh-subs',
        group: '快捷操作',
        label: '刷新全部订阅源',
        keywords: 'refresh subs 刷新 更新 订阅 节点池',
        icon: RefreshCwIcon,
        badge: app.subs?.() ? `${app.subs().length} 个` : undefined,
        run: () => { void app.handleRefreshSubscriptions() },
      },
    ]

    for (const port of app.accessPorts?.() ?? []) {
      entries.push({
        id: `port:${port.id}`,
        group: '分流隔离',
        label: `独立端口 · ${port.name}`,
        keywords: `${port.name} ${port.port} ${port.outbound} 独立端口 端口`,
        icon: NetworkIcon,
        badge: `:${port.port}`,
        run: () => jumpRouting('ports'),
      })
    }

    for (const term of app.terminals?.() ?? []) {
      const title = term.name || term.dhcp_hostname || term.ip
      entries.push({
        id: `term:${term.ip}`,
        group: '分流隔离',
        label: `局域网设备 · ${title}`,
        keywords: `${title} ${term.ip} ${term.department ?? ''} ${term.mac ?? ''} 局域网 设备`,
        icon: MonitorSmartphoneIcon,
        badge: term.ip,
        run: () => jumpRouting('devices'),
      })
    }

    const delays = app.delays?.() ?? {}
    for (const nodeName of sharedExitNodes()) {
      const display = cleanNodeDisplay(nodeName)
      const measured = delays[nodeName]
      const isCurrent = currentExitNode() === nodeName
      entries.push({
        id: `exit:${nodeName}`,
        group: '切换默认出口',
        label: `切换出口 · ${display.name}`,
        keywords: `${nodeName} ${display.name} ${display.code ?? ''} 出口 切换 节点 proxy`,
        icon: ZapIcon,
        code: display.code,
        badge: measured !== undefined ? formatDelay(measured) : (isCurrent ? '当前出口' : undefined),
        activeDot: isCurrent,
        run: () => switchSharedExit(nodeName),
      })
    }

    return entries
  })

  const filteredRows = createMemo<CommandRenderRow[]>(() => {
    const needle = query().trim().toLowerCase()
    const rows: CommandRenderRow[] = []
    let lastGroup = ''

    for (const entry of allCommands()) {
      if (needle) {
        const text = `${entry.label} ${entry.keywords} ${entry.badge ?? ''}`.toLowerCase()
        if (!text.includes(needle)) continue
      }
      const showGroupTitle = entry.group !== lastGroup
      lastGroup = entry.group
      rows.push({ entry, showGroupTitle })
    }
    return rows
  })

  const executeEntry = (entry: CommandEntry) => {
    entry.run()
    props.onClose()
  }

  const isOpen = createMemo(() => Boolean(props.open))

  createEffect(
    () => isOpen(),
    (open) => {
      if (!open) return
      setQuery('')
      setActiveIndex(0)

      let active = true
      queueMicrotask(() => {
        if (active) inputEl?.focus()
      })

      const handleWindowKeyDown = (event: KeyboardEvent) => {
        if (event.key === 'Escape') {
          event.preventDefault()
          event.stopPropagation()
          props.onClose()
          return
        }
        if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k' && !event.defaultPrevented) {
          event.preventDefault()
          props.onClose()
        }
      }

      window.addEventListener('keydown', handleWindowKeyDown)
      return () => {
        active = false
        window.removeEventListener('keydown', handleWindowKeyDown)
      }
    },
  )

  const handleDialogKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing || event.keyCode === 229) return

    const rows = filteredRows()
    if (event.key === 'ArrowDown') {
      event.preventDefault()
      if (rows.length === 0) return
      const next = (activeIndex() + 1) % rows.length
      setActiveIndex(next)
      const items = listEl?.querySelectorAll<HTMLElement>('.cmd-item')
      scrollIntoViewSafe(items?.[next], { block: 'nearest' })
      return
    }

    if (event.key === 'ArrowUp') {
      event.preventDefault()
      if (rows.length === 0) return
      const prev = (activeIndex() - 1 + rows.length) % rows.length
      setActiveIndex(prev)
      const items = listEl?.querySelectorAll<HTMLElement>('.cmd-item')
      scrollIntoViewSafe(items?.[prev], { block: 'nearest' })
      return
    }

    if (event.key === 'Enter') {
      event.preventDefault()
      const current = rows[activeIndex()]
      if (current) executeEntry(current.entry)
    }
  }

  return (
    <Show when={presence.mounted()}>
      <div
        class="cmd-backdrop"
        data-motion="scrim"
        data-motion-state={presence.motionState()}
        onClick={() => props.onClose()}
      >
        <div
          ref={setDialogEl}
          class="cmd-dialog"
          role="dialog"
          aria-modal="true"
          aria-label="命令面板"
          inert={!props.open ? true : undefined}
          data-motion="elevate"
          data-motion-state={presence.motionState()}
          onClick={(event) => event.stopPropagation()}
          onKeyDown={handleDialogKeyDown}
        >
          <div class="cmd-input-wrap">
            <SearchIcon size={16} />
            <input
              ref={(el) => { inputEl = el }}
              type="text"
              aria-label="搜索命令或节点"
              placeholder="搜索页面、快捷操作或出口节点…"
              value={query()}
              onInput={(event) => {
                setQuery(event.currentTarget.value)
                setActiveIndex(0)
              }}
            />
            <span class="kbd-chip">ESC</span>
          </div>

          <div ref={(el) => { listEl = el }} class="cmd-list" role="listbox" aria-label="命令结果">
            <Show
              when={filteredRows().length > 0}
              fallback={<div class="cmd-empty">未找到匹配的命令或节点</div>}
            >
              <For each={filteredRows()} keyed={(row) => row.entry.id}>
                {(row, index) => (
                  <>
                    <Show when={row().showGroupTitle}>
                      <div class="cmd-group-title" role="presentation">{row().entry.group}</div>
                    </Show>
                    <button
                      type="button"
                      role="option"
                      aria-selected={activeIndex() === index() ? 'true' : 'false'}
                      class={['cmd-item', { active: activeIndex() === index() }]}
                      onMouseEnter={() => setActiveIndex(index())}
                      onClick={() => executeEntry(row().entry)}
                    >
                      <span class="picker-option-main">
                        <Show when={row().entry.icon}>
                          {(IconFn) => {
                            const Icon = IconFn()
                            return (
                              <span class="cmd-item-icon" aria-hidden="true">
                                <Icon size={13} />
                              </span>
                            )
                          }}
                        </Show>
                        <Show when={row().entry.activeDot}>
                          <span class="status-dot emerald" aria-hidden="true" />
                        </Show>
                        <Show when={row().entry.code}>
                          {(code) => <span class="region-pill" data-region={code()}>{code()}</span>}
                        </Show>
                        <span class="picker-trigger-label">{row().entry.label}</span>
                      </span>
                      <Show when={row().entry.badge}>
                        {(badge) => <span class="mono-tag">{badge()}</span>}
                      </Show>
                    </button>
                  </>
                )}
              </For>
            </Show>
          </div>

          <div class="cmd-footer" aria-hidden="true">
            <div class="cmd-footer-hints">
              <span class="cmd-footer-hint">
                <span class="kbd-chip">↑↓</span>
                <span>切换</span>
              </span>
              <span class="cmd-footer-hint">
                <span class="kbd-chip">↵</span>
                <span>执行</span>
              </span>
              <span class="cmd-footer-hint">
                <span class="kbd-chip">ESC</span>
                <span>关闭</span>
              </span>
            </div>
            <span class="num">{filteredRows().length} 项</span>
          </div>
        </div>
      </div>
    </Show>
  )
}
