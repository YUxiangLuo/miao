import { For, Show, createMemo, createUniqueId } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { ICON } from '../tokens'
import { Button } from '../components/ui'
import { ConnectivityCheck } from '../components/ConnectivityCheck'
import { SelectPopover, cleanNodeDisplay, type SelectOption } from '../components/SelectPopover'
import { SiteMark } from '../components/connectionUi'
import {
  filterConnectionsByPath,
  groupConnections,
  groupSpeed,
} from '../components/connectionFilters'
import { buildTerminalRows, isSingleSeatRule, terminalModeLabel } from '../domain/terminals'
import { buildAccessPortRows, connectionAccessPortId } from '../domain/accessPorts'
import { classifyProxyRegion } from '../proxyRegions'
import {
  STRATEGY_OPTIONS,
  compactProtocolLabel,
  extractNodeMultiplier,
} from './NodesView'
import {
  formatBytes,
  formatDelay,
  formatSpeed,
  formatUptime,
  getDelayTone,
} from '../utils'
import type { RoutingTabKey } from '../hooks/useAppData'
import type { NodeSelect, RouteMode } from '../types/api'
import type { ConnectionGroup } from '../types/clash'
import { MAX_TRAFFIC_HISTORY, type TrafficSample } from '../hooks/useClash'
import type { useAppController } from '../hooks/useAppController'
import {
  ChevronRightIcon,
  GlobeIcon,
  LoaderCircleIcon,
  MonitorSmartphoneIcon,
  NetworkIcon,
  PlayIcon,
  RefreshCwIcon,
  RouteIcon,
  SquareIcon,
  ZapIcon,
} from '../components/icons'

type AppController = ReturnType<typeof useAppController>

export interface OverviewViewProps {
  app: AppController
  banners?: JSX.Element
}

const CHART_WIDTH = 600
const CHART_HEIGHT = 80
const CHART_TOP = 8
const CHART_BOTTOM = 6

export interface ChartGeometry {
  downLine: string
  downArea: string
  upLine: string
  lastDownPct?: number
  lastUpPct?: number
  peak: number
  hasPoints: boolean
}

export function buildTrafficChartGeometry(
  samples: readonly Pick<TrafficSample, 'up' | 'down'>[],
): ChartGeometry {
  if (samples.length === 0) {
    return { downLine: '', downArea: '', upLine: '', peak: 0, hasPoints: false }
  }

  let peak = 0
  for (const s of samples) {
    if (s.down > peak) peak = s.down
    if (s.up > peak) peak = s.up
  }

  if (samples.length < 2) {
    return { downLine: '', downArea: '', upLine: '', peak, hasPoints: true }
  }

  const scaleMax = Math.max(peak * 1.15, 1024)
  const plotHeight = CHART_HEIGHT - CHART_TOP - CHART_BOTTOM
  const baseY = CHART_HEIGHT - CHART_BOTTOM
  const toY = (value: number) => +(baseY - (Math.min(value, scaleMax) / scaleMax) * plotHeight).toFixed(2)

  const step = CHART_WIDTH / (MAX_TRAFFIC_HISTORY - 1)
  const downPts: Array<[number, number]> = []
  const upPts: Array<[number, number]> = []

  for (let i = 0; i < samples.length; i++) {
    const x = +(CHART_WIDTH - (samples.length - 1 - i) * step).toFixed(2)
    downPts.push([x, toY(samples[i].down)])
    upPts.push([x, toY(samples[i].up)])
  }

  const toLine = (pts: ReadonlyArray<[number, number]>) =>
    pts.map(([x, y], idx) => `${idx === 0 ? 'M' : 'L'}${x} ${y}`).join(' ')

  const downLine = toLine(downPts)
  const upLine = toLine(upPts)
  const firstX = downPts[0][0]
  const lastDown = downPts[downPts.length - 1]
  const lastUp = upPts[upPts.length - 1]
  const downArea = `${downLine} L${lastDown[0]} ${baseY} L${firstX} ${baseY} Z`

  return {
    downLine,
    downArea,
    upLine,
    lastDownPct: +((lastDown[1] / CHART_HEIGHT) * 100).toFixed(2),
    lastUpPct: +((lastUp[1] / CHART_HEIGHT) * 100).toFixed(2),
    peak,
    hasPoints: true,
  }
}

interface IsolationHighlightRow {
  key: string
  kind: 'port' | 'device'
  tab: RoutingTabKey
  title: string
  sub: string
  chipLabel: string
  chipTone: 'proxy' | 'warning' | 'danger'
  downSpeed: number
  upSpeed: number
  connectionCount: number
  blocked: boolean
  priority: number
}

export function OverviewView(props: OverviewViewProps): JSX.Element {
  const app = () => props.app
  const downGradId = createUniqueId()

  const statusTone = createMemo(() => {
    if (app().status().ready) return 'emerald pulse'
    if (app().status().initializing || app().status().running) return 'amber'
    return 'muted'
  })

  const statusText = createMemo(() => {
    if (app().status().ready) return '运行中'
    if (app().status().initializing || app().status().running) return '启动中'
    return '已停止'
  })

  const routeMode = createMemo<RouteMode>(() => app().status().route_mode)

  const switchRouteMode = (mode: RouteMode) => {
    if (mode === routeMode()) return
    app().handleOpenSetRouteModeConfirm(mode)
  }

  const requestedSelect = createMemo<NodeSelect>(
    () => app().status().requested_node_select || app().status().node_select || 'manual',
  )

  const multiplierOptions = createMemo<SelectOption[]>(() => [
    { value: '', label: '不限倍率' },
    ...app().status().multiplier_options.map((mult) => ({
      value: mult,
      label: `≤ ${mult}x`,
    })),
  ])

  const candidateCount = createMemo(() => app().primaryGroup()?.all?.length ?? 0)

  const currentExit = createMemo(() => {
    if (!app().status().ready) return null
    const raw = app().primaryGroup()?.now ?? ''
    if (!raw) return null
    const cleaned = cleanNodeDisplay(raw)
    const fallbackReg = classifyProxyRegion(raw)
    const regionCode = cleaned.code
      || (fallbackReg !== 'other' ? fallbackReg.toUpperCase() : null)
    const proto = compactProtocolLabel(app().nodeProtocols()[raw])
    const mult = extractNodeMultiplier(raw)
    const delay = app().delays()[raw]
    const tone = getDelayTone(delay)
    const testing = Boolean(app().testingNodes()[raw])
    return {
      raw,
      name: cleaned.name,
      regionCode,
      proto,
      mult,
      delay,
      tone,
      testing,
    }
  })

  // Overview strictly ignores direct traffic across all counts, lists, and device/port metrics.
  const proxyConnections = createMemo(() => (
    app().status().ready
      ? filterConnectionsByPath(app().connectionsInfo().connections, 'proxy')
      : []
  ))

  const proxyDomainGroups = createMemo(() => groupConnections(proxyConnections()))

  const topProxyDomains = createMemo(() => (
    [...proxyDomainGroups()]
      .sort(
        (a, b) =>
          groupSpeed(b) - groupSpeed(a)
          || (b.download + b.upload) - (a.download + a.upload)
          || a.domain.localeCompare(b.domain),
      )
      .slice(0, 5)
  ))

  const chart = createMemo(() => buildTrafficChartGeometry(app().trafficHistory()))

  const terminalRows = createMemo(() => buildTerminalRows({
    terminals: app().terminals(),
    rules: app().rules(),
    connections: proxyConnections(),
  }))

  const accessPortRows = createMemo(() => buildAccessPortRows({
    accessPorts: app().accessPorts(),
    nodes: app().nodes(),
    connections: proxyConnections(),
  }))

  const seatLabelByIp = createMemo(() => {
    const map = new Map<string, string>()
    for (const row of terminalRows()) {
      if (row.displayName && row.displayName !== row.ip) {
        map.set(row.ip, row.displayName)
      }
    }
    return map
  })

  const portLabelById = createMemo(() => {
    const map = new Map<string, string>()
    for (const row of accessPortRows()) {
      map.set(row.id, `${row.name} :${row.port}`)
    }
    return map
  })

  const describeProxyGroupSub = (group: ConnectionGroup): string => {
    const parts: string[] = []
    if (group.count > 1) parts.push(`${group.count} 条连接`)

    let sourceTag = ''
    for (const conn of group.connections) {
      const portId = connectionAccessPortId(conn)
      if (portId) {
        sourceTag = portLabelById().get(portId) || ''
        if (sourceTag) break
      }
      const srcIp = conn.metadata?.sourceIP?.trim()
      if (srcIp && seatLabelByIp().has(srcIp)) {
        sourceTag = seatLabelByIp().get(srcIp)!
        break
      }
    }

    if (sourceTag) {
      parts.push(sourceTag)
    } else if (group.ruleLabel && group.ruleLabel !== '-') {
      parts.push(group.ruleLabel)
    }
    return parts.join(' · ') || '默认代理'
  }

  const generalRules = createMemo(() => app().rules().filter((r) => !isSingleSeatRule(r)))
  const skippedRules = createMemo(() => generalRules().filter((r) => r.skipped).length)
  const failedSubs = createMemo(() => app().subs().filter((s) => s.state === 'failed').length)
  const refreshingSubs = createMemo(() => app().subs().filter((s) => s.state === 'refreshing').length)
  const brokenDetours = createMemo(() => {
    const known = new Set(app().ruleNodeNames())
    return app().nodes().filter((n) => Boolean(n.detour) && !known.has(n.detour!)).length
  })
  const sourceAlertCount = createMemo(() => failedSubs() + brokenDetours())

  const sourceSummarySub = createMemo(() => {
    if (sourceAlertCount() > 0) {
      const alerts: string[] = []
      if (failedSubs() > 0) alerts.push(`${failedSubs()} 个订阅拉取失败`)
      if (brokenDetours() > 0) alerts.push(`${brokenDetours()} 条前置跳板缺失`)
      return alerts.join(' · ')
    }
    if (refreshingSubs() > 0) {
      return `正在刷新订阅 (${refreshingSubs()}/${app().subs().length})…`
    }
    const parts: string[] = []
    if (app().subs().length > 0) parts.push(`${app().subs().length} 个订阅`)
    if (app().nodes().length > 0) parts.push(`${app().nodes().length} 个手动节点`)
    const pool = candidateCount()
    if (pool > 0) parts.push(`${pool} 个可用节点`)
    return parts.join(' · ') || '尚未添加订阅或节点'
  })

  const isolationHighlights = createMemo<IsolationHighlightRow[]>(() => {
    const items: IsolationHighlightRow[] = []

    for (const port of accessPortRows()) {
      items.push({
        key: `port:${port.id}`,
        kind: 'port',
        tab: 'ports',
        title: port.name,
        sub: `:${port.port}${port.connectionCount > 0 ? ` · ${port.connectionCount} 条代理连接` : ' · 独立端口'}`,
        chipLabel: port.blocked ? '已阻断' : cleanNodeDisplay(port.outbound).name,
        chipTone: port.blocked ? 'danger' : 'proxy',
        downSpeed: port.downloadSpeed,
        upSpeed: port.uploadSpeed,
        connectionCount: port.connectionCount,
        blocked: port.blocked,
        priority: port.blocked ? 3 : 2,
      })
    }

    for (const seat of terminalRows()) {
      // Skip pure-direct LAN seats on Overview; only surface isolated, blocked,
      // saved, or currently proxy-active LAN devices.
      if (seat.mode === 'direct') continue
      const isDedicatedOrBlocked = seat.failClosed || seat.mode === 'dedicated' || seat.mode === 'block_overseas'
      if (!isDedicatedOrBlocked && seat.connectionCount === 0 && !seat.hasSavedProfile) continue

      const chipLabel = seat.failClosed
        ? '已阻断'
        : seat.mode === 'dedicated' && seat.target
          ? cleanNodeDisplay(seat.target).name
          : terminalModeLabel(seat.mode)

      const chipTone: IsolationHighlightRow['chipTone'] = seat.failClosed
        ? 'danger'
        : seat.mode === 'block_overseas'
          ? 'warning'
          : 'proxy'

      const subParts: string[] = []
      if (seat.displayName !== seat.ip) subParts.push(seat.ip)
      if (seat.connectionCount > 0) subParts.push(`${seat.connectionCount} 条代理连接`)
      else if (subParts.length === 0) subParts.push('局域网设备')

      items.push({
        key: `seat:${seat.ip}`,
        kind: 'device',
        tab: 'devices',
        title: seat.displayName,
        sub: subParts.join(' · '),
        chipLabel,
        chipTone,
        downSpeed: seat.downloadSpeed,
        upSpeed: seat.uploadSpeed,
        connectionCount: seat.connectionCount,
        blocked: seat.failClosed,
        priority: seat.failClosed ? 3 : isDedicatedOrBlocked ? 2 : 1,
      })
    }

    return items
      .sort(
        (a, b) =>
          Number(b.blocked) - Number(a.blocked)
          || (b.downSpeed + b.upSpeed) - (a.downSpeed + a.upSpeed)
          || b.connectionCount - a.connectionCount
          || b.priority - a.priority
          || a.title.localeCompare(b.title),
      )
      .slice(0, 3)
  })

  const totalIsolatedCount = createMemo(() => (
    accessPortRows().length
    + terminalRows().filter((r) => r.mode !== 'direct').length
  ))

  const downSpeed = () => (app().status().ready ? (app().traffic().down ?? 0) : 0)
  const upSpeed = () => (app().status().ready ? (app().traffic().up ?? 0) : 0)
  const proxyDownloadTotal = () => (app().status().ready ? (app().traffic().downTotal ?? 0) : 0)
  const proxyUploadTotal = () => (app().status().ready ? (app().traffic().upTotal ?? 0) : 0)
  const activeProxyCount = () => proxyConnections().length

  return (
    <>
      <header class="workspace-topbar" data-tauri-drag-region="true">
        <div class="workspace-topbar-left">
          <h1 class="page-title">总览</h1>
        </div>
      </header>

      {props.banners}

      {/* Tier 1: Streamlined Control & Default Exit Pair (Clean Flat Surfaces) */}
      <div class="overview-hero-grid">
        <section class="surface-box overview-panel overview-engine-card" aria-label="运行控制与分流模式">
          <div class="overview-panel-head">
            <div class="overview-engine-status">
              <span class={['status-dot', statusTone()]} aria-hidden="true" />
              <h2 class="overview-engine-title">{statusText()}</h2>
              <Show when={app().status().ready && app().status().uptime_secs != null}>
                <span class="overview-engine-meta mono">
                  {formatUptime(app().status().uptime_secs)}
                </span>
              </Show>
            </div>

            <div class="overview-engine-actions">
              <ConnectivityCheck
                status={app().status()}
                backendUnreachable={app().backendUnreachable()}
              />

              <Show
                when={app().status().running || app().status().ready}
                fallback={
                  <Button
                    tone="primary"
                    size="sm"
                    icon={<PlayIcon size={ICON.xs} />}
                    disabled={app().status().initializing}
                    loading={app().pendingActions().has('startService') || app().status().initializing}
                    onClick={() => { void app().handleStartService() }}
                  >
                    启动服务
                  </Button>
                }
              >
                <Button
                  tone="secondary"
                  size="sm"
                  class="overview-stop-btn"
                  icon={<SquareIcon size={11} />}
                  loading={app().pendingActions().has('stopService')}
                  onClick={() => app().handleOpenStopServiceConfirm()}
                >
                  停止
                </Button>
              </Show>
            </div>
          </div>

          <div class="overview-mode-block">
            <div class="seg-rail full overview-mode-rail" role="group" aria-label="分流模式切换">
              <button
                type="button"
                class={['seg-btn', { active: routeMode() === 'rule' }]}
                aria-pressed={routeMode() === 'rule' ? 'true' : 'false'}
                disabled={app().pendingActions().has('routeMode')}
                onClick={() => switchRouteMode('rule')}
              >
                规则分流
              </button>
              <button
                type="button"
                class={[
                  'seg-btn',
                  {
                    active: routeMode() === 'global',
                    'is-global': routeMode() === 'global',
                  },
                ]}
                aria-pressed={routeMode() === 'global' ? 'true' : 'false'}
                disabled={app().pendingActions().has('routeMode')}
                onClick={() => switchRouteMode('global')}
              >
                全局代理
              </button>
            </div>

            <p class="overview-mode-caption">
              {routeMode() === 'global'
                ? '关闭内置国内直连分流，保留自定义规则与独立端口，其余流量经默认出口转发'
                : '国内与内网直连，其余流量按设备专席、自定义规则与默认出口智能分流'}
            </p>
          </div>
        </section>

        <section class="surface-box overview-panel overview-exit-card" aria-label="默认出口概览">
          <div class="overview-panel-head">
            <div class="overview-exit-heading">
              <h2 class="surface-title">默认出口</h2>
              <Show when={candidateCount() > 0}>
                <span class="overview-pool-count num">{candidateCount()} 个候选</span>
              </Show>
            </div>

            <button
              type="button"
              class="text-link"
              onClick={() => app().navigateToNodes('pool')}
            >
              <span>切换节点</span>
              <ChevronRightIcon size={13} />
            </button>
          </div>

          <div class="overview-exit-body">
            <Show
              when={currentExit()}
              fallback={
                <div class="overview-exit-empty">
                  <span>
                    {app().status().ready
                      ? '当前节点池为空，请先在节点源管理中添加订阅或节点。'
                      : '代理服务未运行，启动后将自动接入默认出口节点。'}
                  </span>
                </div>
              }
            >
              {(exit) => (
                <div class="overview-exit-hero">
                  <div class="overview-exit-main">
                    <div class="overview-exit-name-row">
                      <Show when={exit().regionCode}>
                        {(code) => <span class="region-pill">{code()}</span>}
                      </Show>
                      <span class="overview-exit-name" title={exit().name}>{exit().name}</span>
                      <Show when={exit().proto}>
                        {(proto) => <span class="proto-badge">{proto()}</span>}
                      </Show>
                      <Show when={exit().mult}>
                        {(mult) => <span class="node-meta-mult">{mult()}</span>}
                      </Show>
                    </div>
                  </div>

                  <button
                    type="button"
                    data-motion="tactile"
                    class={[
                      'node-card-probe',
                      'overview-exit-probe',
                      {
                        fast: !exit().testing && exit().tone === 'fast',
                        medium: !exit().testing && exit().tone === 'medium',
                        slow: !exit().testing && exit().tone === 'slow',
                        timeout: !exit().testing && exit().tone === 'timeout',
                        untested: !exit().testing && exit().delay == null,
                      },
                    ]}
                    disabled={exit().testing}
                    aria-label={`测速当前出口 ${exit().name}`}
                    title="点击重新测速当前出口"
                    onClick={() => app().handleTestDelay(exit().raw)}
                  >
                    <Show
                      when={!exit().testing}
                      fallback={
                        <>
                          <LoaderCircleIcon class="spin" size={12} />
                          <span>测速中</span>
                        </>
                      }
                    >
                      <Show
                        when={exit().delay != null}
                        fallback={
                          <>
                            <ZapIcon size={12} />
                            <span>测速</span>
                          </>
                        }
                      >
                        <span class="node-probe-dot" aria-hidden="true" />
                        <span>{formatDelay(exit().delay)}</span>
                      </Show>
                    </Show>
                  </button>
                </div>
              )}
            </Show>
          </div>

          <div class="overview-exit-controls">
            <div class="workbench-group tight">
              <SelectPopover
                ariaLabel="选路方式"
                size="sm"
                align="left"
                value={requestedSelect()}
                options={STRATEGY_OPTIONS}
                disabled={app().pendingActions().has('nodeSelect')}
                searchableThreshold={10}
                onChange={(val) => {
                  void app().handleSetNodeSelect(val as NodeSelect)
                }}
              />

              <Show when={requestedSelect() !== 'manual' && app().status().multiplier_options.length > 0}>
                <SelectPopover
                  ariaLabel="最高倍率限制"
                  size="sm"
                  align="right"
                  value={app().status().max_multiplier ?? ''}
                  options={multiplierOptions()}
                  disabled={app().pendingActions().has('maxMultiplier') || app().pendingActions().has('nodeSelect')}
                  searchableThreshold={12}
                  onChange={(val) => {
                    void app().handleSetMaxMultiplier(val === '' ? null : val)
                  }}
                />
              </Show>
            </div>
          </div>
        </section>
      </div>

      {/* Tier 2: Pure-Proxy Live Throughput & 60s Waveform (Direct Traffic Excluded) */}
      <section class="surface-box overview-traffic-card" aria-label="代理实时流量">
        <div class="overview-kpi-grid" role="group" aria-label="代理流量指标">
          <div class="overview-kpi">
            <span class="overview-kpi-label">代理下行</span>
            <span class={['overview-kpi-value', 'num', downSpeed() > 0 ? 'active' : 'zero']}>
              <span class="overview-speed-arrow down" aria-hidden="true">↓</span>
              <span>{formatSpeed(downSpeed())}</span>
            </span>
          </div>

          <div class="overview-kpi">
            <span class="overview-kpi-label">代理上行</span>
            <span class={['overview-kpi-value', 'num', upSpeed() > 0 ? 'active' : 'zero']}>
              <span class="overview-speed-arrow up" aria-hidden="true">↑</span>
              <span>{formatSpeed(upSpeed())}</span>
            </span>
          </div>

          <div class="overview-kpi">
            <span class="overview-kpi-label">本次累计代理</span>
            <div
              class={[
                'overview-kpi-totals',
                'num',
                proxyDownloadTotal() === 0 && proxyUploadTotal() === 0 ? 'zero' : 'active',
              ]}
            >
              <span class="overview-kpi-total-item">
                <span class="overview-speed-arrow down" aria-hidden="true">↓</span>
                <span>{formatBytes(proxyDownloadTotal())}</span>
              </span>
              <span class="overview-kpi-total-item">
                <span class="overview-speed-arrow up" aria-hidden="true">↑</span>
                <span>{formatBytes(proxyUploadTotal())}</span>
              </span>
            </div>
          </div>

          <div class="overview-kpi">
            <span class="overview-kpi-label">活跃代理连接</span>
            <span
              class={[
                'overview-kpi-value',
                'num',
                !app().status().ready || activeProxyCount() === 0 ? 'zero' : 'active',
              ]}
            >
              {activeProxyCount()}
            </span>
          </div>
        </div>

        <div class="overview-chart-wrap">
          <div class="overview-chart-meta">
            <div class="overview-chart-legend">
              <span class="overview-legend-item">
                <span class="overview-legend-swatch down" aria-hidden="true" />
                <span>代理下行</span>
              </span>
              <span class="overview-legend-item">
                <span class="overview-legend-swatch up" aria-hidden="true" />
                <span>代理上行</span>
              </span>
            </div>
            <span class="overview-chart-scale num">
              {app().status().ready && chart().hasPoints
                ? `近 60 秒 · 峰值 ${formatSpeed(chart().peak)}`
                : '近 60 秒代理速率趋势'}
            </span>
          </div>

          <div class="overview-chart-stage">
            <svg
              class="overview-chart-svg"
              viewBox={`0 0 ${CHART_WIDTH} ${CHART_HEIGHT}`}
              preserveAspectRatio="none"
              aria-hidden="true"
            >
              <defs>
                <linearGradient id={downGradId} x1="0" y1="0" x2="0" y2="1">
                  <stop offset="0%" stop-color="var(--color-traffic-down)" stop-opacity="0.16" />
                  <stop offset="100%" stop-color="var(--color-traffic-down)" stop-opacity="0.01" />
                </linearGradient>
              </defs>
              <line
                x1="0"
                y1={CHART_TOP}
                x2={CHART_WIDTH}
                y2={CHART_TOP}
                class="overview-chart-grid"
                vector-effect="non-scaling-stroke"
              />
              <line
                x1="0"
                y1={Math.round((CHART_TOP + (CHART_HEIGHT - CHART_BOTTOM)) / 2)}
                x2={CHART_WIDTH}
                y2={Math.round((CHART_TOP + (CHART_HEIGHT - CHART_BOTTOM)) / 2)}
                class="overview-chart-grid"
                vector-effect="non-scaling-stroke"
              />
              <line
                x1="0"
                y1={CHART_HEIGHT - CHART_BOTTOM}
                x2={CHART_WIDTH}
                y2={CHART_HEIGHT - CHART_BOTTOM}
                class="overview-chart-baseline"
                vector-effect="non-scaling-stroke"
              />
              <Show when={chart().downArea}>
                <path d={chart().downArea} fill={`url(#${downGradId})`} />
                <path
                  d={chart().downLine}
                  fill="none"
                  class="overview-chart-line down"
                  vector-effect="non-scaling-stroke"
                />
                <path
                  d={chart().upLine}
                  fill="none"
                  class="overview-chart-line up"
                  vector-effect="non-scaling-stroke"
                />
              </Show>
            </svg>

            <Show when={chart().lastDownPct != null}>
              <span
                class="overview-chart-dot down"
                style={{ top: `${chart().lastDownPct}%` }}
                aria-hidden="true"
              />
            </Show>
            <Show when={chart().lastUpPct != null}>
              <span
                class="overview-chart-dot up"
                style={{ top: `${chart().lastUpPct}%` }}
                aria-hidden="true"
              />
            </Show>

            <Show when={!app().status().ready || !chart().downArea}>
              <div class="overview-chart-empty">
                {app().status().ready ? '正在采样实时流量趋势…' : '服务未运行'}
              </div>
            </Show>
          </div>
        </div>
      </section>

      {/* Tier 3: Active Proxy Destinations + Isolation & Source Operations */}
      <div class="overview-detail-grid">
        <section class="surface-box overview-activity-card" aria-label="活跃代理目标">
          <div class="surface-header overview-section-header">
            <div class="surface-title-group">
              <h2 class="surface-title">活跃代理目标</h2>
              <Show when={app().status().ready && proxyDomainGroups().length > 0}>
                <span class="mono-tag num">{proxyDomainGroups().length}</span>
              </Show>
            </div>
            <button
              type="button"
              class="text-link"
              onClick={() => app().setActiveNav('connections')}
            >
              <span>全部连接</span>
              <ChevronRightIcon size={13} />
            </button>
          </div>

          <Show
            when={app().status().ready && topProxyDomains().length > 0}
            fallback={
              <div class="overview-list-empty">
                {app().status().ready
                  ? '当前暂无活跃代理连接。'
                  : '启动服务后将在此实时聚合走代理的访问目标。'}
              </div>
            }
          >
            <div class="hairline-list">
              <For each={topProxyDomains()} keyed={(group) => group.id}>
                {(group) => {
                  const cleanedOut = () => cleanNodeDisplay(group().outbound)
                  const down = () => group().downloadSpeed
                  const up = () => group().uploadSpeed
                  const speed = () => groupSpeed(group())
                  return (
                    <button
                      type="button"
                      class="hairline-row interactive overview-target-row"
                      onClick={() => app().setActiveNav('connections')}
                    >
                      <div class="overview-target-lead">
                        <SiteMark domain={group().domain} />
                        <div class="overview-target-info">
                          <span class="overview-target-domain">{group().domain}</span>
                          <span class="overview-target-sub">
                            {describeProxyGroupSub(group())}
                          </span>
                        </div>
                      </div>

                      <div class="overview-target-end">
                        <span class="overview-outbound-chip proxy">
                          {cleanedOut().name}
                        </span>
                        <div class={['overview-target-metric', 'num', { live: speed() > 0 }]}>
                          <Show
                            when={speed() > 0}
                            fallback={<span>{formatBytes(group().download + group().upload)}</span>}
                          >
                            <Show when={down() > 0}>
                              <span>
                                <span class="overview-speed-arrow down" aria-hidden="true">↓</span> {formatSpeed(down())}
                              </span>
                            </Show>
                            <Show when={up() > 0}>
                              <span class={down() > 0 ? 'overview-target-metric-sub' : undefined}>
                                <span class="overview-speed-arrow up" aria-hidden="true">↑</span> {formatSpeed(up())}
                              </span>
                            </Show>
                          </Show>
                        </div>
                      </div>
                    </button>
                  )
                }}
              </For>
            </div>
          </Show>
        </section>

        <section class="surface-box overview-routing-card" aria-label="分流隔离与节点源">
          <div class="surface-header overview-section-header">
            <div class="surface-title-group">
              <h2 class="surface-title">分流隔离与节点源</h2>
              <Show when={app().versionInfo().has_update && app().versionInfo().latest}>
                {(latest) => (
                  <button
                    type="button"
                    class="overview-update-pill"
                    onClick={() => app().setActiveNav('settings')}
                  >
                    新版本 {latest()}
                  </button>
                )}
              </Show>
            </div>
            <button
              type="button"
              class="text-link"
              onClick={() => app().navigateToRouting()}
            >
              <span>管理分流</span>
              <ChevronRightIcon size={13} />
            </button>
          </div>

          <div class="hairline-list overview-ops-list">
            {/* Row 1: Node Sources & Subscription Health */}
            <div class="hairline-row overview-ops-split-row">
              <button
                type="button"
                class="overview-ops-hit"
                onClick={() => app().navigateToNodes('sources')}
              >
                <div class="overview-target-lead">
                  <span
                    class={['overview-row-icon', { alert: sourceAlertCount() > 0 }]}
                    aria-hidden="true"
                  >
                    <GlobeIcon size={15} />
                  </span>
                  <div class="overview-target-info">
                    <span class="overview-target-domain">节点源管理</span>
                    <span class={['overview-target-sub', { danger: sourceAlertCount() > 0 }]}>
                      {sourceSummarySub()}
                    </span>
                  </div>
                </div>

                <Show when={sourceAlertCount() > 0}>
                  <span class="overview-outbound-chip danger">
                    {sourceAlertCount()} 项异常
                  </span>
                </Show>
              </button>

              <Show
                when={app().subs().length > 0}
                fallback={
                  <button
                    type="button"
                    class="icon-button subtle"
                    aria-label="前往节点源管理"
                    onClick={() => app().navigateToNodes('sources')}
                  >
                    <ChevronRightIcon size={14} />
                  </button>
                }
              >
                <Button
                  tone="ghost"
                  size="sm"
                  class="overview-refresh-btn"
                  icon={<RefreshCwIcon size={12} />}
                  loading={app().pendingActions().has('refreshSubs')}
                  onClick={app().handleOpenRefreshSubscriptionsConfirm}
                >
                  刷新订阅
                </Button>
              </Show>
            </div>

            {/* Dynamic Rows: Dedicated Ports & Isolated / Active Proxy LAN Devices */}
            <Show
              when={isolationHighlights().length > 0}
              fallback={
                <button
                  type="button"
                  class="hairline-row interactive overview-target-row"
                  onClick={() => app().navigateToRouting()}
                >
                  <div class="overview-target-lead">
                    <span class="overview-row-icon" aria-hidden="true">
                      <MonitorSmartphoneIcon size={15} />
                    </span>
                    <div class="overview-target-info">
                      <span class="overview-target-domain">设备与独立端口隔离</span>
                      <span class="overview-target-sub">
                        {totalIsolatedCount() > 0
                          ? `已发现 ${totalIsolatedCount()} 项终端或端口，点击配置静态出口`
                          : '按局域网设备 IP 或独立端口分配固定代理出口'}
                      </span>
                    </div>
                  </div>
                  <div class="overview-target-end">
                    <ChevronRightIcon size={14} class="overview-row-chevron" />
                  </div>
                </button>
              }
            >
              <For each={isolationHighlights()} keyed={(item) => item.key}>
                {(item) => {
                  const active = () => item().downSpeed > 0 || item().upSpeed > 0
                  return (
                    <button
                      type="button"
                      class="hairline-row interactive overview-target-row"
                      onClick={() => app().navigateToRouting(item().tab)}
                    >
                      <div class="overview-target-lead">
                        <span
                          class={['overview-row-icon', { alert: item().blocked }]}
                          aria-hidden="true"
                        >
                          <Show
                            when={item().kind === 'port'}
                            fallback={<MonitorSmartphoneIcon size={15} />}
                          >
                            <NetworkIcon size={15} />
                          </Show>
                        </span>
                        <div class="overview-target-info">
                          <span class="overview-target-domain">{item().title}</span>
                          <span class={['overview-target-sub', 'mono', { danger: item().blocked }]}>
                            {item().sub}
                          </span>
                        </div>
                      </div>

                      <div class="overview-target-end">
                        <span class={['overview-outbound-chip', item().chipTone]}>
                          {item().chipLabel}
                        </span>
                        <Show when={active()}>
                          <div class="overview-target-metric num live">
                            <Show when={item().downSpeed > 0}>
                              <span>
                                <span class="overview-speed-arrow down" aria-hidden="true">↓</span> {formatSpeed(item().downSpeed)}
                              </span>
                            </Show>
                            <Show when={item().upSpeed > 0}>
                              <span class={item().downSpeed > 0 ? 'overview-target-metric-sub' : undefined}>
                                <span class="overview-speed-arrow up" aria-hidden="true">↑</span> {formatSpeed(item().upSpeed)}
                              </span>
                            </Show>
                          </div>
                        </Show>
                      </div>
                    </button>
                  )
                }}
              </For>
            </Show>

            {/* Final Row: Custom Routing Rules Summary */}
            <button
              type="button"
              class="hairline-row interactive overview-target-row"
              onClick={() => app().navigateToRouting('rules')}
            >
              <div class="overview-target-lead">
                <span
                  class={['overview-row-icon', { alert: skippedRules() > 0 }]}
                  aria-hidden="true"
                >
                  <RouteIcon size={15} />
                </span>
                <div class="overview-target-info">
                  <span class="overview-target-domain">自定义分流规则</span>
                  <span class={['overview-target-sub', { danger: skippedRules() > 0 }]}>
                    {skippedRules() > 0
                      ? `${skippedRules()} 条规则因绑定节点不可用已阻断`
                      : generalRules().length > 0
                        ? `${generalRules().length} 条规则按优先级生效`
                        : '按默认分流策略转发'}
                  </span>
                </div>
              </div>

              <div class="overview-target-end">
                <Show
                  when={skippedRules() > 0}
                  fallback={
                    <>
                      <Show when={generalRules().length > 0}>
                        <span class="mono-tag num">{generalRules().length} 条</span>
                      </Show>
                      <ChevronRightIcon size={14} class="overview-row-chevron" />
                    </>
                  }
                >
                  <span class="overview-outbound-chip danger">已阻断</span>
                </Show>
              </div>
            </button>
          </div>
        </section>
      </div>
    </>
  )
}
