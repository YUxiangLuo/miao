import { For, Show, createMemo, createProjection, createSignal, flush } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { ICON } from '../tokens'
import { flashSurface, flipElements, usePresence } from '../motion'
import { Button, ProgressBar } from '../components/ui'
import { SelectPopover, cleanNodeDisplay, type SelectOption } from '../components/SelectPopover'
import { buildProxyRegionBuckets, classifyProxyRegion, type ProxyRegionId } from '../proxyRegions'
import {
  formatDelay,
  formatSubscriptionError,
  getDelayTone,
  maskSubscription,
} from '../utils'
import { buildDedicatedLines } from '../domain/lines'
import type { NodeSelect, SubStatus, SubscriptionFailureKind, VergeImportItem } from '../types/api'
import type { useAppController } from '../hooks/useAppController'
import {
  CheckIcon,
  ClockIcon,
  DownloadIcon,
  ListFilterIcon,
  ListPlusIcon,
  LoaderCircleIcon,
  PlayIcon,
  PlusIcon,
  RefreshCwIcon,
  RocketIcon,
  SearchIcon,
  SquareIcon,
  Trash2Icon,
  ZapIcon,
} from '../components/icons'

type AppController = ReturnType<typeof useAppController>
type NodeSortMode = 'default' | 'latency'

export interface NodesViewProps {
  app: AppController
  banners?: JSX.Element
  onInspectSub: (sub: SubStatus) => void
  onOpenSchedule: () => void
}

export const STRATEGY_OPTIONS: SelectOption[] = [
  { value: 'manual', label: '手动选择' },
  { value: 'fastest_hk', label: '自动优选 · 香港 (HK)' },
  { value: 'fastest_jp', label: '自动优选 · 日本 (JP)' },
  { value: 'fastest_sg', label: '自动优选 · 新加坡 (SG)' },
  { value: 'fastest_us', label: '自动优选 · 美国 (US)' },
  { value: 'fastest_tw', label: '自动优选 · 台湾 (TW)' },
]

const REGION_LABELS: Record<ProxyRegionId, string> = {
  all: '全部',
  hk: 'HK',
  jp: 'JP',
  sg: 'SG',
  us: 'US',
  tw: 'TW',
  eu: 'EU',
  other: '其他',
}

const COMPACT_PROTOCOLS: Record<string, string> = {
  hysteria2: 'Hy2',
  hy2: 'Hy2',
  shadowsocks: 'SS',
  ss: 'SS',
  vless: 'VLESS',
  vmess: 'VMess',
  trojan: 'Trojan',
  anytls: 'AnyTLS',
  socks: 'SOCKS5',
  socks5: 'SOCKS5',
  tuic: 'TUIC',
  wireguard: 'WG',
}

const MULTIPLIER_RE = /(?:\b(\d+(?:\.\d+)?)\s*(?:[xX×]|倍(?:率)?)(?![a-zA-Z0-9]))|(?:(?:×|倍率[:：\s]*)(\d+(?:\.\d+)?)(?![a-zA-Z0-9.]))/u

export function compactProtocolLabel(rawType: string | undefined): string | null {
  if (!rawType) return null
  const key = rawType.trim().toLowerCase()
  if (!key) return null
  return COMPACT_PROTOCOLS[key] || rawType.trim()
}

export function extractNodeMultiplier(rawName: string): string | null {
  const match = MULTIPLIER_RE.exec(rawName)
  const rawNum = match?.[1] || match?.[2]
  if (!rawNum) return null
  const parsed = Number.parseFloat(rawNum)
  if (!Number.isFinite(parsed) || parsed <= 0 || parsed > 99) return null
  return `${rawNum}x`
}

function fallbackRegionCode(rawName: string, cleanedCode: string | null): string | null {
  if (cleanedCode) return cleanedCode
  const bucket = classifyProxyRegion(rawName)
  if (bucket === 'other') return null
  return bucket.toUpperCase()
}

function multiplierTone(multLabel: string): 'high' | 'low' | 'normal' {
  const n = Number.parseFloat(multLabel)
  if (!Number.isFinite(n)) return 'normal'
  if (n > 1) return 'high'
  if (n < 1) return 'low'
  return 'normal'
}

function subStatusBadge(sub: SubStatus): { tone: 'emerald' | 'cobalt' | 'crimson' | 'amber'; label: string } {
  if (sub.state === 'refreshing') return { tone: 'cobalt', label: '刷新中' }
  if (sub.state === 'failed') return { tone: 'crimson', label: '拉取失败' }
  if (sub.state === 'pending') return { tone: 'amber', label: '待拉取' }
  return { tone: 'emerald', label: '已就绪' }
}

const SUB_FAILURE_KIND_LABELS: Record<SubscriptionFailureKind, string> = {
  http: 'HTTP 响应异常',
  timeout: '请求超时',
  network: '网络连接失败',
  parse: '内容解析失败',
}

export function formatSubStateText(sub: SubStatus): string {
  const enabledCount = Math.max(0, sub.node_count - sub.disabled_count)
  if (sub.state === 'refreshing') return '正在拉取更新…'
  if (sub.state === 'failed') {
    if (sub.node_count > 0) {
      return sub.disabled_count > 0
        ? `缓存 ${enabledCount} / ${sub.node_count} 节点`
        : `缓存 ${sub.node_count} 个节点`
    }
    return sub.failure_kind ? SUB_FAILURE_KIND_LABELS[sub.failure_kind] : '暂无可用节点'
  }
  if (sub.state === 'pending') return '等待首次拉取'
  if (sub.disabled_count > 0) {
    return `启用 ${enabledCount} / 共 ${sub.node_count} 节点`
  }
  return `共 ${sub.node_count} 个节点`
}

export function NodesView(props: NodesViewProps) {
  const app = () => props.app

  const [subUrl, setSubUrl] = createSignal('')
  const [addingSubOpen, setAddingSubOpen] = createSignal(false)
  const [vergeItems, setVergeItems] = createSignal<VergeImportItem[] | null>(null)
  const [scanningVerge, setScanningVerge] = createSignal(false)
  const [region, setRegion] = createSignal<ProxyRegionId>('all')
  const [query, setQuery] = createSignal('')
  const [sortBy, setSortBy] = createSignal<NodeSortMode>('default')
  const [listScrolled, setListScrolled] = createSignal(false)
  const [progressEl, setProgressEl] = createSignal<HTMLElement | null>(null)
  let matrixEl: HTMLDivElement | undefined
  let scrollBodyEl: HTMLDivElement | undefined

  const tab = () => app().nodesTab()

  const manualLines = createMemo(() => buildDedicatedLines({
    nodes: app().nodes(),
    rules: app().rules(),
    accessPorts: app().accessPorts(),
    availableTargetNames: app().ruleNodeNames(),
    delays: app().delays(),
    testingNodes: app().testingNodes(),
  }))

  const sourceTotalCount = createMemo(() => app().subs().length + manualLines().length)
  const sourceAlertCount = createMemo(() => (
    app().subs().filter((sub) => sub.state === 'failed').length
    + manualLines().filter((row) => !row.relayExists).length
  ))

  const requestedSelect = createMemo<NodeSelect>(
    () => app().status().requested_node_select || app().status().node_select || 'manual',
  )
  const isManual = createMemo(
    () => requestedSelect() === 'manual' && app().status().node_select === 'manual',
  )

  const candidateNodes = createMemo(() => app().primaryGroup()?.all ?? [])
  const currentNode = createMemo(() => app().primaryGroup()?.now ?? '')
  const currentNodeMeta = createMemo(() => {
    const raw = currentNode()
    if (!raw) return null
    const cleaned = cleanNodeDisplay(raw)
    const regionCode = fallbackRegionCode(raw, cleaned.code)
    const proto = compactProtocolLabel(app().nodeProtocols()[raw])
    const delay = app().delays()[raw]
    const tone = getDelayTone(delay)
    return {
      raw,
      name: cleaned.name,
      regionCode,
      proto,
      protoKey: proto ? proto.toLowerCase() : null,
      delay,
      tone,
      testing: Boolean(app().testingNodes()[raw]),
    }
  })

  let prevSelectedNode = ''
  const selectedNodeMap = createProjection<Record<string, boolean>>((draft) => {
    const next = currentNode()
    if (prevSelectedNode && prevSelectedNode !== next) delete draft[prevSelectedNode]
    if (next) draft[next] = true
    prevSelectedNode = next
  }, {})

  const regionBuckets = createMemo(() => buildProxyRegionBuckets(candidateNodes()))

  const multiplierOptions = createMemo<SelectOption[]>(() => [
    { value: '', label: '不限倍率' },
    ...app().status().multiplier_options.map((mult) => ({
      value: mult,
      label: `≤ ${mult}x`,
    })),
  ])

  const filteredNodes = createMemo(() => {
    const needle = query().trim().toLowerCase()
    const reg = region()

    return candidateNodes().filter((rawName) => {
      if (reg !== 'all' && classifyProxyRegion(rawName) !== reg) return false
      if (!needle) return true
      const cleaned = cleanNodeDisplay(rawName)
      return (
        rawName.toLowerCase().includes(needle)
        || cleaned.name.toLowerCase().includes(needle)
        || (cleaned.code !== null && cleaned.code.toLowerCase().includes(needle))
      )
    })
  })

  const visibleNodes = createMemo(() => {
    const base = filteredNodes()
    const mode = sortBy()

    if (mode === 'latency') {
      const delays = app().delays()
      const testing = app().testingNodes()
      const indexMap = new Map<string, number>()
      base.forEach((name, idx) => indexMap.set(name, idx))

      const rankNode = (name: string): number => {
        const d = delays[name]
        if (d !== undefined && d > 0) return 0
        if (testing[name]) return 1
        if (d === undefined) return 2
        return 3
      }

      return [...base].sort((a, b) => {
        const ra = rankNode(a)
        const rb = rankNode(b)
        if (ra !== rb) return ra - rb
        if (ra === 0) {
          const diff = delays[a] - delays[b]
          if (diff !== 0) return diff
        }
        return (indexMap.get(a) ?? 0) - (indexMap.get(b) ?? 0)
      })
    }

    const active = currentNode()
    if (!active) return base
    const activeIndex = base.indexOf(active)
    if (activeIndex <= 0) return base
    return [active, ...base.slice(0, activeIndex), ...base.slice(activeIndex + 1)]
  })

  const runMatrixFlip = (mutate: () => void) => {
    const cards = matrixEl
      ? Array.from(matrixEl.querySelectorAll<HTMLElement>('.node-card'))
      : []
    if (cards.length === 0 || cards.length > 32) {
      mutate()
      return
    }
    flipElements(
      cards,
      () => {
        mutate()
        flush()
      },
      { maxElements: 32 },
    )
  }

  const resetMatrixScroll = () => {
    if (scrollBodyEl) {
      scrollBodyEl.scrollTop = 0
    }
    setListScrolled(false)
  }

  const changeSortMode = (next: NodeSortMode) => {
    if (sortBy() === next) return
    runMatrixFlip(() => setSortBy(next))
    resetMatrixScroll()
  }

  const changeRegion = (next: ProxyRegionId) => {
    if (region() === next) return
    runMatrixFlip(() => setRegion(next))
    resetMatrixScroll()
  }

  const isFilteredScope = createMemo(() => region() !== 'all' || query().trim().length > 0)
  const probeTargetNodes = createMemo(() => (isFilteredScope() ? filteredNodes() : candidateNodes()))
  const isBatchTesting = createMemo(() => Boolean(app().testingGroup()))

  const showFilterBar = createMemo(() => app().status().ready && candidateNodes().length > 4)
  const showBatchProgress = createMemo(() => (
    app().status().ready
    && candidateNodes().length > 0
    && isBatchTesting()
  ))

  const progressPresence = usePresence({
    open: showBatchProgress,
    element: progressEl,
    exitDurationToken: 'fast',
  })

  const telemetryProgressPercent = createMemo(() => {
    const bp = app().batchProgress?.()
    if (isBatchTesting() && bp && bp.total > 0) {
      return (bp.completed / bp.total) * 100
    }
    return 0
  })

  const openAddSubscription = () => {
    app().setNodesTab('sources')
    setAddingSubOpen(true)
  }

  const submitSubscription = async (event?: Event) => {
    event?.preventDefault()
    if (!subUrl().trim()) return
    const ok = await app().handleAddSubscription(subUrl())
    if (ok) {
      setSubUrl('')
      setAddingSubOpen(false)
    }
  }

  const scanVerge = async () => {
    if (scanningVerge()) return
    setScanningVerge(true)
    try {
      const result = await app().scanClashVerge()
      if (!result || !result.found || result.items.length === 0) {
        app().showToast('未在本机检测到可导入的 Clash Verge 订阅源', 'info')
        return
      }
      const unadded = result.items.filter((item) => !item.already_added)
      if (unadded.length === 0) {
        app().showToast('本机 Clash Verge 订阅源均已添加', 'info')
        return
      }
      setVergeItems(result.items)
    } finally {
      setScanningVerge(false)
    }
  }

  const importAvailableVerge = async () => {
    const urls = (vergeItems() || []).filter((item) => !item.already_added).map((item) => item.url)
    if (urls.length === 0) {
      setVergeItems(null)
      return
    }
    if (await app().importClashVergeSubs(urls)) {
      setVergeItems(null)
      setAddingSubOpen(false)
    }
  }

  return (
    <>
      <header class="nodes-topbar workspace-topbar" data-tauri-drag-region="true">
        <div class="nodes-topbar-left workspace-topbar-left">
          <h1 class="page-title">代理节点</h1>

          <div class="seg-rail" role="group" aria-label="代理节点视图切换">
            <button
              type="button"
              class={['seg-btn', { active: tab() === 'pool' }]}
              aria-pressed={tab() === 'pool' ? 'true' : 'false'}
              onClick={() => app().setNodesTab('pool')}
            >
              <span>出口选路</span>
              <Show when={candidateNodes().length > 0}>
                <span class="num">({candidateNodes().length})</span>
              </Show>
            </button>

            <button
              type="button"
              class={['seg-btn', { active: tab() === 'sources' }]}
              aria-pressed={tab() === 'sources' ? 'true' : 'false'}
              onClick={() => app().setNodesTab('sources')}
            >
              <span>节点源管理</span>
              <span class="num">({sourceTotalCount()})</span>
              <Show when={sourceAlertCount() > 0}>
                <span class="status-dot crimson" aria-hidden="true" />
              </Show>
            </button>
          </div>
        </div>
      </header>

      {props.banners}

      {/* Tab 1: Default Proxy Exit & Precision Node Matrix */}
      <Show when={tab() === 'pool'}>
        <section class="surface-box nodes-workbench workspace-workbench" aria-label="默认代理出口">
          <h2 class="sr-only">默认代理出口</h2>

          <div class={['nodes-workbench-head', 'workbench-head', { 'is-scrolled': listScrolled() }]}>
            <div class="workbench-bar">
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
                    align="left"
                    value={app().status().max_multiplier ?? ''}
                    options={multiplierOptions()}
                    searchableThreshold={12}
                    onChange={(val) => {
                      void app().handleSetMaxMultiplier(val === '' ? null : val)
                    }}
                  />
                </Show>

                <Show when={app().status().ready && currentNodeMeta()}>
                  {(active) => (
                    <button
                      type="button"
                      class="nodes-active-pill"
                      title={`当前出口：${active().name}（点击重新测速并回到顶部）`}
                      onClick={() => {
                        resetMatrixScroll()
                        if (!active().testing) {
                          app().handleTestDelay(active().raw)
                        }
                      }}
                    >
                      <span class="status-dot cobalt" aria-hidden="true" />
                      <Show when={active().regionCode}>
                        {(code) => <span class="region-pill" data-region={code()}>{code()}</span>}
                      </Show>
                      <span class="nodes-active-pill-name">{active().name}</span>
                      <Show when={active().delay != null}>
                        <span
                          class={[
                            'nodes-active-pill-delay',
                            'latency-text',
                            {
                              fast: active().tone === 'fast',
                              medium: active().tone === 'medium',
                              slow: active().tone === 'slow' || active().tone === 'timeout',
                            },
                          ]}
                        >
                          {formatDelay(active().delay)}
                        </span>
                      </Show>
                    </button>
                  )}
                </Show>
              </div>

              <Show when={app().status().ready && candidateNodes().length > 0}>
                <div class="workbench-group">
                  <Show when={candidateNodes().length > 1}>
                    <div class="seg-rail" role="group" aria-label="节点排序方式">
                      <button
                        type="button"
                        class={['seg-btn', { active: sortBy() === 'default' }]}
                        aria-pressed={sortBy() === 'default' ? 'true' : 'false'}
                        onClick={() => changeSortMode('default')}
                      >
                        <span>默认</span>
                      </button>
                      <button
                        type="button"
                        class={['seg-btn', { active: sortBy() === 'latency' }]}
                        aria-pressed={sortBy() === 'latency' ? 'true' : 'false'}
                        onClick={() => changeSortMode('latency')}
                      >
                        <ListFilterIcon size={12} />
                        <span>按延迟</span>
                      </button>
                    </div>
                  </Show>

                  <Show
                    when={isBatchTesting()}
                    fallback={
                      <Button
                        tone="secondary"
                        size="sm"
                        icon={<ZapIcon size={ICON.xs} />}
                        disabled={probeTargetNodes().length === 0}
                        onClick={() => app().handleTestGroupDelays(
                          app().primaryGroupName() || 'proxy',
                          probeTargetNodes(),
                        )}
                      >
                        {isFilteredScope() ? `测速筛选 (${probeTargetNodes().length})` : '批量测速'}
                      </Button>
                    }
                  >
                    <Button
                      tone="secondary"
                      size="sm"
                      icon={<SquareIcon size={ICON.xs} />}
                      onClick={() => app().handleCancelGroupDelays()}
                    >
                      停止测速
                    </Button>
                  </Show>
                </div>
              </Show>
            </div>

            <Show when={showFilterBar()}>
              <div class="nodes-filter-bar workbench-subbar">
                <div class="nodes-region-tabs" role="group" aria-label="地区筛选">
                  <For each={regionBuckets()} keyed={(bucket) => bucket.id}>
                    {(bucket) => (
                      <button
                        type="button"
                        class={['nodes-region-tab', { active: region() === bucket().id }]}
                        aria-pressed={region() === bucket().id ? 'true' : 'false'}
                        onClick={() => changeRegion(bucket().id)}
                      >
                        <span>{REGION_LABELS[bucket().id]}</span>
                        <span class="nodes-region-count num">{bucket().count}</span>
                      </button>
                    )}
                  </For>
                </div>

                <Show when={candidateNodes().length > 8}>
                  <div class="studio-search">
                    <SearchIcon size={ICON.sm} />
                    <input
                      type="search"
                      aria-label="搜索候选节点"
                      placeholder="搜索节点或地区…"
                      value={query()}
                      onInput={(e) => {
                        setQuery(e.currentTarget.value)
                        resetMatrixScroll()
                      }}
                    />
                  </div>
                </Show>
              </div>
            </Show>

            <Show when={progressPresence.mounted()}>
              <div
                ref={setProgressEl}
                class="nodes-progress-strip"
                data-motion="reveal"
                data-motion-state={progressPresence.motionState()}
                role="status"
                aria-live="polite"
              >
                <div class="nodes-progress-meta num">
                  <LoaderCircleIcon size={12} class="spin" />
                  <span>
                    正在测速 <strong>{app().batchProgress?.()?.completed ?? 0}</strong> / {app().batchProgress?.()?.total ?? probeTargetNodes().length}
                  </span>
                </div>
                <ProgressBar
                  label="节点测速进度"
                  value={telemetryProgressPercent()}
                  tone="primary"
                />
              </div>
            </Show>
          </div>

          <div
            ref={(el) => { scrollBodyEl = el }}
            class="surface-body nodes-workbench-body"
            onScroll={(e) => setListScrolled(e.currentTarget.scrollTop > 4)}
          >
            <Show
              when={app().status().ready}
              fallback={
                <div class="empty-state empty-state-stack">
                  <span>代理服务当前未运行，启动服务后即可查看实时节点池并测速切换。</span>
                  <div class="empty-state-actions">
                    <Button
                      tone="primary"
                      size="sm"
                      icon={<PlayIcon size={ICON.xs} />}
                      loading={app().pendingActions().has('startService')}
                      onClick={() => { void app().handleStartService() }}
                    >
                      启动服务
                    </Button>
                    <Button
                      tone="secondary"
                      size="sm"
                      onClick={() => app().setNodesTab('sources')}
                    >
                      管理节点源 ({sourceTotalCount()})
                    </Button>
                  </div>
                </div>
              }
            >
              <Show
                when={candidateNodes().length > 0}
                fallback={
                  <div class="empty-state empty-state-stack">
                    <span>当前没有可用的候选节点，请先接入订阅链接或添加自建节点。</span>
                    <div class="empty-state-actions">
                      <Button tone="secondary" size="sm" onClick={openAddSubscription}>
                        添加订阅
                      </Button>
                      <Button tone="primary" size="sm" onClick={() => app().openNodeModal('link')}>
                        添加节点
                      </Button>
                    </div>
                  </div>
                }
              >
                <Show
                  when={visibleNodes().length > 0}
                  fallback={<div class="empty-state">没有匹配当前筛选条件的节点。</div>}
                >
                  <div
                    ref={(el) => { matrixEl = el }}
                    class="node-matrix"
                    role="group"
                    aria-label="候选节点列表"
                  >
                    <For each={visibleNodes()}>
                      {(nodeName) => {
                        let cardEl: HTMLDivElement | undefined
                        const selected = () => Boolean(selectedNodeMap[nodeName])
                        const cleaned = createMemo(() => cleanNodeDisplay(nodeName))
                        const regionCode = createMemo(() => fallbackRegionCode(nodeName, cleaned().code))
                        const protocol = createMemo(() => compactProtocolLabel(app().nodeProtocols()[nodeName]))
                        const multiplier = createMemo(() => extractNodeMultiplier(nodeName))
                        const delay = () => app().delays()[nodeName]
                        const testing = () => Boolean(app().testingNodes()[nodeName])
                        const tone = () => getDelayTone(delay())
                        const selectDisabled = () => (
                          Boolean(app().switchingNode()) || app().pendingActions().has('nodeSelect')
                        )

                        const onSelectCard = async () => {
                          const ok = await app().handleSelectExitNode(
                            app().primaryGroupName() || 'proxy',
                            nodeName,
                          )
                          if (ok) {
                            flashSurface(cardEl, 'active')
                          }
                        }

                        return (
                          <div
                            ref={(el) => { cardEl = el }}
                            class={[
                              'node-card',
                              {
                                selected: selected(),
                                timeout: tone() === 'timeout',
                              },
                            ]}
                          >
                            <button
                              type="button"
                              class="node-card-select"
                              aria-pressed={selected() ? 'true' : 'false'}
                              disabled={selectDisabled()}
                              title={
                                !isManual()
                                  ? `点击切回手动选择并指定出口为 ${cleaned().name}`
                                  : `切换默认出口为 ${cleaned().name}`
                              }
                              onClick={() => { void onSelectCard() }}
                            >
                              <span class="node-card-top">
                                <Show when={regionCode()}>
                                  {(code) => (
                                    <span class="node-region-code region-pill" data-region={code()}>
                                      {code()}
                                    </span>
                                  )}
                                </Show>
                                <span class="node-card-name">{cleaned().name}</span>
                                <Show when={selected()}>
                                  <span class="node-selected-check" aria-hidden="true">
                                    <CheckIcon size={11} />
                                  </span>
                                </Show>
                              </span>

                              <span class="node-card-meta">
                                <Show when={protocol()}>
                                  {(proto) => (
                                    <span
                                      class="proto-badge"
                                      data-proto={proto().toLowerCase()}
                                    >
                                      {proto()}
                                    </span>
                                  )}
                                </Show>
                                <Show when={multiplier()}>
                                  {(mult) => (
                                    <span
                                      class={[
                                        'node-meta-mult',
                                        multiplierTone(mult()),
                                      ]}
                                    >
                                      {mult()}
                                    </span>
                                  )}
                                </Show>
                                <Show when={selected()}>
                                  <Show when={protocol() || multiplier()}>
                                    <span class="node-meta-sep" aria-hidden="true">·</span>
                                  </Show>
                                  <span class="node-meta-active">
                                    {isManual() ? '当前出口' : '自动命中'}
                                  </span>
                                </Show>
                                <Show when={!protocol() && !multiplier() && !selected()}>
                                  <span aria-hidden="true">&nbsp;</span>
                                </Show>
                              </span>
                            </button>

                            <button
                              type="button"
                              class={[
                                'node-card-probe',
                                {
                                  fast: tone() === 'fast',
                                  medium: tone() === 'medium',
                                  slow: tone() === 'slow',
                                  timeout: tone() === 'timeout',
                                  untested: !testing() && delay() == null,
                                },
                              ]}
                              disabled={testing()}
                              aria-label={`测速节点 ${cleaned().name}`}
                              title={
                                testing()
                                  ? `${cleaned().name} 正在测速…`
                                  : delay() != null
                                    ? `重新测速 ${cleaned().name}（当前 ${formatDelay(delay())}）`
                                    : `单独测速 ${cleaned().name}`
                              }
                              onClick={() => app().handleTestDelay(nodeName)}
                            >
                              <Show
                                when={!testing()}
                                fallback={<LoaderCircleIcon size={12} class="spin" />}
                              >
                                <Show
                                  when={delay() != null}
                                  fallback={
                                    <>
                                      <ZapIcon size={11} />
                                      <span>测速</span>
                                    </>
                                  }
                                >
                                  <Show when={tone() !== 'timeout'}>
                                    <span class="node-probe-dot" aria-hidden="true" />
                                  </Show>
                                  <span>{formatDelay(delay())}</span>
                                </Show>
                              </Show>
                            </button>
                          </div>
                        )
                      }}
                    </For>
                  </div>
                </Show>
              </Show>
            </Show>
          </div>
        </section>
      </Show>

      {/* Tab 2: Node Sources Management (Subscriptions & Manual Nodes) */}
      <Show when={tab() === 'sources'}>
        <section class="surface-box" aria-label="订阅源">
          <div class="surface-header">
            <h2 class="surface-title">
              <span>订阅源</span>
              <span class="mono-tag num">{app().subs().length}</span>
            </h2>
            <div class="surface-actions">
              <Button
                tone="secondary"
                size="sm"
                icon={<ClockIcon size={ICON.xs} />}
                onClick={props.onOpenSchedule}
              >
                定时刷新
              </Button>
              <Button
                tone="secondary"
                size="sm"
                icon={<RefreshCwIcon size={ICON.xs} />}
                loading={app().pendingActions().has('refreshSubs')}
                disabled={app().subs().length === 0}
                onClick={app().handleOpenRefreshSubscriptionsConfirm}
              >
                刷新全部
              </Button>
              <Button
                tone="primary"
                size="sm"
                icon={<PlusIcon size={ICON.xs} />}
                onClick={openAddSubscription}
              >
                添加订阅
              </Button>
            </div>
          </div>

          <Show when={addingSubOpen()}>
            <div class="inline-form-bar">
              <form
                class="inline-form"
                onSubmit={(e) => { void submitSubscription(e) }}
              >
                <input
                  data-autofocus
                  aria-label="订阅地址"
                  placeholder="https://example.com/api/v1/client/subscribe?token=..."
                  value={subUrl()}
                  disabled={app().pendingActions().has('addSub')}
                  onInput={(e) => setSubUrl(e.currentTarget.value)}
                />
                <Button
                  type="submit"
                  tone="primary"
                  size="sm"
                  loading={app().pendingActions().has('addSub')}
                >
                  保存订阅
                </Button>
                <Button
                  tone="secondary"
                  size="sm"
                  icon={<DownloadIcon size={ICON.xs} />}
                  loading={scanningVerge() || app().pendingActions().has('importVerge')}
                  onClick={() => { void scanVerge() }}
                >
                  从 Clash Verge 导入
                </Button>
                <Button tone="ghost" size="sm" onClick={() => setAddingSubOpen(false)}>
                  取消
                </Button>
              </form>

              <Show when={vergeItems()}>
                {(items) => (
                  <div class="circuit-banner" style={{ 'margin-top': '10px' }}>
                    <span>
                      检测到 {items().length} 个本机 Clash Verge 订阅源（{items().filter((i) => !i.already_added).length} 个未添加）
                    </span>
                    <div class="surface-actions">
                      <Button
                        tone="primary"
                        size="sm"
                        loading={app().pendingActions().has('importVerge')}
                        onClick={() => { void importAvailableVerge() }}
                      >
                        确认导入
                      </Button>
                      <Button tone="ghost" size="sm" onClick={() => setVergeItems(null)}>
                        取消
                      </Button>
                    </div>
                  </div>
                )}
              </Show>
            </div>
          </Show>

          <Show
            when={app().subs().length > 0}
            fallback={
              <div class="empty-state">
                尚未添加订阅源，点击上方「添加订阅」接入 Clash YAML 订阅链接。
              </div>
            }
          >
            <div class="grid-table-head grid-subs" role="presentation">
              <span>订阅地址</span>
              <span>状态与规模</span>
              <span class="grid-col-right">操作</span>
            </div>
            <div class="hairline-list" role="list" aria-label="订阅源列表">
              <For each={app().subs()} keyed={(sub) => sub.url}>
                {(sub) => {
                  const statusMeta = () => subStatusBadge(sub())
                  const dotTone = () => (
                    sub().state === 'ready'
                      ? 'emerald'
                      : sub().state === 'refreshing'
                        ? 'cobalt pulse'
                        : sub().state === 'failed'
                          ? 'crimson'
                          : 'amber'
                  )
                  return (
                    <div class="hairline-row grid-row grid-subs" role="listitem">
                      <div class="row-main">
                        <div class="row-title sub-url-title">
                          <span class={['status-dot', dotTone()]} aria-hidden="true" />
                          <span class="mono truncate">{maskSubscription(sub().url)}</span>
                        </div>
                        <Show when={sub().state === 'failed' && sub().error}>
                          {(err) => {
                            const formatted = () => formatSubscriptionError(err())
                            return (
                              <div class="row-sub text-danger sub-error-text" title={formatted()}>
                                {formatted()}
                              </div>
                            )
                          }}
                        </Show>
                      </div>
                      <div class="grid-cell row-meta">
                        <span class={['badge', statusMeta().tone]}>{statusMeta().label}</span>
                        <span class="num">{formatSubStateText(sub())}</span>
                      </div>
                      <div class="grid-cell-actions mixed">
                        <Button
                          tone="secondary"
                          size="sm"
                          onClick={() => props.onInspectSub(sub())}
                        >
                          管理节点
                        </Button>
                        <button
                          type="button"
                          class="icon-button danger"
                          aria-label={`删除订阅 ${maskSubscription(sub().url)}`}
                          title="删除订阅源"
                          onClick={() => app().handleOpenDeleteSubConfirm(sub().url)}
                        >
                          <Trash2Icon size={ICON.sm} />
                        </button>
                      </div>
                    </div>
                  )
                }}
              </For>
            </div>
          </Show>
        </section>

        <section class="surface-box" aria-label="手动节点">
          <div class="surface-header">
            <h2 class="surface-title">
              <span>手动节点</span>
              <span class="mono-tag num">{manualLines().length}</span>
            </h2>
            <div class="surface-actions">
              <Show when={app().status().vps_supported !== false}>
                <Button
                  tone="secondary"
                  size="sm"
                  icon={<RocketIcon size={ICON.xs} />}
                  onClick={() => app().openNodeModal('vps')}
                >
                  SSH 部署 VPS
                </Button>
              </Show>
              <Button
                tone="primary"
                size="sm"
                icon={<ListPlusIcon size={ICON.xs} />}
                onClick={() => app().openNodeModal('link')}
              >
                添加节点
              </Button>
            </div>
          </div>

          <Show
            when={manualLines().length > 0}
            fallback={
              <div class="empty-state">
                {app().status().vps_supported !== false
                  ? '暂无自建或手动导入的节点，点击上方「添加节点」可粘贴分享链接、手动配置参数或部署 VPS。'
                  : '暂无自建或手动导入的节点，点击上方「添加节点」可粘贴分享链接或手动配置参数。'}
              </div>
            }
          >
            <div class="grid-table-head grid-manual-nodes" role="presentation">
              <span>节点信息</span>
              <span>关联绑定</span>
              <span class="grid-col-right">延迟</span>
              <span class="grid-col-right">操作</span>
            </div>
            <div class="hairline-list">
              <For each={manualLines()} keyed={(row) => row.node.tag}>
                {(row) => {
                  const cleaned = () => cleanNodeDisplay(row().node.tag)
                  const tone = () => getDelayTone(row().delay)
                  const protoKey = () => row().node.node_type.toLowerCase()

                  return (
                    <div class={['hairline-row', 'grid-row', 'grid-manual-nodes', { 'danger-tint': !row().relayExists }]}>
                      <div class="row-main">
                        <div class="row-title">
                          <span
                            class={[
                              'status-dot',
                              !row().relayExists
                                ? 'crimson'
                                : tone() === 'timeout'
                                  ? 'amber'
                                  : 'emerald',
                            ]}
                          />
                          <Show when={cleaned().code}>
                            {(code) => <span class="region-pill" data-region={code()}>{code()}</span>}
                          </Show>
                          <span>{cleaned().name}</span>
                          <span class="proto-badge" data-proto={protoKey()}>{row().protocolLabel}</span>
                        </div>
                        <div class="row-sub mono">
                          {row().node.server}:{row().node.server_port}
                          {row().node.sni ? ` · SNI ${row().node.sni}` : ''}
                          {row().detourRelay
                            ? ` · 前置跳板: ${cleanNodeDisplay(row().detourRelay!).name}${!row().relayExists ? ' (缺失)' : ''}`
                            : ''}
                        </div>
                      </div>

                      <div class="grid-cell row-meta">
                        <Show
                          when={row().boundSeatCount > 0 || row().boundPortCount > 0}
                          fallback={<span class="badge slate">公共可用</span>}
                        >
                          <Show when={row().boundSeatCount > 0}>
                            <span class="badge cobalt num">{row().boundSeatCount} 台设备</span>
                          </Show>
                          <Show when={row().boundPortCount > 0}>
                            <span class="badge indigo num">{row().boundPortCount} 个端口</span>
                          </Show>
                        </Show>
                      </div>

                      <span
                        class={[
                          'grid-cell-num',
                          'latency-text',
                          'num',
                          {
                            fast: tone() === 'fast',
                            medium: tone() === 'medium',
                            slow: tone() === 'slow' || tone() === 'timeout',
                          },
                        ]}
                      >
                        {row().testing
                          ? '测速中'
                          : row().delay == null
                            ? '—'
                            : formatDelay(row().delay)}
                      </span>

                      <div class="grid-cell-actions">
                        <button
                          type="button"
                          class="icon-button"
                          aria-label={`测速 ${cleaned().name}`}
                          title="节点测速"
                          disabled={!app().status().ready || row().testing}
                          onClick={() => app().handleTestDelay(row().node.tag)}
                        >
                          <ZapIcon size={ICON.sm} />
                        </button>
                        <button
                          type="button"
                          class="icon-button danger"
                          aria-label={`删除节点 ${row().node.tag}`}
                          title="删除节点"
                          onClick={() => app().handleOpenDeleteNodeConfirm(row().node.tag)}
                        >
                          <Trash2Icon size={ICON.sm} />
                        </button>
                      </div>
                    </div>
                  )
                }}
              </For>
            </div>
          </Show>
        </section>
      </Show>
    </>
  )
}
