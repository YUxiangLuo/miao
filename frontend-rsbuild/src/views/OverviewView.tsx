import { For, Show, createMemo, createSignal, createUniqueId } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { ICON } from '../tokens'
import { Button } from '../components/ui'
import { ConnectivityCheck } from '../components/ConnectivityCheck'
import { SelectPopover, cleanNodeDisplay, type SelectOption } from '../components/SelectPopover'
import { SiteMark } from '../components/connectionUi'
import {
  groupConnections,
  groupSpeed,
  isDirectOutbound,
  pathCountsForConnections,
} from '../components/connectionFilters'
import { buildTerminalRows, isSingleSeatRule, terminalModeLabel } from '../domain/terminals'
import { buildAccessPortRows } from '../domain/accessPorts'
import { classifyProxyRegion } from '../proxyRegions'
import {
  STRATEGY_OPTIONS,
  compactProtocolLabel,
  extractNodeMultiplier,
} from './NodesView'
import {
  formatBytes,
  formatDelay,
  formatDelayTime,
  formatSpeed,
  formatUptime,
  getDelayTone,
} from '../utils'
import type { NodeSelect, RouteMode } from '../types/api'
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
const CHART_HEIGHT = 84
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

type ActivityScope = 'targets' | 'devices'

export function OverviewView(props: OverviewViewProps): JSX.Element {
  const app = () => props.app
  const downGradId = createUniqueId()
  const [activityScope, setActivityScope] = createSignal<ActivityScope>('targets')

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
    const measuredAt = app().delayMeasuredAt()[raw]
    const tone = getDelayTone(delay)
    const testing = Boolean(app().testingNodes()[raw])
    return {
      raw,
      name: cleaned.name,
      regionCode,
      proto,
      mult,
      delay,
      measuredAt,
      tone,
      testing,
    }
  })

  const connections = createMemo(() => app().connectionsInfo().connections)
  const pathCounts = createMemo(() => pathCountsForConnections(connections()))
  const proxyRatio = createMemo(() => {
    const total = pathCounts().all
    if (total <= 0) return 0
    return Math.round((pathCounts().proxy / total) * 100)
  })

  const topDomains = createMemo(() => {
    const groups = groupConnections(connections())
    return [...groups]
      .sort(
        (a, b) =>
          groupSpeed(b) - groupSpeed(a)
          || (b.download + b.upload) - (a.download + a.upload)
          || a.domain.localeCompare(b.domain),
      )
      .slice(0, 4)
  })

  const chart = createMemo(() => buildTrafficChartGeometry(app().trafficHistory()))

  const terminalRows = createMemo(() => buildTerminalRows({
    terminals: app().terminals(),
    rules: app().rules(),
    connections: connections(),
  }))

  const topDevices = createMemo(() => (
    [...terminalRows()]
      .filter((row) => row.online || row.connectionCount > 0 || row.failClosed)
      .sort(
        (a, b) =>
          (b.downloadSpeed + b.uploadSpeed) - (a.downloadSpeed + a.uploadSpeed)
          || b.connectionCount - a.connectionCount
          || a.displayName.localeCompare(b.displayName),
      )
      .slice(0, 4)
  ))

  const effectiveActivityScope = createMemo<ActivityScope>(() => (
    activityScope() === 'devices' && terminalRows().length > 0 ? 'devices' : 'targets'
  ))

  const accessPortRows = createMemo(() => buildAccessPortRows({
    accessPorts: app().accessPorts(),
    nodes: app().nodes(),
    connections: connections(),
  }))

  const generalRules = createMemo(() => app().rules().filter((r) => !isSingleSeatRule(r)))

  const onlineDevices = createMemo(() => terminalRows().filter((r) => r.online).length)
  const failClosedSeats = createMemo(() => terminalRows().filter((r) => r.failClosed).length)
  const failClosedPorts = createMemo(() => accessPortRows().filter((r) => r.blocked).length)
  const skippedRules = createMemo(() => generalRules().filter((r) => r.skipped).length)
  const failedSubs = createMemo(() => app().subs().filter((s) => s.state === 'failed').length)
  const brokenDetours = createMemo(() => {
    const known = new Set(app().ruleNodeNames())
    return app().nodes().filter((n) => Boolean(n.detour) && !known.has(n.detour!)).length
  })
  const sourceAlertCount = createMemo(() => failedSubs() + brokenDetours())

  const currentVersion = createMemo(() => {
    const raw = app().versionInfo().current
    return raw ? `v${raw.replace(/^v/, '')}` : ''
  })

  const downSpeed = () => app().traffic().down ?? 0
  const upSpeed = () => app().traffic().up ?? 0
  const downloadTotal = () => Number(app().connectionsInfo().downloadTotal) || 0
  const uploadTotal = () => Number(app().connectionsInfo().uploadTotal) || 0

  return (
    <>
      <header class="workspace-topbar" data-tauri-drag-region="true">
        <div class="workspace-topbar-left">
          <h1 class="page-title">总览</h1>
        </div>
      </header>

      {props.banners}

      {/* Row 1: Primary Control Pair (Engine & Route Mode + Active Default Exit) */}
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
              <Show when={app().status().ready && app().status().pid != null}>
                <span class="overview-engine-meta mono">PID {app().status().pid}</span>
              </Show>
            </div>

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

          <div class="overview-mode-block">
            <div class="overview-mode-head">
              <span class="overview-field-label">分流模式</span>
              <span class="overview-mode-hint">
                {routeMode() === 'global'
                  ? '关闭内置内网与国内直连分流，仅保留自定义规则与独立端口，其余经默认出口转发'
                  : '按设备策略、自定义规则与国内直连智能分流'}
              </span>
            </div>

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
          </div>

          <div class="overview-panel-foot">
            <ConnectivityCheck
              status={app().status()}
              backendUnreachable={app().backendUnreachable()}
            />

            <button
              type="button"
              class="overview-inline-status"
              onClick={() => app().setActiveNav('settings')}
              title="前往系统设置管理 MCP 端点"
            >
              <span
                class={['status-dot', app().status().mcp ? 'emerald' : 'muted']}
                aria-hidden="true"
              />
              <span>MCP {app().status().mcp ? '已开启' : '未开启'}</span>
            </button>
          </div>
        </section>

        <section class="surface-box overview-panel overview-exit-card" aria-label="默认出口概览">
          <div class="overview-panel-head">
            <div class="overview-exit-heading">
              <h2 class="surface-title">默认出口</h2>
              <Show when={app().status().ready}>
                <span class="mono-tag">
                  {requestedSelect() === 'manual' ? '手动' : '自动优选'}
                </span>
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
                    </div>
                    <div class="overview-exit-sub">
                      <Show when={exit().proto}>
                        {(proto) => <span class="proto-badge">{proto()}</span>}
                      </Show>
                      <Show when={exit().mult}>
                        {(mult) => <span class="node-meta-mult">{mult()}</span>}
                      </Show>
                      <Show when={exit().measuredAt}>
                        {(ts) => (
                          <span class="overview-exit-time">
                            {formatDelayTime(ts())}
                          </span>
                        )}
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

          <div class="overview-panel-foot overview-exit-foot">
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

            <Show when={candidateCount() > 0}>
              <span class="overview-pool-count num">{candidateCount()} 个候选节点</span>
            </Show>
          </div>
        </section>
      </div>

      {/* Row 2: Live Throughput KPI Strip & 60s Dual-Channel Waveform */}
      <section class="surface-box overview-traffic-card" aria-label="实时流量与连接">
        <div class="overview-kpi-grid" role="group" aria-label="实时速率">
          <div class="overview-kpi">
            <span class="overview-kpi-label">实时下行</span>
            <span class={['overview-kpi-value', 'num', downSpeed() > 0 ? 'active' : 'zero']}>
              <span class="overview-speed-arrow down" aria-hidden="true">↓</span>
              <span>{formatSpeed(downSpeed())}</span>
            </span>
          </div>

          <div class="overview-kpi">
            <span class="overview-kpi-label">实时上行</span>
            <span class={['overview-kpi-value', 'num', upSpeed() > 0 ? 'active' : 'zero']}>
              <span class="overview-speed-arrow up" aria-hidden="true">↑</span>
              <span>{formatSpeed(upSpeed())}</span>
            </span>
          </div>

          <div class="overview-kpi">
            <span class="overview-kpi-label">累计流量</span>
            <div
              class={[
                'overview-kpi-totals',
                'num',
                downloadTotal() === 0 && uploadTotal() === 0 ? 'zero' : 'active',
              ]}
            >
              <span class="overview-kpi-total-item">
                <span class="overview-speed-arrow down" aria-hidden="true">↓</span>
                <span>{formatBytes(downloadTotal())}</span>
              </span>
              <span class="overview-kpi-total-item">
                <span class="overview-speed-arrow up" aria-hidden="true">↑</span>
                <span>{formatBytes(uploadTotal())}</span>
              </span>
            </div>
          </div>

          <div class="overview-kpi">
            <div class="overview-kpi-head">
              <span class="overview-kpi-label">活动连接</span>
              <Show when={app().status().ready && pathCounts().all > 0}>
                <span class="overview-kpi-sub num">
                  代理 {pathCounts().proxy} · 直连 {pathCounts().direct}
                </span>
              </Show>
            </div>
            <div class="overview-kpi-conn-row">
              <span
                class={[
                  'overview-kpi-value',
                  'num',
                  !app().status().ready || pathCounts().all === 0 ? 'zero' : 'active',
                ]}
              >
                {app().status().ready ? pathCounts().all : 0}
              </span>
              <Show when={app().status().ready && pathCounts().all > 0}>
                <div
                  class="conn-ratio-bar overview-ratio-bar"
                  title={`代理 ${pathCounts().proxy} 条 (${proxyRatio()}%) · 直连 ${pathCounts().direct} 条 (${100 - proxyRatio()}%)`}
                  aria-hidden="true"
                >
                  <div class="conn-ratio-proxy" style={{ width: `${proxyRatio()}%` }} />
                  <div class="conn-ratio-direct" style={{ width: `${100 - proxyRatio()}%` }} />
                </div>
              </Show>
            </div>
          </div>
        </div>

        <div class="overview-chart-wrap">
          <div class="overview-chart-meta">
            <div class="overview-chart-legend">
              <span class="overview-legend-item">
                <span class="overview-legend-swatch down" aria-hidden="true" />
                <span>下行</span>
              </span>
              <span class="overview-legend-item">
                <span class="overview-legend-swatch up" aria-hidden="true" />
                <span>上行</span>
              </span>
            </div>
            <span class="overview-chart-scale num">
              {app().status().ready && chart().hasPoints
                ? `近 60 秒 · 峰值 ${formatSpeed(chart().peak)}`
                : '近 60 秒实时速率趋势'}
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

      {/* Row 3: Active Traffic Targets / LAN Devices + Resource & Routing Health Summary */}
      <div class="overview-detail-grid">
        <section class="surface-box overview-activity-card" aria-label="实时活跃快照">
          <div class="surface-header overview-activity-header">
            <div class="surface-title-group">
              <h2 class="surface-title">
                {effectiveActivityScope() === 'devices' ? '活跃设备' : '活跃访问目标'}
              </h2>
              <Show when={terminalRows().length > 0}>
                <div class="seg-rail overview-activity-rail" role="group" aria-label="活跃快照维度">
                  <button
                    type="button"
                    class={['seg-btn', { active: effectiveActivityScope() === 'targets' }]}
                    aria-pressed={effectiveActivityScope() === 'targets' ? 'true' : 'false'}
                    onClick={() => setActivityScope('targets')}
                  >
                    目标
                  </button>
                  <button
                    type="button"
                    class={['seg-btn', { active: effectiveActivityScope() === 'devices' }]}
                    aria-pressed={effectiveActivityScope() === 'devices' ? 'true' : 'false'}
                    onClick={() => setActivityScope('devices')}
                  >
                    设备
                  </button>
                </div>
              </Show>
            </div>
            <button
              type="button"
              class="text-link"
              onClick={() => (
                effectiveActivityScope() === 'devices'
                  ? app().navigateToRouting('devices')
                  : app().setActiveNav('connections')
              )}
            >
              <span>查看全部</span>
              <ChevronRightIcon size={13} />
            </button>
          </div>

          <Show
            when={effectiveActivityScope() === 'targets'}
            fallback={
              <Show
                when={topDevices().length > 0}
                fallback={
                  <div class="overview-list-empty">
                    当前暂无活跃局域网设备。
                  </div>
                }
              >
                <div class="hairline-list">
                  <For each={topDevices()} keyed={(device) => device.ip}>
                    {(device) => {
                      const down = () => device().downloadSpeed
                      const up = () => device().uploadSpeed
                      const active = () => down() > 0 || up() > 0
                      const policyLabel = () => {
                        const row = device()
                        if (row.failClosed) return '节点不可用'
                        if (row.mode === 'dedicated' && row.target) {
                          return cleanNodeDisplay(row.target).name
                        }
                        return terminalModeLabel(row.mode)
                      }
                      const policyClass = () => {
                        const row = device()
                        if (row.failClosed) return 'danger'
                        if (row.mode === 'direct') return 'direct'
                        if (row.mode === 'block_overseas') return 'warning'
                        return 'proxy'
                      }
                      return (
                        <button
                          type="button"
                          class="hairline-row interactive overview-target-row"
                          onClick={() => app().navigateToRouting('devices')}
                        >
                          <div class="overview-target-lead">
                            <span class="overview-device-icon" aria-hidden="true">
                              <MonitorSmartphoneIcon size={15} />
                            </span>
                            <div class="overview-target-info">
                              <span class="overview-target-domain">{device().displayName}</span>
                              <span class="overview-target-sub mono">
                                {device().displayName !== device().ip
                                  ? `${device().ip}${device().connectionCount > 0 ? ` · ${device().connectionCount} 条连接` : ''}`
                                  : device().connectionCount > 0
                                    ? `${device().connectionCount} 条活动连接`
                                    : '局域网设备'}
                              </span>
                            </div>
                          </div>

                          <div class="overview-target-end">
                            <span class={['overview-outbound-chip', policyClass()]}>
                              {policyLabel()}
                            </span>
                            <div class={['overview-target-metric', 'num', { live: active() }]}>
                              <Show
                                when={active()}
                                fallback={<span>空闲</span>}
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
            }
          >
            <Show
              when={app().status().ready && topDomains().length > 0}
              fallback={
                <div class="overview-list-empty">
                  {app().status().ready
                    ? '当前暂无活动连接。'
                    : '启动服务后将在此实时聚合最活跃的访问目标。'}
                </div>
              }
            >
              <div class="hairline-list">
                <For each={topDomains()} keyed={(group) => group.id}>
                  {(group) => {
                    const direct = () => isDirectOutbound(group().outbound)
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
                              {group().count > 1 ? `${group().count} 条连接 · ` : ''}
                              {group().ruleLabel}
                            </span>
                          </div>
                        </div>

                        <div class="overview-target-end">
                          <span
                            class={[
                              'overview-outbound-chip',
                              direct() ? 'direct' : 'proxy',
                            ]}
                          >
                            {direct() ? '直连' : cleanedOut().name}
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
          </Show>
        </section>

        <section class="surface-box overview-health-card" aria-label="分流与资源概览">
          <div class="surface-header">
            <h2 class="surface-title">分流与资源概览</h2>
            <button
              type="button"
              class="text-link"
              onClick={() => app().setActiveNav('settings')}
            >
              <span>系统设置</span>
              <ChevronRightIcon size={13} />
            </button>
          </div>

          <div class="overview-stat-grid">
            <button
              type="button"
              class={['overview-stat-tile', { alert: sourceAlertCount() > 0 }]}
              onClick={() => app().navigateToNodes(sourceAlertCount() > 0 ? 'sources' : 'pool')}
            >
              <div class="overview-stat-top">
                <span class="overview-stat-label">
                  <GlobeIcon size={14} />
                  <span>代理节点</span>
                </span>
                <Show when={sourceAlertCount() > 0}>
                  <span class="status-dot crimson" aria-hidden="true" />
                </Show>
              </div>
              <strong class="overview-stat-val num">
                {candidateCount() > 0 ? candidateCount() : app().nodes().length}
              </strong>
              <span class={['overview-stat-sub', { danger: sourceAlertCount() > 0 }]}>
                {sourceAlertCount() > 0
                  ? `${sourceAlertCount()} 项节点源异常`
                  : `${app().subs().length} 订阅 · ${app().nodes().length} 手动`}
              </span>
            </button>

            <button
              type="button"
              class={['overview-stat-tile', { alert: failClosedSeats() > 0 }]}
              onClick={() => app().navigateToRouting('devices')}
            >
              <div class="overview-stat-top">
                <span class="overview-stat-label">
                  <MonitorSmartphoneIcon size={14} />
                  <span>局域网设备</span>
                </span>
                <Show when={failClosedSeats() > 0}>
                  <span class="status-dot crimson" aria-hidden="true" />
                </Show>
              </div>
              <strong class="overview-stat-val num">{terminalRows().length}</strong>
              <span class={['overview-stat-sub', { danger: failClosedSeats() > 0 }]}>
                {failClosedSeats() > 0
                  ? `${failClosedSeats()} 台节点不可用已阻断`
                  : onlineDevices() > 0
                    ? `${onlineDevices()} 台当前活跃`
                    : '暂无活跃设备'}
              </span>
            </button>

            <button
              type="button"
              class={['overview-stat-tile', { alert: failClosedPorts() > 0 }]}
              onClick={() => app().navigateToRouting('ports')}
            >
              <div class="overview-stat-top">
                <span class="overview-stat-label">
                  <NetworkIcon size={14} />
                  <span>独立代理端口</span>
                </span>
                <Show when={failClosedPorts() > 0}>
                  <span class="status-dot crimson" aria-hidden="true" />
                </Show>
              </div>
              <strong class="overview-stat-val num">{accessPortRows().length}</strong>
              <span class={['overview-stat-sub', { danger: failClosedPorts() > 0 }]}>
                {failClosedPorts() > 0
                  ? `${failClosedPorts()} 个端口已阻断`
                  : accessPortRows().length > 0
                    ? '监听正常'
                    : '尚未配置'}
              </span>
            </button>

            <button
              type="button"
              class={['overview-stat-tile', { alert: skippedRules() > 0 }]}
              onClick={() => app().navigateToRouting('rules')}
            >
              <div class="overview-stat-top">
                <span class="overview-stat-label">
                  <RouteIcon size={14} />
                  <span>自定义规则</span>
                </span>
                <Show when={skippedRules() > 0}>
                  <span class="status-dot crimson" aria-hidden="true" />
                </Show>
              </div>
              <strong class="overview-stat-val num">{generalRules().length}</strong>
              <span class={['overview-stat-sub', { danger: skippedRules() > 0 }]}>
                {skippedRules() > 0
                  ? `${skippedRules()} 条绑定节点失效`
                  : generalRules().length > 0
                    ? '按优先级生效'
                    : '使用默认分流'}
              </span>
            </button>
          </div>

          <div class="overview-health-foot">
            <div class="overview-sys-meta">
              <Show when={currentVersion()}>
                {(ver) => <span class="mono">{ver()}</span>}
              </Show>
              <Show when={app().status().platform}>
                {(plat) => <span class="overview-sys-sep">{plat()}</span>}
              </Show>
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

            <Show when={app().subs().length > 0}>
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
        </section>
      </div>
    </>
  )
}
