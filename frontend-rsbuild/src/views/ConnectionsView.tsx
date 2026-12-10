import { Show, createMemo, createSignal } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { ICON } from '../tokens'
import { ConnectivityCheck } from '../components/ConnectivityCheck'
import { VirtualConnections } from '../components/VirtualConnections'
import { SelectPopover, cleanNodeDisplay, type SelectOption } from '../components/SelectPopover'
import {
  connectionOutbound,
  filterConnectionsByPath,
  pathCountsForConnections,
  sortConnections,
  splitConnectionStats,
} from '../components/connectionFilters'
import { connectionDomain } from '../components/siteIcons'
import { buildTerminalRows } from '../domain/terminals'
import { buildAccessPortRows, connectionAccessPortId } from '../domain/accessPorts'
import { formatSpeed } from '../utils'
import type { useAppController } from '../hooks/useAppController'
import { SearchIcon } from '../components/icons'

type AppController = ReturnType<typeof useAppController>

export function ConnectionsView(props: { app: AppController; banners?: JSX.Element }) {
  const app = () => props.app

  const [pathFilter, setPathFilter] = createSignal<'all' | 'proxy' | 'direct'>('all')
  const [seatFilter, setSeatFilter] = createSignal('')
  const [portFilter, setPortFilter] = createSignal('')
  const [keyword, setKeyword] = createSignal('')

  const connections = createMemo(() => app().connectionsInfo().connections)
  const counts = createMemo(() => pathCountsForConnections(connections()))
  const splitStats = createMemo(() => splitConnectionStats(connections()))

  const terminalRows = createMemo(() => buildTerminalRows({
    terminals: app().terminals(),
    rules: app().rules(),
    connections: connections(),
  }))

  const accessPortRows = createMemo(() => buildAccessPortRows({
    accessPorts: app().accessPorts(),
    nodes: app().nodes(),
    connections: connections(),
  }))

  const seatOptions = createMemo<SelectOption[]>(() => [
    { value: '', label: '全部来源设备' },
    ...terminalRows().map((row) => ({
      value: row.ip,
      label: row.displayName !== row.ip ? `${row.displayName} (${row.ip})` : row.ip,
      badge: row.connectionCount > 0 ? `${row.connectionCount}` : undefined,
      tone: row.failClosed
        ? ('crimson' as const)
        : row.online
          ? ('emerald' as const)
          : ('default' as const),
    })),
  ])

  const portOptions = createMemo<SelectOption[]>(() => [
    { value: '', label: '全部独立端口' },
    ...accessPortRows().map((port) => ({
      value: port.id,
      label: `${port.name} (:${port.port})`,
      badge: port.connectionCount > 0 ? `${port.connectionCount}` : undefined,
      tone: port.blocked ? ('crimson' as const) : ('emerald' as const),
    })),
  ])

  const seatLabels = createMemo<Record<string, string>>(() => {
    const map: Record<string, string> = {}
    for (const row of terminalRows()) {
      map[row.ip] = row.hasSavedProfile || row.dhcpHostname
        ? `${row.displayName} (${row.ip})`
        : row.ip
    }
    return map
  })

  const portLabels = createMemo<Record<string, string>>(() => {
    const map: Record<string, string> = {}
    for (const port of accessPortRows()) {
      map[port.id] = `${port.name} (:${port.port})`
    }
    return map
  })

  const filteredConnections = createMemo(() => {
    let list = filterConnectionsByPath(connections(), pathFilter())
    const seat = seatFilter()
    if (seat) {
      list = list.filter((c) => c.metadata?.sourceIP === seat)
    }
    const portId = portFilter()
    if (portId) {
      list = list.filter((c) => connectionAccessPortId(c) === portId)
    }
    const q = keyword().trim().toLowerCase()
    if (q) {
      list = list.filter((c) => {
        const domain = connectionDomain(c).toLowerCase()
        const rawOut = connectionOutbound(c)
        const out = rawOut.toLowerCase()
        const cleanOut = cleanNodeDisplay(rawOut).name.toLowerCase()
        const src = (c.metadata?.sourceIP || '').toLowerCase()
        const rule = `${c.rule || ''} ${c.rulePayload || ''}`.toLowerCase()
        return (
          domain.includes(q)
          || out.includes(q)
          || cleanOut.includes(q)
          || src.includes(q)
          || rule.includes(q)
        )
      })
    }
    return sortConnections(list)
  })

  const filterKey = createMemo(() => `${pathFilter()}|${seatFilter()}|${portFilter()}|${keyword()}`)
  const proxyRatio = createMemo(() => {
    const total = counts().all
    if (total <= 0) return 0
    return Math.round((counts().proxy / total) * 100)
  })

  return (
    <>
      <header class="workspace-topbar" data-tauri-drag-region="true">
        <div class="workspace-topbar-left">
          <h1 class="page-title">实时连接</h1>
          <Show when={app().status().ready}>
            <div class="conn-telemetry-strip">
              <span class="conn-metric-pill">
                <span class="status-dot cobalt" aria-hidden="true" />
                <span>代理</span>
                <strong>↓ {formatSpeed(splitStats().proxy.downloadSpeed)}</strong>
              </span>
              <span class="conn-metric-pill">
                <span class="status-dot emerald" aria-hidden="true" />
                <span>直连</span>
                <strong>↓ {formatSpeed(splitStats().direct.downloadSpeed)}</strong>
              </span>
              <Show when={counts().all > 0}>
                <div
                  class="conn-ratio-bar"
                  title={`代理 ${counts().proxy} 条 (${proxyRatio()}%) · 直连 ${counts().direct} 条 (${100 - proxyRatio()}%)`}
                  aria-hidden="true"
                >
                  <div class="conn-ratio-proxy" style={{ width: `${proxyRatio()}%` }} />
                  <div class="conn-ratio-direct" style={{ width: `${100 - proxyRatio()}%` }} />
                </div>
              </Show>
            </div>
          </Show>
        </div>
      </header>

      {props.banners}

      <section
        class="surface-box connections-workbench workspace-workbench"
        aria-label="实时连接列表"
      >
        <div class="workbench-head">
          <div class="workbench-bar">
            <div class="workbench-group">
              <div class="seg-rail" role="group" aria-label="出口通道筛选">
                <button
                  type="button"
                  class={['seg-btn', { active: pathFilter() === 'all' }]}
                  aria-pressed={pathFilter() === 'all' ? 'true' : 'false'}
                  onClick={() => setPathFilter('all')}
                >
                  全部 <span class="num">({counts().all})</span>
                </button>
                <button
                  type="button"
                  class={['seg-btn', { active: pathFilter() === 'proxy' }]}
                  aria-pressed={pathFilter() === 'proxy' ? 'true' : 'false'}
                  onClick={() => setPathFilter('proxy')}
                >
                  代理 <span class="num">({counts().proxy})</span>
                </button>
                <button
                  type="button"
                  class={['seg-btn', { active: pathFilter() === 'direct' }]}
                  aria-pressed={pathFilter() === 'direct' ? 'true' : 'false'}
                  onClick={() => setPathFilter('direct')}
                >
                  直连 <span class="num">({counts().direct})</span>
                </button>
              </div>

              <Show when={terminalRows().length > 0}>
                <SelectPopover
                  ariaLabel="按来源设备筛选"
                  size="sm"
                  align="left"
                  value={seatFilter()}
                  options={seatOptions()}
                  searchPlaceholder="搜索设备名称或 IP…"
                  onChange={setSeatFilter}
                />
              </Show>

              <Show when={accessPortRows().length > 0}>
                <SelectPopover
                  ariaLabel="按独立端口筛选"
                  size="sm"
                  align="left"
                  value={portFilter()}
                  options={portOptions()}
                  searchPlaceholder="搜索端口名…"
                  onChange={setPortFilter}
                />
              </Show>
            </div>

            <div class="workbench-group">
              <div class="studio-search">
                <SearchIcon size={ICON.sm} />
                <input
                  type="search"
                  aria-label="搜索实时连接"
                  placeholder="搜索域名、IP、进程或节点…"
                  value={keyword()}
                  onInput={(e) => setKeyword(e.currentTarget.value)}
                />
              </div>

              <ConnectivityCheck
                status={app().status()}
                backendUnreachable={app().backendUnreachable()}
              />
            </div>
          </div>
        </div>

        <div class="connections-workbench-body">
          <Show
            when={app().status().ready}
            fallback={
              <div class="empty-state">
                代理服务当前未运行，启动服务后可在此查看实时连接。
              </div>
            }
          >
            <Show
              when={filteredConnections().length > 0}
              fallback={
                <div class="empty-state">
                  当前筛选条件下暂无活动连接。
                </div>
              }
            >
              <div class="conn-table-head" role="presentation">
                <span aria-hidden="true" />
                <span>目标主机与规则</span>
                <span>命中出口</span>
                <span class="grid-col-right">实时速率</span>
                <span class="grid-col-right">累计流量</span>
              </div>
              <VirtualConnections
                connections={filteredConnections()}
                filterKey={filterKey()}
                seatLabels={seatLabels()}
                portLabels={portLabels()}
              />
            </Show>
          </Show>
        </div>
      </section>
    </>
  )
}
