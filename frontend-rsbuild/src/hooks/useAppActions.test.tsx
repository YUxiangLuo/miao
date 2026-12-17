import { renderHook, waitFor } from '@solidjs/testing-library'
import { flush } from 'solid-js'
import { afterEach, expect, it, rs } from '@rstest/core'
import { useAppData } from './useAppData'
import { useAppActions } from './useAppActions'
import { statusMock } from '../testFixtures'
import type { NodeSelectResult } from '../types/api'

afterEach(() => { rs.unstubAllGlobals() })

function response(data: unknown) {
  return new Response(JSON.stringify(data))
}

function setup(onFetch: (url: string, options: RequestInit) => Response | Promise<Response> | undefined) {
  const fetch = rs.fn((input: string, options: RequestInit = {}) => {
    const handled = onFetch(input, options)
    if (handled) return Promise.resolve(handled)
    if (input === '/api/status') return Promise.resolve(response({ success: true, data: statusMock() }))
    if (input === '/api/version') return Promise.resolve(response({ success: true, data: { current: '0.49.2', latest: null, has_update: false } }))
    if (input === '/api/clash/proxies') return Promise.resolve(response({ proxies: {} }))
    return Promise.resolve(response({ success: true, data: [] }))
  })
  rs.stubGlobal('fetch', fetch)
  const hook = renderHook(() => {
    const data = useAppData()
    return { ...data, ...useAppActions(data) }
  })
  flush()
  return { fetch, ...hook }
}

it.each(['nodes', 'subs', 'rules'])('keeps a successful %s addition successful when list readback fails', async (resource) => {
  const endpoint = `/api/${resource}`
  let written = false
  let failRead = true
  const { result, fetch } = setup((url, options) => {
    if (url !== endpoint) return
    if (options.method === 'POST') {
      written = true
      return response({ success: true })
    }
    if (written && failRead) return response({ success: false, message: '读取失败' })
  })
  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  result.setNodeForm((form) => ({ ...form, tag: 'fixture', server: 'example.com', password: 'fixture-password', server_port: 443 }))
  flush()
  const success = resource === 'nodes'
    ? await result.handleAddNode()
    : resource === 'subs'
      ? await result.handleAddSubscription('https://example.com/sub')
      : await result.handleAddRule({ field: 'domain', value: 'example.com', target: 'direct' })
  expect(success).toBe(true)
  expect(result.toasts().at(-1)).toMatchObject({ tone: 'info', message: expect.stringContaining('列表尚未同步') })
  const error = resource === 'nodes' ? result.nodesError() : resource === 'subs' ? result.subsError() : result.rulesError()
  expect(error).toBe('读取失败')
  failRead = false
  await (resource === 'nodes' ? result.fetchNodes() : resource === 'subs' ? result.fetchSubs() : result.fetchRules())
  expect(fetch.mock.calls.filter(([, options]) => options?.method === 'POST')).toHaveLength(1)
})

it('does not label a superseded read as a failed list synchronization or repeat the write', async () => {
  let readsAfterWrite = 0
  let written = false
  const { result, fetch } = setup((url, options) => {
    if (url !== '/api/subs') return
    if (options.method === 'POST') { written = true; return response({ success: true }) }
    if (written && ++readsAfterWrite === 1) return new Promise<Response>(() => {})
  })
  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  const adding = result.handleAddSubscription('https://example.com/sub')
  await waitFor(() => expect(readsAfterWrite).toBe(1))
  await result.fetchSubs()
  expect(await adding).toBe(true)
  expect(result.subsError()).toBe('')
  expect(result.toasts().at(-1)?.message).toContain('请查看最新列表')
  expect(result.toasts().at(-1)?.message).not.toContain('尚未同步')
  expect(fetch.mock.calls.filter(([, options]) => options?.method === 'POST')).toHaveLength(1)
})

it.each([
  ['fallback with changed wording', 'new backend wording', 'manual', '请求的地区暂无可用节点，当前使用手动选择'],
  ['success with legacy warning text', '该地区没有可用节点，已切回手动选择', 'fastest_jp', '节点选择已更新'],
] as const)('uses strategy fields instead of the message: %s', async (_, message, effective, expected) => {
  const data: NodeSelectResult = { requested: 'fastest_jp', node_select: effective, changed: true, runtime_updated: true, started: false, reloaded: true, restarted: false }
  const { result, fetch } = setup((url, options) => {
    if (url === '/api/node-select' && options.method === 'POST') return response({ success: true, message, data })
  })
  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  await result.handleSetNodeSelect('fastest_jp')
  expect(result.toasts().at(-1)?.message).toBe(expected)
  const writes = fetch.mock.calls.filter(([, options]) => options?.method === 'POST')
  expect(writes).toHaveLength(1)
  expect(writes[0][1]?.body).toBe(JSON.stringify({ node_select: 'fastest_jp' }))
})

it('reports an incomplete strategy response without assuming the strategy took effect', async () => {
  const { result } = setup((url) => (url === '/api/node-select' ? response({ success: true, message: 'accepted' }) : undefined))
  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  await result.handleSetNodeSelect('fastest_jp')
  expect(result.toasts().at(-1)).toMatchObject({ tone: 'info', message: '节点选择请求已处理，请查看当前策略' })
})

it('leaves a status warning as the sole fallback notification', async () => {
  let requested = false
  const warning = '地区节点不可用，已采用手动策略'
  const { result } = setup((url) => {
    if (url === '/api/node-select') {
      requested = true
      return response({ success: true, data: { requested: 'fastest_jp', node_select: 'manual' } })
    }
    if (url === '/api/status' && requested) return response({ success: true, data: statusMock({ warning }) })
  })
  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  await result.handleSetNodeSelect('fastest_jp')
  flush()
  expect(result.toasts()).toHaveLength(1)
  expect(result.toasts()[0].message).toBe(warning)
})

it('preserves successful batch indices even if the refreshed list is unavailable', async () => {
  let written = false
  const added = [{ index: 0, tag: 'fixture' }]
  const { result } = setup((url) => {
    if (url === '/api/nodes/import') { written = true; return response({ success: true, data: { added, failed: [] } }) }
    if (url === '/api/nodes' && written) return response({ success: false, message: '读取失败' })
  })
  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  expect(await result.handleImportNodes([{ tag: 'fixture', node_type: 'hysteria2', server: 'example.com', server_port: 443, password: 'fixture-password' }])).toEqual({ added, failed: [] })
  expect(result.toasts().at(-1)?.message).toContain('勿重复导入')
})

it('forces cache refresh on manual version check and opens release page on Windows when update is available', async () => {
  let checked = false
  const openSpy = rs.fn()
  rs.stubGlobal('open', openSpy)
  const { result, fetch } = setup((url) => {
    if (url === '/api/version') {
      return response({
        success: true,
        data: { current: 'v0.51.0', latest: null, has_update: false, download_url: null, upgrade_supported: false },
      })
    }
    if (url === '/api/version?refresh=1') {
      checked = true
      return response({
        success: true,
        data: {
          current: 'v0.51.0',
          latest: 'v0.52.0',
          has_update: true,
          download_url: 'https://github.com/YUxiangLuo/miao/releases/tag/v0.52.0',
          upgrade_supported: false,
        },
      })
    }
  })
  await waitFor(() => expect(result.firstLoadDone()).toBe(true))

  // First click refreshes version bypassing backend cache even on Windows.
  await result.handleUpgradeClick()
  expect(checked).toBe(true)
  expect(fetch.mock.calls.some(([u]) => u === '/api/version?refresh=1')).toBe(true)
  expect(result.toasts().at(-1)?.message).toContain('发现新版本 v0.52.0')
  expect(openSpy).not.toHaveBeenCalled()

  // Second click opens the GitHub Release page in a new window (intercepted by Tauri on desktop).
  await result.handleUpgradeClick()
  expect(openSpy).toHaveBeenCalledWith(
    'https://github.com/YUxiangLuo/miao/releases/tag/v0.52.0',
    '_blank',
    'noopener,noreferrer',
  )
  expect(result.toasts().at(-1)?.message).toContain('已在浏览器打开下载页')
})

it('reports explicit rate-limit and network failure feedback on manual version check', async () => {
  let mode: 'rate_limited' | 'error' = 'rate_limited'
  const { result } = setup((url) => {
    if (url === '/api/version?refresh=1') {
      if (mode === 'rate_limited') {
        return response({
          success: true,
          data: {
            current: 'v0.55.1',
            latest: null,
            has_update: false,
            download_url: null,
            upgrade_supported: true,
            check_status: 'rate_limited',
            check_error: 'GitHub API 限流 (HTTP 403)',
          },
        })
      }
      return Promise.reject(new TypeError('Failed to fetch'))
    }
  })
  await waitFor(() => expect(result.firstLoadDone()).toBe(true))

  await result.handleUpgradeClick()
  expect(result.toasts().at(-1)).toMatchObject({
    tone: 'error',
    message: expect.stringContaining('GitHub 请求受限'),
  })

  mode = 'error'
  await result.handleUpgradeClick()
  expect(result.toasts().at(-1)).toMatchObject({
    tone: 'error',
    message: expect.stringContaining('检查更新失败：Failed to fetch'),
  })
})

it('keeps a dismissed status warning closed across polls with changing uptime and retry countdown', async () => {
  const warning = '订阅刷新失败，继续使用当前配置；已结束启动重试，每 30 分钟后台重试，也可手动刷新'
  let uptime = 100
  let retryIn = 1800
  const { result } = setup((url) => {
    if (url === '/api/status') {
      return response({
        success: true,
        data: statusMock({
          uptime_secs: uptime,
          warning,
          warnings: [{ code: 'runtime_config', message: warning, severity: 'warning' }],
          subscription_refresh: {
            phase: 'waiting',
            outcome: 'failed',
            retry_in_secs: retryIn,
            report: { successful_sources: 0, failed_sources: 1, fresh_nodes: 0, cached_nodes: 10 },
          },
        }),
      })
    }
  })

  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  flush()
  expect(result.toasts()).toHaveLength(1)
  expect(result.toasts()[0].message).toBe(warning)

  result.dismissToast(result.toasts()[0].id)
  flush()
  expect(result.toasts()).toHaveLength(0)

  uptime = 103
  retryIn = 1797
  await result.fetchStatus()
  flush()
  expect(result.toasts()).toHaveLength(0)

  uptime = 106
  retryIn = 1794
  await result.fetchStatus()
  flush()
  expect(result.toasts()).toHaveLength(0)
})

it('tracks structured status warnings independently and auto-dismisses resolved or replaced warnings', async () => {
  const warnA = '订阅刷新失败，继续使用当前配置；已结束启动重试，每 30 分钟后台重试，也可手动刷新'
  const warnB = '1 条自定义规则因出口节点不存在已阻断匹配流量: domain=a.example → gone'
  const warnC = '该地区没有可用节点，已切回手动选择'
  let currentWarnings = [{ code: 'runtime_config', message: warnA, severity: 'warning' as const }]

  const { result } = setup((url) => {
    if (url === '/api/status') {
      const warning = currentWarnings.length > 0
        ? currentWarnings.map((item) => item.message).join(';')
        : undefined
      return response({
        success: true,
        data: statusMock({ warning, warnings: currentWarnings }),
      })
    }
  })

  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  flush()
  expect(result.toasts().map((t) => t.message)).toEqual([warnA])

  // User dismisses A; an unrelated warning B appears and then disappears.
  // A must not re-open when the legacy concatenated string changes A -> A;B -> A.
  result.dismissToast(result.toasts()[0].id)
  flush()
  expect(result.toasts()).toHaveLength(0)

  currentWarnings = [
    { code: 'runtime_config', message: warnA, severity: 'warning' },
    { code: 'custom_rule_outbound_missing', message: warnB, severity: 'warning' },
  ]
  await result.fetchStatus()
  flush()
  expect(result.toasts().map((t) => t.message)).toEqual([warnB])

  currentWarnings = [{ code: 'runtime_config', message: warnA, severity: 'warning' }]
  await result.fetchStatus()
  flush()
  expect(result.toasts()).toHaveLength(0)

  // Warning A is replaced by C, then all warnings clear: stale C toast is auto-dismissed.
  currentWarnings = [{ code: 'runtime_config', message: warnC, severity: 'warning' }]
  await result.fetchStatus()
  flush()
  expect(result.toasts().map((t) => t.message)).toEqual([warnC])

  currentWarnings = []
  await result.fetchStatus()
  flush()
  expect(result.toasts()).toHaveLength(0)

  // If A genuinely recurs after clearing, notify the user again.
  currentWarnings = [{ code: 'runtime_config', message: warnA, severity: 'warning' }]
  await result.fetchStatus()
  flush()
  expect(result.toasts().map((t) => t.message)).toEqual([warnA])
})

it('switches from fastest_* auto strategy back to manual and selects exit node in one step', async () => {
  let activeSelect: 'fastest_jp' | 'manual' = 'fastest_jp'
  let activeNow = 'jp-01'

  const { result, fetch } = setup((url, options) => {
    if (url === '/api/status') {
      return response({
        success: true,
        data: statusMock({
          running: true,
          ready: true,
          node_select: activeSelect,
          requested_node_select: activeSelect,
        }),
      })
    }
    if (url === '/api/clash/proxies') {
      return response({
        proxies: {
          proxy: {
            type: activeSelect === 'manual' ? 'Selector' : 'URLTest',
            now: activeNow,
            all: ['jp-01', 'jp-02'],
          },
        },
      })
    }
    if (url === '/api/node-select' && options.method === 'POST') {
      activeSelect = 'manual'
      return response({
        success: true,
        data: {
          requested: 'manual',
          node_select: 'manual',
          changed: true,
          runtime_updated: true,
          started: false,
          reloaded: true,
          restarted: false,
        },
      })
    }
    if (url === '/api/proxy/switch' && options.method === 'POST') {
      const body = JSON.parse(String(options.body))
      activeNow = body.name
      return response({
        success: true,
        data: { persisted: true },
      })
    }
  })

  await waitFor(() => expect(result.firstLoadDone()).toBe(true))
  flush()
  const ok = await result.handleSelectExitNode('proxy', 'jp-02')
  flush()
  expect(ok).toBe(true)

  const postCalls = fetch.mock.calls.filter(([, options]) => options?.method === 'POST')
  expect(postCalls.map(([url]) => url)).toEqual(['/api/node-select', '/api/proxy/switch'])
  expect(postCalls[0][1]?.body).toBe(JSON.stringify({ node_select: 'manual' }))
  expect(postCalls[1][1]?.body).toBe(JSON.stringify({ group: 'proxy', name: 'jp-02' }))
  expect(result.primaryGroup()?.now).toBe('jp-02')
  expect(result.toasts().at(-1)?.message).toContain('已切回手动选择')
})
