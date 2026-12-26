import { fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library'
import { flush } from 'solid-js'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, rs } from '@rstest/core'
import App from './App'
import { resetMotionPolicyForTest } from './motion'
import { nodeMock, ruleMock, statusMock, subMock } from './testFixtures'
import type { NodeSelect } from './types/api'
import { buildTrafficChartGeometry } from './views/OverviewView'

function jsonResponse(payload: unknown, status = 200) {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => payload,
    text: async () => JSON.stringify(payload),
  }
}

function stubMatchMedia(mobile = false) {
  rs.stubGlobal('matchMedia', rs.fn().mockImplementation(() => ({
    matches: mobile,
    addEventListener: rs.fn(),
    removeEventListener: rs.fn(),
  })))
  window.matchMedia = globalThis.matchMedia
}

describe('Harbor Console integration', () => {
  afterEach(() => {
    rs.useRealTimers()
    rs.unstubAllGlobals()
    resetMotionPolicyForTest()
  })

  it('completes first-time SetupWizard onboarding and enters OverviewView', async () => {
    let hasSub = false
    const fetchMock = rs.fn(async (input, init?: RequestInit) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({
          success: true,
          data: statusMock({ running: false, ready: false, phase: 'stopped' }),
        })
      }
      if (url === '/api/subs' && init?.method === 'POST') {
        hasSub = true
        return jsonResponse({ success: true, message: 'Subscription added' })
      }
      if (url === '/api/subs') {
        return jsonResponse({
          success: true,
          data: hasSub ? [subMock({ url: 'https://sub.example.com/yaml' })] : [],
        })
      }
      if (url === '/api/nodes' || url === '/api/rules' || url === '/api/terminals' || url === '/api/access-ports') {
        return jsonResponse({ success: true, data: [] })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.51.3', latest: null, has_update: false } })
      }
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    stubMatchMedia()
    const user = userEvent.setup()
    render(() => <App />)

    expect(await screen.findByRole('heading', { name: '欢迎使用 Harbor' })).toBeInTheDocument()
    await user.type(
      screen.getByPlaceholderText(/subscribe\?token=/),
      'https://sub.example.com/yaml',
    )
    await user.click(screen.getByRole('button', { name: '添加订阅并启动' }))

    expect(await screen.findByRole('heading', { name: '总览' })).toBeInTheDocument()
    const nav = screen.getByRole('navigation', { name: '主导航' })
    expect(within(nav).getAllByRole('button')).toHaveLength(5)
    expect(within(nav).getByRole('button', { name: /总览/ })).toHaveAttribute('aria-current', 'page')
  })

  it('degrades gracefully when connected to an older backend returning 404 on /api/terminals and /api/access-ports', async () => {
    rs.stubGlobal('fetch', rs.fn(async (input) => {
      const url = String(input)
      if (url === '/api/status') return jsonResponse({ success: true, data: statusMock() })
      if (url === '/api/subs') return jsonResponse({ success: true, data: [subMock()] })
      if (url === '/api/nodes') return jsonResponse({ success: true, data: [nodeMock({ tag: 'vps-hk' })] })
      if (url === '/api/rules') {
        return jsonResponse({
          success: true,
          data: [ruleMock({ field: 'source_ip_cidr', value: '192.168.8.180/32', target: 'vps-hk' })],
        })
      }
      if (url === '/api/terminals' || url === '/api/access-ports') {
        return jsonResponse({ success: false, message: 'Not Found' }, 404)
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.49.4', latest: null, has_update: false } })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({ proxies: { proxy: { type: 'Selector', now: 'vps-hk', all: ['vps-hk'] } } })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({ connections: [], uploadTotal: 0, downloadTotal: 0 })
      }
      if (url.includes('/delay')) return jsonResponse({ delay: 45 })
      throw new Error(`Unexpected request: ${url}`)
    }))
    stubMatchMedia()
    const user = userEvent.setup()
    render(() => <App />)

    expect(await screen.findByRole('heading', { name: '总览' })).toBeInTheDocument()

    const nav = screen.getByRole('navigation', { name: '主导航' })
    await user.click(within(nav).getByRole('button', { name: /分流隔离/ }))
    expect(await screen.findByText(/只读兼容模式/)).toBeInTheDocument()
    expect(screen.getByText('192.168.8.180')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: /独立代理端口/ }))
    expect(await screen.findByText(/暂不支持独立代理端口/)).toBeInTheDocument()
  })

  it('surfaces global circuit-breaker banner, deep-links into blocked port tab, and creates port + rule', async () => {
    let ports = [
      {
        id: 'ap-20101',
        name: '测试环境 01',
        port: 20101,
        outbound: 'uk-offline-node',
        username: 'local-user',
        password: 'local-secret',
        has_auth: true,
        blocked: true,
      },
    ]
    let rules = [] as ReturnType<typeof ruleMock>[]

    const fetchMock = rs.fn(async (input, init?: RequestInit) => {
      const url = String(input)
      if (url === '/api/status') return jsonResponse({ success: true, data: statusMock() })
      if (url === '/api/subs') return jsonResponse({ success: true, data: [subMock()] })
      if (url === '/api/nodes') {
        return jsonResponse({
          success: true,
          data: [
            nodeMock({ tag: 'us-socks-1', node_type: 'socks', detour: 'hk-01' }),
            nodeMock({ tag: 'jp-socks-2', node_type: 'socks' }),
          ],
        })
      }
      if (url === '/api/terminals') {
        return jsonResponse({ success: true, data: [] })
      }
      if (url === '/api/rules' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body))
        const next = ruleMock({ index: rules.length, field: body.field, value: body.value, target: body.target })
        rules = [...rules, next]
        return jsonResponse({ success: true, message: 'Rule added' })
      }
      if (url === '/api/rules') {
        return jsonResponse({ success: true, data: rules })
      }
      if (url === '/api/access-ports' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body))
        const created = {
          id: `ap-${body.port}`,
          name: body.name,
          port: body.port,
          outbound: body.outbound,
          username: body.username,
          password: body.password,
          has_auth: Boolean(body.username && body.password),
          blocked: false,
        }
        ports = [...ports, created]
        return jsonResponse({ success: true, data: created })
      }
      if (url === '/api/access-ports') {
        return jsonResponse({ success: true, data: ports })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.51.3', latest: null, has_update: false } })
      }
      if (url === '/api/ai/status') {
        return jsonResponse({
          success: true,
          data: {
            key: { configured: false },
            plugin: {
              state: 'not_installed',
              binary_path: '/var/lib/harbor/ai/harbor-ai',
              expected_version: '0.57.0',
              min_free_disk_bytes: 209715200,
              disk_space_ok: true,
              install_stage: 'idle',
              downloaded_bytes: 0,
            },
            process_running: false,
            active_turn: false,
          },
        })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({
          proxies: { proxy: { type: 'Selector', now: 'us-socks-1', all: ['us-socks-1', 'jp-socks-2'] } },
        })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({ connections: [], uploadTotal: 0, downloadTotal: 0 })
      }
      if (url.includes('/delay')) return jsonResponse({ delay: 62 })
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    stubMatchMedia()
    const user = userEvent.setup()
    render(() => <App />)

    expect(await screen.findByText(/有 1 项设备、独立端口或规则所绑定的节点当前不可用/)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '查看分流隔离' }))

    expect(await screen.findByText('测试环境 01')).toBeInTheDocument()

    const confirmAuth = rs.fn(() => false)
    rs.stubGlobal('confirm', confirmAuth)
    await user.click(screen.getByRole('button', { name: '编辑独立端口 测试环境 01' }))
    const username = await screen.findByLabelText('认证用户名（可选）')
    const password = screen.getByLabelText('认证密码（可选）')
    expect(username).toHaveValue('local-user')
    expect(password).toHaveValue('local-secret')
    const savePort = screen.getByRole('button', { name: '保存修改' })
    await user.clear(password)
    expect(savePort).toBeDisabled()
    await user.type(password, 'new-secret')
    await user.click(savePort)
    expect(confirmAuth).toHaveBeenCalledWith(expect.stringContaining('确认更换'))
    await user.clear(username)
    await user.clear(password)
    await user.click(savePort)
    expect(confirmAuth).toHaveBeenCalledWith(expect.stringContaining('确认移除'))
    expect(fetchMock).not.toHaveBeenCalledWith('/api/access-ports', expect.objectContaining({ method: 'POST' }))
    await user.click(screen.getByRole('button', { name: '关闭独立端口窗口' }))

    await user.click(screen.getByRole('button', { name: '新建端口' }))
    await user.type(screen.getByPlaceholderText('例如：独立浏览器 01'), '独立浏览器 02')

    await user.click(screen.getByRole('button', { name: '绑定出口' }))
    await user.click(await screen.findByRole('option', { name: /jp-socks-2/ }))

    await user.click(screen.getByRole('button', { name: '创建端口' }))

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/access-ports',
        expect.objectContaining({
          method: 'POST',
          body: expect.stringContaining('"outbound":"jp-socks-2"'),
        }),
      )
    })
    expect(await screen.findByText('独立浏览器 02')).toBeInTheDocument()

    // Switch to custom rules sub-tab within 分流隔离 and add a rule
    await user.click(screen.getByRole('button', { name: /自定义规则/ }))
    await user.click(screen.getByRole('button', { name: '新建规则' }))
    await user.type(screen.getByLabelText('匹配值'), 'openai.com')
    await user.click(screen.getByRole('button', { name: '添加规则' }))

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/rules',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ field: 'domain_suffix', value: 'openai.com', target: 'proxy' }),
        }),
      )
    })
    expect(await screen.findByText('openai.com')).toBeInTheDocument()
  })

  it('switches route mode on Overview, shows minimal sidebar status pill, assigns LAN device policy, jumps via CommandPalette (⌘K), and keeps Settings free of duplicate controls', async () => {
    let routeMode = 'rule'
    const fetchMock = rs.fn(async (input, init?: RequestInit) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({
          success: true,
          data: statusMock({ running: true, ready: true, route_mode: routeMode as 'rule' | 'global' }),
        })
      }
      if (url === '/api/subs') return jsonResponse({ success: true, data: [subMock()] })
      if (url === '/api/nodes') return jsonResponse({ success: true, data: [nodeMock({ tag: 'us-vip' })] })
      if (url === '/api/rules') return jsonResponse({ success: true, data: [] })
      if (url === '/api/terminals') {
        return jsonResponse({
          success: true,
          data: [{ ip: '192.168.8.214', name: 'NAS 主机', department: '书房', dhcp_hostname: 'NAS-01' }],
        })
      }
      if (url === '/api/terminals/assign' && init?.method === 'POST') {
        return jsonResponse({ success: true, message: 'Terminal routing updated' })
      }
      if (url === '/api/access-ports') return jsonResponse({ success: true, data: [] })
      if (url === '/api/route-mode' && init?.method === 'POST') {
        routeMode = JSON.parse(String(init.body)).route_mode
        return jsonResponse({ success: true, message: 'Updated' })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.51.3', latest: null, has_update: false } })
      }
      if (url === '/api/ai/status') {
        return jsonResponse({
          success: true,
          data: {
            key: { configured: false },
            plugin: {
              state: 'not_installed',
              binary_path: '/var/lib/harbor/ai/harbor-ai',
              expected_version: '0.57.0',
              min_free_disk_bytes: 209715200,
              disk_space_ok: true,
              install_stage: 'idle',
              downloaded_bytes: 0,
            },
            process_running: false,
            active_turn: false,
          },
        })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({ proxies: { proxy: { type: 'Selector', now: 'us-vip', all: ['us-vip'] } } })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({ connections: [], uploadTotal: 0, downloadTotal: 0 })
      }
      if (url.includes('/delay')) return jsonResponse({ delay: 38 })
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    stubMatchMedia()
    const user = userEvent.setup()
    render(() => <App />)

    const nav = await screen.findByRole('navigation', { name: '主导航' })
    // Switch route mode on Overview home page (single global home; sidebar holds only minimal status pill)
    const overviewModeGroup = await screen.findByRole('group', { name: '分流模式切换' })
    const sidebar = screen.getByRole('complementary', { name: '侧边栏' })
    expect(sidebar.contains(overviewModeGroup)).toBe(false)
    expect(within(sidebar).getByRole('button', { name: /全局状态：运行中，规则分流/ })).toBeInTheDocument()

    fireEvent.click(within(overviewModeGroup).getByRole('button', { name: '全局代理' }))
    flush()
    expect(await screen.findByRole('dialog', { name: '切换为全局代理' })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '确认' }))

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/route-mode',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ route_mode: 'global' }),
        }),
      )
    })

    await user.click(within(nav).getByRole('button', { name: /分流隔离/ }))
    const seatPicker = await screen.findByRole('button', { name: /设置 NAS 主机 \(192\.168\.8\.214\) 出口策略/ })
    await user.click(seatPicker)
    await user.click(await screen.findByRole('option', { name: /禁止走代理/ }))

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/terminals/assign',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ ip: '192.168.8.214', mode: 'block_overseas' }),
        }),
      )
    })

    // Open CommandPalette via Ctrl+K shortcut and jump directly to 节点源管理
    fireEvent.keyDown(window, { key: 'k', ctrlKey: true })
    expect(await screen.findByRole('dialog', { name: '命令面板' })).toBeInTheDocument()
    await user.type(screen.getByRole('textbox', { name: '搜索命令或节点' }), '节点源管理')
    await user.click(await screen.findByRole('option', { name: /前往 节点源管理/ }))

    expect(await screen.findByRole('region', { name: '订阅源' })).toBeInTheDocument()
    expect(screen.getByRole('region', { name: '手动节点' })).toBeInTheDocument()

    // Navigate to 系统设置 and verify Built-in AI panel replaces external MCP & no duplicate route-mode group exists
    await user.click(within(nav).getByRole('button', { name: /系统设置/ }))
    expect(await screen.findByText('内置 DeepSeek AI 助手')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /打开 AI 助手/ })).toBeInTheDocument()
    expect(screen.queryByRole('switch', { name: 'MCP 端点开关' })).toBeNull()
    expect(screen.queryByRole('group', { name: '分流模式设置' })).toBeNull()
    expect(screen.queryByRole('group', { name: '分流模式切换' })).toBeNull()

    // Clicking the minimal bottom-left status pill jumps back to Overview home page
    await user.click(within(sidebar).getByRole('button', { name: /全局状态：运行中，全局代理/ }))
    expect(await screen.findByRole('heading', { name: '总览' })).toBeInTheDocument()
    expect(screen.getAllByRole('group', { name: '分流模式切换' })).toHaveLength(1)

    // Overview stays free of PID/MCP clutter and surfaces saved LAN devices directly in 分流隔离与节点源
    expect(screen.queryByText(/^PID\s+\d+/)).toBeNull()
    expect(screen.queryByText(/MCP\s+(已开启|未开启)/)).toBeNull()
    expect(screen.queryByRole('group', { name: '活跃快照维度' })).toBeNull()
    const routingOpsCard = screen.getByRole('region', { name: '分流隔离与节点源' })
    expect(within(routingOpsCard).getByText('NAS 主机')).toBeInTheDocument()
    await user.click(within(routingOpsCard).getByRole('button', { name: /NAS 主机/ }))
    expect(await screen.findByRole('heading', { name: '分流隔离' })).toBeInTheDocument()

    // Verify 4-state motion policy selector in Settings persists and syncs root dataset
    await user.click(within(nav).getByRole('button', { name: /系统设置/ }))
    const motionGroup = await screen.findByRole('group', { name: '界面动效' })
    await user.click(within(motionGroup).getByRole('button', { name: '精简' }))
    expect(document.documentElement.dataset.motionProfile).toBe('reduced')
    expect(window.localStorage.getItem('harbor-motion')).toBe('reduced')
  })

  it('supports independent single-node probe, cancellable batch speed test, latency sort, and 1-click auto-to-manual exit lock', async () => {
    const jpSlow = '🇯🇵 东京标准 01 [1.5x]'
    const jpFast = '🇯🇵 大阪极速 02'
    const jpStuck = '🇯🇵 名古屋专线 03'
    let nodeSelect: 'fastest_jp' | 'manual' = 'fastest_jp'
    let currentExit = jpSlow
    let resolveStuckProbe!: (value: ReturnType<typeof jsonResponse>) => void
    const stuckProbe = new Promise<ReturnType<typeof jsonResponse>>((resolve) => {
      resolveStuckProbe = resolve
    })

    const fetchMock = rs.fn(async (input, init?: RequestInit) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({
          success: true,
          data: statusMock({
            running: true,
            ready: true,
            node_select: nodeSelect,
            requested_node_select: nodeSelect,
          }),
        })
      }
      if (url === '/api/subs') return jsonResponse({ success: true, data: [subMock()] })
      if (url === '/api/nodes' || url === '/api/rules' || url === '/api/terminals' || url === '/api/access-ports') {
        return jsonResponse({ success: true, data: [] })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.51.3', latest: null, has_update: false } })
      }
      if (url === '/api/ai/status') {
        return jsonResponse({
          success: true,
          data: {
            key: { configured: false },
            plugin: {
              state: 'not_installed',
              binary_path: '/var/lib/harbor/ai/harbor-ai',
              expected_version: '0.57.0',
              min_free_disk_bytes: 209715200,
              disk_space_ok: true,
              install_stage: 'idle',
              downloaded_bytes: 0,
            },
            process_running: false,
            active_turn: false,
          },
        })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({
          proxies: {
            proxy: {
              type: nodeSelect === 'manual' ? 'Selector' : 'URLTest',
              now: currentExit,
              all: [jpSlow, jpFast, jpStuck],
            },
            [jpSlow]: { type: 'Hysteria2' },
            [jpFast]: { type: 'VLESS' },
            [jpStuck]: { type: 'Trojan' },
          },
        })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({ connections: [], uploadTotal: 0, downloadTotal: 0 })
      }
      if (url.includes(encodeURIComponent(jpSlow)) && url.includes('/delay')) {
        return jsonResponse({ delay: 165 })
      }
      if (url.includes(encodeURIComponent(jpFast)) && url.includes('/delay')) {
        return jsonResponse({ delay: 34 })
      }
      if (url.includes(encodeURIComponent(jpStuck)) && url.includes('/delay')) {
        init?.signal?.addEventListener('abort', () => resolveStuckProbe(jsonResponse({}, 499)))
        return stuckProbe
      }
      if (url === '/api/node-select' && init?.method === 'POST') {
        nodeSelect = 'manual'
        return jsonResponse({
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
      if (url === '/api/proxy/switch' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body))
        currentExit = body.name
        return jsonResponse({
          success: true,
          data: { persisted: true },
        })
      }
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    stubMatchMedia()
    const user = userEvent.setup()
    const { container } = render(() => <App />)

    await user.click(await screen.findByRole('button', { name: /切换节点/ }))
    const matrix = await screen.findByRole('group', { name: '候选节点列表' })
    expect(within(matrix).getByText('Hy2')).toBeInTheDocument()
    expect(within(matrix).getByText('1.5x')).toBeInTheDocument()
    expect(within(matrix).getByText('VLESS')).toBeInTheDocument()

    // Fixed workbench keeps topbar free of right-side controls (Top-Right Sanctuary)
    // and fuses strategy, sort & batch speed-test controls directly into the workbench header
    const workbench = container.querySelector('.nodes-workbench') as HTMLElement | null
    const topbar = container.querySelector('.nodes-topbar') as HTMLElement | null
    const workbenchHead = workbench?.querySelector('.nodes-workbench-head') as HTMLElement | null
    expect(topbar).toBeInTheDocument()
    expect(topbar?.querySelector('.nodes-topbar-right')).toBeNull()
    expect(within(topbar!).queryByRole('button', { name: '选路方式' })).toBeNull()
    expect(within(topbar!).queryByRole('button', { name: '批量测速' })).toBeNull()
    expect(within(workbenchHead!).getByRole('button', { name: '选路方式' })).toBeInTheDocument()
    expect(within(workbenchHead!).getByRole('group', { name: '节点排序方式' })).toBeInTheDocument()
    expect(within(workbenchHead!).getByRole('button', { name: '批量测速' })).toBeInTheDocument()
    expect(workbench?.querySelector('.nodes-workbench-body')?.contains(matrix)).toBe(true)
    expect(matrix.querySelector('.node-latency-meter')).toBeNull()
    expect(matrix.querySelector('.node-card.selected .node-selected-check')).toBeInTheDocument()

    // 1. Independent single-node probe does NOT switch strategy or exit node
    await user.click(within(matrix).getByRole('button', { name: '测速节点 大阪极速 02' }))
    expect(await within(matrix).findByText('34 ms')).toBeInTheDocument()
    expect(fetchMock.mock.calls.some(([u]) => u === '/api/node-select' || u === '/api/proxy/switch')).toBe(false)

    // 2. Batch speed test shows progress & cancel button; stopping preserves finished probes
    await user.click(screen.getByRole('button', { name: '批量测速' }))
    const stopBtn = await screen.findByRole('button', { name: '停止测速' })
    await waitFor(() => {
      expect(within(matrix).getByText('165 ms')).toBeInTheDocument()
    })
    await user.click(stopBtn)
    expect(await screen.findByRole('button', { name: '批量测速' })).toBeInTheDocument()

    // 3. Sort by latency places 34 ms node ahead of 165 ms node and untested node
    const sortGroup = screen.getByRole('group', { name: '节点排序方式' })
    await user.click(within(sortGroup).getByRole('button', { name: /按延迟/ }))
    const cardNames = Array.from(container.querySelectorAll('.node-card-name')).map((el) => el.textContent)
    expect(cardNames).toEqual(['大阪极速 02', '东京标准 01 [1.5x]', '名古屋专线 03'])

    // 4. Clicking a node card body while in fastest_jp mode switches to manual + locks that node in 1 step
    const selectFastBtn = within(matrix).getByRole('button', { name: /大阪极速 02.*VLESS/ })
    await user.click(selectFastBtn)
    await waitFor(() => {
      const posts = fetchMock.mock.calls.filter(([, options]) => options?.method === 'POST')
      expect(posts.map(([u]) => u)).toEqual(['/api/node-select', '/api/proxy/switch'])
    })
  })

  it('enforces proximity and top-right sanctuary across Sources, Routing, Connections, and alert banners', async () => {
    const fetchMock = rs.fn(async (input) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({
          success: true,
          data: statusMock({
            running: true,
            ready: true,
            node_select: 'fastest_hk',
            requested_node_select: 'fastest_hk',
            multiplier_options: ['2', '5'],
            max_multiplier: '5',
          }),
        })
      }
      if (url === '/api/subs') return jsonResponse({ success: true, data: [subMock()] })
      if (url === '/api/nodes') return jsonResponse({ success: true, data: [nodeMock({ tag: 'hk-01' })] })
      if (url === '/api/rules') return jsonResponse({ success: true, data: [] })
      if (url === '/api/terminals') {
        return jsonResponse({
          success: true,
          data: [{ ip: '192.168.8.10', name: '设计工作站' }],
        })
      }
      if (url === '/api/access-ports') {
        return jsonResponse({
          success: true,
          data: [{ id: 'ap-20101', name: '端口 A', port: 20101, outbound: 'missing-node', has_auth: false, blocked: true }],
        })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.53.0', latest: null, has_update: false } })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({
          proxies: { proxy: { type: 'URLTest', now: 'hk-01', all: ['hk-01'] } },
        })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({ connections: [], uploadTotal: 0, downloadTotal: 0 })
      }
      if (url.includes('/delay')) return jsonResponse({ delay: 28 })
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    stubMatchMedia()
    const user = userEvent.setup()
    const { container } = render(() => <App />)

    // 1. Alert banner renders AFTER the page header on Overview & Nodes (never above window-chrome zone)
    const overviewHeader = (await screen.findByRole('heading', { name: '总览' })).closest('header')!
    const alertBanner = await screen.findByRole('alert')
    expect(overviewHeader.compareDocumentPosition(alertBanner) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()

    const nav = screen.getByRole('navigation', { name: '主导航' })
    await user.click(within(nav).getByRole('button', { name: /代理节点/ }))
    const nodesHeader = (await screen.findByRole('heading', { name: '代理节点' })).closest('header')!
    const nodesAlert = await screen.findByRole('alert')
    expect(nodesHeader.compareDocumentPosition(nodesAlert) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(within(nodesHeader).queryByRole('button', { name: '最高倍率限制' })).toBeNull()

    // Multiplier selector lives inside the node workbench head alongside strategy
    const poolSection = screen.getByRole('region', { name: '默认代理出口' })
    expect(within(poolSection).getByRole('button', { name: '选路方式' })).toBeInTheDocument()
    expect(within(poolSection).getByRole('button', { name: '最高倍率限制' })).toBeInTheDocument()

    // 2. NodesView -> 节点源管理: creation actions live inside their own cards, not top-right header
    await user.click(screen.getByRole('button', { name: /节点源管理/ }))
    const subsRegion = await screen.findByRole('region', { name: '订阅源' })
    const manualRegion = screen.getByRole('region', { name: '手动节点' })
    expect(within(nodesHeader).queryByRole('button', { name: '添加订阅' })).toBeNull()
    expect(within(nodesHeader).queryByRole('button', { name: '添加节点' })).toBeNull()
    expect(within(subsRegion).getByRole('button', { name: '添加订阅' })).toBeInTheDocument()
    expect(within(manualRegion).getByRole('button', { name: '添加节点' })).toBeInTheDocument()
    expect(subsRegion.querySelector('.grid-table-head.grid-subs')).toBeInTheDocument()
    expect(manualRegion.querySelector('.grid-table-head.grid-manual-nodes')).toBeInTheDocument()

    // 3. RoutingView: page header carries title + tabs only; each table owns its search, filter, CTA & CSS Grid header
    await user.click(within(nav).getByRole('button', { name: /分流隔离/ }))
    const routingHeader = (await screen.findByRole('heading', { name: '分流隔离' })).closest('header')!
    expect(container.querySelector('.studio-toolbar')).toBeNull()
    expect(within(routingHeader).queryByRole('button', { name: '新建端口' })).toBeNull()
    const portsRegion = screen.getByRole('region', { name: '独立代理端口列表' })
    expect(within(portsRegion).getByRole('searchbox', { name: '搜索独立端口' })).toBeInTheDocument()
    expect(within(portsRegion).getByRole('button', { name: '新建端口' })).toBeInTheDocument()
    expect(portsRegion.querySelector('.grid-table-head.grid-ports')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: /局域网设备/ }))
    const devicesRegion = screen.getByRole('region', { name: '局域网设备列表' })
    expect(within(routingHeader).queryByRole('button', { name: '登记设备' })).toBeNull()
    expect(within(devicesRegion).getByRole('searchbox', { name: '搜索局域网设备' })).toBeInTheDocument()
    expect(within(devicesRegion).getByRole('button', { name: '按出口策略筛选' })).toBeInTheDocument()
    expect(within(devicesRegion).getByRole('button', { name: '登记设备' })).toBeInTheDocument()
    expect(devicesRegion.querySelector('.grid-table-head.grid-devices')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: /自定义规则/ }))
    const rulesRegion = screen.getByRole('region', { name: '自定义规则列表' })
    expect(within(routingHeader).queryByRole('button', { name: '新建规则' })).toBeNull()
    expect(within(rulesRegion).getByRole('searchbox', { name: '搜索规则' })).toBeInTheDocument()
    expect(within(rulesRegion).getByRole('button', { name: '新建规则' })).toBeInTheDocument()

    // 4. ConnectionsView & SettingsView use the same single-row workspace-topbar rail
    await user.click(within(nav).getByRole('button', { name: /实时连接/ }))
    const connHeader = (await screen.findByRole('heading', { name: '实时连接' })).closest('header')!
    expect(connHeader).toHaveClass('workspace-topbar')
    const connRegion = screen.getByRole('region', { name: '实时连接列表' })
    expect(within(connHeader).queryByRole('button', { name: '连接检查' })).toBeNull()
    expect(within(connRegion).getByRole('button', { name: '连接检查' })).toBeInTheDocument()
    expect(within(connRegion).getByRole('group', { name: '出口通道筛选' })).toBeInTheDocument()
    expect(within(connRegion).getByRole('searchbox', { name: '搜索实时连接' })).toBeInTheDocument()

    await user.click(within(nav).getByRole('button', { name: /系统设置/ }))
    const settingsHeader = (await screen.findByRole('heading', { name: '系统设置' })).closest('header')!
    expect(settingsHeader).toHaveClass('workspace-topbar')
  })

  it('renders failed subscription error once in the address column without duplicating it in status column', async () => {
    const secretError = 'Subscription server returned HTTP error for https://api.linkcube.dev/sub?target=clash&token=top-secret-xyz: HTTP status client error (403 Forbidden) for url (https://api.linkcube.dev/sub?target=clash&token=top-secret-xyz)'
    const fetchMock = rs.fn(async (input) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({
          success: true,
          data: statusMock({ running: true, ready: true, node_select: 'manual', requested_node_select: 'manual' }),
        })
      }
      if (url === '/api/subs') {
        return jsonResponse({
          success: true,
          data: [
            subMock({
              url: 'https://api.linkcube.dev/sub?target=clash&token=top-secret-xyz',
              success: false,
              state: 'failed',
              node_count: 0,
              disabled_count: 0,
              failure_kind: 'http',
              error: secretError,
            }),
            subMock({
              url: 'https://cached.example.com/sub?token=keep-secret',
              success: false,
              state: 'failed',
              node_count: 12,
              disabled_count: 2,
              failure_kind: 'timeout',
              error: 'Request timeout',
            }),
          ],
        })
      }
      if (url === '/api/nodes') return jsonResponse({ success: true, data: [] })
      if (url === '/api/rules') return jsonResponse({ success: true, data: [] })
      if (url === '/api/terminals') return jsonResponse({ success: true, data: [] })
      if (url === '/api/access-ports') return jsonResponse({ success: true, data: [] })
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.55.1', latest: null, has_update: false } })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({ proxies: { proxy: { type: 'Selector', now: 'hk-01', all: ['hk-01'] } } })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({ connections: [], uploadTotal: 0, downloadTotal: 0 })
      }
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    stubMatchMedia()
    const user = userEvent.setup()
    render(() => <App />)

    const nav = await screen.findByRole('navigation', { name: '主导航' })
    await user.click(within(nav).getByRole('button', { name: /代理节点/ }))
    await user.click(await screen.findByRole('button', { name: /节点源管理/ }))
    const subsRegion = await screen.findByRole('region', { name: '订阅源' })
    const rows = subsRegion.querySelectorAll('.hairline-row.grid-subs')
    expect(rows).toHaveLength(2)

    const httpFailedRow = rows[0] as HTMLElement
    const httpMain = httpFailedRow.querySelector('.row-main') as HTMLElement
    const httpMeta = httpFailedRow.querySelector('.row-meta') as HTMLElement
    expect(httpMain).toHaveTextContent('403 Forbidden')
    expect(httpMain).not.toHaveTextContent('top-secret-xyz')
    expect(httpMain).not.toHaveTextContent('for url (')
    expect(httpMeta).toHaveTextContent('拉取失败')
    expect(httpMeta).toHaveTextContent('HTTP 响应异常')
    expect(httpMeta).not.toHaveTextContent('403 Forbidden')

    const cachedFailedRow = rows[1] as HTMLElement
    const cachedMeta = cachedFailedRow.querySelector('.row-meta') as HTMLElement
    expect(cachedMeta).toHaveTextContent('拉取失败')
    expect(cachedMeta).toHaveTextContent('缓存 10 / 12 节点')
    expect(cachedMeta).not.toHaveTextContent('Request timeout')
  })

  it('polls connections on mobile without rules/ports, renders live Overview sparkline and resets on WS close, and supports default-exit probe & strategy controls', async () => {
    class MockTrafficSocket {
      static CONNECTING = 0
      static OPEN = 1
      static instances: MockTrafficSocket[] = []
      readyState = 1
      onopen: (() => void) | null = null
      onclose: (() => void) | null = null
      onerror: (() => void) | null = null
      onmessage: ((event: { data: string }) => void) | null = null
      constructor() { MockTrafficSocket.instances.push(this) }
      close() { this.readyState = 3 }
    }

    let nodeSelect: NodeSelect = 'fastest_jp'
    let maxMultiplier: string | null = '2'
    const fetchMock = rs.fn(async (input, init?: RequestInit) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({
          success: true,
          data: statusMock({
            ready: true,
            running: true,
            route_mode: 'rule',
            node_select: nodeSelect,
            requested_node_select: nodeSelect,
            max_multiplier: maxMultiplier,
            multiplier_options: ['1', '2', '3'],
          }),
        })
      }
      if (url === '/api/subs') {
        return jsonResponse({ success: true, data: [subMock({ url: 'https://sub.example.com/yaml' })] })
      }
      if (url === '/api/nodes' || url === '/api/rules' || url === '/api/terminals' || url === '/api/access-ports') {
        return jsonResponse({ success: true, data: [] })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.55.1', latest: null, has_update: false } })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({
          proxies: {
            proxy: { type: 'URLTest', now: '🇯🇵 东京 01', all: ['🇯🇵 东京 01', '🇭🇰 香港 02'] },
            '🇯🇵 东京 01': { type: 'Trojan', history: [] },
            '🇭🇰 香港 02': { type: 'Hysteria2', history: [] },
          },
        })
      }
      if (url.startsWith('/api/clash/proxies/') && url.includes('/delay')) {
        return jsonResponse({ delay: 88 })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({
          uploadTotal: 25_000_000,
          downloadTotal: 99_999_999,
          connections: [
            {
              id: 'conn-direct-bili',
              upload: 1024 * 1024,
              download: 50 * 1024 * 1024,
              start: '2026-12-17T02:00:00Z',
              chains: ['direct'],
              rule: 'rule_set=chinasite => route(direct)',
              rulePayload: '',
              metadata: { host: 'upos.bilivideo.com', network: 'tcp', destinationPort: '443', sourceIP: '192.168.8.10' },
            },
            {
              id: 'conn-mobile-1',
              upload: 512,
              download: 4096,
              start: '2026-12-17T02:00:00Z',
              chains: ['🇯🇵 东京 01', 'proxy'],
              rule: 'final',
              rulePayload: '',
              metadata: { host: 'example.com', network: 'tcp', destinationPort: '443', sourceIP: '192.168.8.10' },
            },
          ],
        })
      }
      if (url === '/api/max-multiplier' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body || '{}')) as { max_multiplier: string | null }
        maxMultiplier = body.max_multiplier
        return jsonResponse({ success: true, message: 'updated' })
      }
      if (url === '/api/node-select' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body || '{}')) as { node_select: NodeSelect }
        nodeSelect = body.node_select
        return jsonResponse({ success: true, message: 'updated' })
      }
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    rs.stubGlobal('WebSocket', MockTrafficSocket)
    stubMatchMedia(true)
    const user = userEvent.setup()
    const { container } = render(() => <App />)

    // Mobile header (brand + status + route mode) and 5-item mobile bottom dock render
    expect(await screen.findByRole('heading', { name: '总览' })).toBeInTheDocument()
    const mobileNav = screen.getByRole('navigation', { name: '主导航' })
    expect(mobileNav).toHaveClass('mobile-dock')
    expect(within(mobileNav).getAllByRole('button')).toHaveLength(5)
    expect(container.querySelector('.mobile-topbar-status')).toHaveTextContent('运行中·规则分流')

    // Even on mobile with zero rules & zero access ports, /api/clash/connections populates Overview
    // while strictly filtering out direct connections, direct labels, and direct totals
    expect(await screen.findByText('example.com')).toBeInTheDocument()
    expect(fetchMock).toHaveBeenCalledWith('/api/clash/connections', expect.anything())
    expect(screen.queryByText('upos.bilivideo.com')).toBeNull()
    expect(container.querySelector('.conn-ratio-bar')).toBeNull()
    const trafficSection = screen.getByRole('region', { name: '代理实时流量' })
    expect(trafficSection).not.toHaveTextContent('直连')

    // Live WebSocket frames drive pure-proxy KPI speeds, session totals, and SVG waveform; disconnect clears state
    expect(MockTrafficSocket.instances.length).toBeGreaterThanOrEqual(1)
    const ws = MockTrafficSocket.instances[0]
    ws.onopen?.()
    ws.onmessage?.({ data: JSON.stringify({ up: 1024, down: 4096, upTotal: 32768, downTotal: 1048576 }) })
    ws.onmessage?.({ data: JSON.stringify({ up: 2048, down: 8192, upTotal: 65536, downTotal: 2097152 }) })
    flush()
    expect(container.querySelector('path.overview-chart-line.down')).toBeInTheDocument()
    expect(container.querySelector('path.overview-chart-line.up')).toBeInTheDocument()
    expect(screen.getByText('8.0 KB/s')).toBeInTheDocument()
    expect(within(trafficSection).getByText('2.0 MB')).toBeInTheDocument()
    expect(within(trafficSection).getByText('64.0 KB')).toBeInTheDocument()

    ws.onclose?.()
    flush()
    expect(container.querySelector('path.overview-chart-line.down')).toBeNull()
    expect(screen.getByText('正在采样实时流量趋势…')).toBeInTheDocument()

    // Default exit probe & multiplier selector on Overview
    const probeBtn = screen.getByRole('button', { name: /测速当前出口/ })
    expect(probeBtn).toHaveClass('untested')
    await user.click(probeBtn)
    expect(await screen.findByText('88 ms')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '最高倍率限制' }))
    await user.click(await screen.findByRole('option', { name: '≤ 1x' }))
    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/max-multiplier',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ max_multiplier: '1' }),
        }),
      )
    })

    // Switching to ConnectionsView still preserves its dual proxy/direct topbar pills & ratio bar
    await user.click(within(mobileNav).getByRole('button', { name: /连接/ }))
    expect(await screen.findByRole('heading', { name: '实时连接' })).toBeInTheDocument()
    expect(container.querySelector('.conn-telemetry-strip .conn-ratio-bar')).toBeInTheDocument()
    expect(await screen.findByText('upos.bilivideo.com')).toBeInTheDocument()
  })

  it('shows transitional starting status when running is true before ready becomes true', async () => {
    const fetchMock = rs.fn(async (input) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({
          success: true,
          data: statusMock({ running: true, ready: false, initializing: false }),
        })
      }
      if (url === '/api/subs') {
        return jsonResponse({ success: true, data: [subMock({ url: 'https://sub.example.com/yaml' })] })
      }
      if (url === '/api/nodes' || url === '/api/rules' || url === '/api/terminals' || url === '/api/access-ports') {
        return jsonResponse({ success: true, data: [] })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.55.1', latest: null, has_update: false } })
      }
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    stubMatchMedia(false)
    render(() => <App />)

    expect(await screen.findByRole('heading', { name: '启动中' })).toBeInTheDocument()
    const sidebar = screen.getByRole('complementary', { name: '侧边栏' })
    expect(within(sidebar).getByRole('button', { name: '全局状态：启动中' })).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: '已停止' })).toBeNull()
  })

  it('computes traffic chart geometry across 0, 1, 2, and 60 samples', () => {
    expect(buildTrafficChartGeometry([])).toEqual({
      downLine: '',
      downArea: '',
      upLine: '',
      peak: 0,
      hasPoints: false,
    })

    expect(buildTrafficChartGeometry([{ up: 500, down: 1500 }])).toEqual({
      downLine: '',
      downArea: '',
      upLine: '',
      peak: 1500,
      hasPoints: true,
    })

    const two = buildTrafficChartGeometry([
      { up: 1000, down: 4000 },
      { up: 2000, down: 2000 },
    ])
    expect(two.peak).toBe(4000)
    expect(two.downLine).toMatch(/^M[\d.]+ [\d.]+ L600 [\d.]+$/)
    expect(two.downArea).toContain('Z')
    expect(two.lastDownPct).toBeGreaterThan(0)
    expect(two.lastUpPct).toBeGreaterThan(0)

    const sixty = buildTrafficChartGeometry(
      Array.from({ length: 60 }, (_, idx) => ({ up: idx * 10, down: idx * 100 })),
    )
    expect(sixty.downLine.startsWith('M0 ')).toBe(true)
    expect(sixty.downLine).toContain(' L600 ')
  })
})
