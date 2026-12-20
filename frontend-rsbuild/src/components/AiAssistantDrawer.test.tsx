import { fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, rs } from '@rstest/core'
import App from '../App'
import { resetMotionPolicyForTest } from '../motion'
import { nodeMock, statusMock, subMock } from '../testFixtures'
import type { AiSessionState, AiStatusResponse } from '../types/api'

function jsonResponse(payload: unknown, status = 200) {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => payload,
    text: async () => JSON.stringify(payload),
  }
}

class MockEventSource {
  static instances: MockEventSource[] = []
  url: string
  onmessage: ((event: { data: string }) => void) | null = null
  onerror: (() => void) | null = null
  closed = false

  constructor(url: string) {
    this.url = url
    MockEventSource.instances.push(this)
  }

  emit(payload: unknown) {
    this.onmessage?.({ data: JSON.stringify(payload) })
  }

  close() {
    this.closed = true
  }
}

function stubWideDesktopViewport(width = 1440) {
  Object.defineProperty(window, 'innerWidth', {
    value: width,
    configurable: true,
    writable: true,
  })
  rs.stubGlobal('matchMedia', rs.fn().mockImplementation(() => ({
    matches: false,
    addEventListener: rs.fn(),
    removeEventListener: rs.fn(),
  })))
  window.matchMedia = globalThis.matchMedia
}

describe('Built-in AI Copilot Drawer & Lifecycle Integration', () => {
  afterEach(() => {
    MockEventSource.instances = []
    window.localStorage.removeItem('harbor-ai-thinking')
    rs.unstubAllGlobals()
    resetMotionPolicyForTest()
  })

  it('docks side-by-side without backdrop on wide desktop (Ctrl+J), blocks download on low flash space, and completes 2-step onboarding', async () => {
    stubWideDesktopViewport(1440)
    rs.stubGlobal('EventSource', MockEventSource)

    let aiStatus: AiStatusResponse = {
      key: { configured: false },
      plugin: {
        state: 'not_installed',
        asset_name: 'harbor-ai-linux-amd64-musl.zst',
        binary_path: '/var/lib/harbor/ai/harbor-ai',
        expected_version: '0.57.0',
        min_free_disk_bytes: 200 * 1024 * 1024,
        free_disk_bytes: 64 * 1024 * 1024,
        disk_space_ok: false,
        install_stage: 'idle',
        downloaded_bytes: 0,
      },
      process_running: false,
      active_turn: false,
    }

    const session: AiSessionState = {
      session_id: 'default',
      running: false,
      messages: [],
    }

    const fetchMock = rs.fn(async (input, init?: RequestInit) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({ success: true, data: statusMock({ running: true, ready: true }) })
      }
      if (url === '/api/subs') return jsonResponse({ success: true, data: [subMock()] })
      if (url === '/api/nodes') return jsonResponse({ success: true, data: [nodeMock({ tag: 'jp-01' })] })
      if (url === '/api/rules' || url === '/api/terminals' || url === '/api/access-ports') {
        return jsonResponse({ success: true, data: [] })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.57.0', latest: null, has_update: false } })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({ proxies: { proxy: { type: 'Selector', now: 'jp-01', all: ['jp-01'] } } })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({ connections: [], uploadTotal: 0, downloadTotal: 0 })
      }
      if (url.includes('/delay')) return jsonResponse({ delay: 32 })
      if (url === '/api/ai/status') {
        return jsonResponse({ success: true, data: aiStatus })
      }
      if (url === '/api/ai/session') {
        return jsonResponse({ success: true, data: session })
      }
      if (url === '/api/ai/key' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body))
        expect(body).toEqual({ api_key: 'sk-deepseek-live-8899', verify: true })
        aiStatus = {
          ...aiStatus,
          key: { configured: true, masked_key: 'sk-****8899' },
        }
        return jsonResponse({
          success: true,
          data: { configured: true, masked_key: 'sk-****8899', verified: true },
        })
      }
      if (url === '/api/ai/plugin' && init?.method === 'POST') {
        aiStatus = {
          ...aiStatus,
          plugin: {
            ...aiStatus.plugin,
            state: 'installed',
            installed_version: 'v0.57.0',
            binary_size_bytes: 79_000_000,
            install_stage: 'ready',
          },
        }
        return jsonResponse({ success: true, data: aiStatus.plugin })
      }
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    const user = userEvent.setup()
    const { container } = render(() => <App />)

    expect(await screen.findByRole('heading', { name: '总览' })).toBeInTheDocument()
    // Zero AI HTTP requests before user opens drawer or visits Settings
    expect(fetchMock.mock.calls.some(([u]) => String(u).startsWith('/api/ai/'))).toBe(false)

    // Toggle docked right Copilot drawer via Ctrl+J
    fireEvent.keyDown(window, { key: 'j', ctrlKey: true })
    const drawer = await screen.findByRole('complementary', { name: 'AI 助手' })
    expect(drawer).toHaveClass('is-docked')
    expect(container.querySelector('.ai-drawer-scrim')).toBeNull()
    expect(container.querySelector('.app-layout.has-ai-docked')).toBeInTheDocument()

    // Left workspace stays non-modal & interactive while docked AI drawer is open
    const nav = screen.getByRole('navigation', { name: '主导航' })
    await user.click(within(nav).getByRole('button', { name: /代理节点/ }))
    expect(await screen.findByRole('heading', { name: '代理节点' })).toBeInTheDocument()

    // Low flash space (< 200 MiB) disables online download button and displays warning
    expect(await within(drawer).findByText(/为保护闪存已拦截在线下载/)).toBeInTheDocument()
    const downloadBtn = within(drawer).getByRole('button', { name: '一键下载并启用引擎' })
    expect(downloadBtn).toBeDisabled()

    // Step 1: Save DeepSeek API Key
    await user.type(within(drawer).getByLabelText('DeepSeek API Key'), 'sk-deepseek-live-8899')
    await user.click(within(drawer).getByRole('button', { name: '保存 API Key' }))
    expect(await within(drawer).findByText('sk-****8899')).toBeInTheDocument()

    // Simulate freeing disk space and clicking 重新检测 -> Step 2 download unlocks
    aiStatus = {
      ...aiStatus,
      plugin: {
        ...aiStatus.plugin,
        free_disk_bytes: 512 * 1024 * 1024,
        disk_space_ok: true,
      },
    }
    await user.click(within(drawer).getByRole('button', { name: '重新检测' }))
    await waitFor(() => {
      expect(within(drawer).getByRole('button', { name: '一键下载并启用引擎' })).not.toBeDisabled()
    })
    await user.click(within(drawer).getByRole('button', { name: '一键下载并启用引擎' }))

    // Drawer smoothly transitions into continuous conversation view with clean Top-Right Sanctuary header
    expect(await within(drawer).findByText('Harbor 智能网络助手')).toBeInTheDocument()
    expect(drawer.querySelector('.ai-drawer-header-actions')).toBeNull()
    expect(within(drawer).queryByText('引擎就绪')).toBeNull()
    expect(within(drawer).queryByRole('button', { name: '清空对话' })).toBeNull()
  })

  it('supports alert-banner AI diagnosis, DeepSeek thinking trace, L3 destructive approval card, live workspace sync, and clear session', async () => {
    stubWideDesktopViewport(1440)
    rs.stubGlobal('EventSource', MockEventSource)

    const aiStatus: AiStatusResponse = {
      key: { configured: true, masked_key: 'sk-****1234' },
      plugin: {
        state: 'installed',
        binary_path: '/var/lib/harbor/ai/harbor-ai',
        expected_version: '0.57.0',
        installed_version: 'v0.57.0',
        min_free_disk_bytes: 200 * 1024 * 1024,
        disk_space_ok: true,
        install_stage: 'ready',
        downloaded_bytes: 0,
      },
      process_running: false,
      active_turn: false,
    }

    let session: AiSessionState = {
      session_id: 'default',
      running: false,
      messages: [],
    }

    let serviceRunning = true

    const fetchMock = rs.fn(async (input, init?: RequestInit) => {
      const url = String(input)
      if (url === '/api/status') {
        return jsonResponse({
          success: true,
          data: statusMock({ running: serviceRunning, ready: serviceRunning }),
        })
      }
      if (url === '/api/subs') return jsonResponse({ success: true, data: [subMock()] })
      if (url === '/api/nodes') return jsonResponse({ success: true, data: [nodeMock({ tag: 'hk-01' })] })
      if (url === '/api/rules' || url === '/api/terminals') {
        return jsonResponse({ success: true, data: [] })
      }
      if (url === '/api/access-ports') {
        return jsonResponse({
          success: true,
          data: [{ id: 'ap-1', name: '开发端口', port: 20101, outbound: 'dead-node', has_auth: false, blocked: true }],
        })
      }
      if (url === '/api/version') {
        return jsonResponse({ success: true, data: { current: '0.57.0', latest: null, has_update: false } })
      }
      if (url === '/api/clash/proxies') {
        return jsonResponse({ proxies: { proxy: { type: 'Selector', now: 'hk-01', all: ['hk-01'] } } })
      }
      if (url === '/api/clash/connections') {
        return jsonResponse({ connections: [], uploadTotal: 0, downloadTotal: 0 })
      }
      if (url.includes('/delay')) return jsonResponse({ delay: 25 })
      if (url === '/api/ai/status') return jsonResponse({ success: true, data: aiStatus })
      if (url === '/api/ai/session') return jsonResponse({ success: true, data: session })
      if (url === '/api/ai/messages' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body)) as { prompt: string; thinking: boolean }
        session = {
          session_id: 'default',
          running: true,
          messages: [
            ...session.messages,
            {
              id: `u-${session.messages.length + 1}`,
              role: 'user',
              content: body.prompt,
              thinking_enabled: body.thinking,
              tool_calls: [],
              created_at_ms: 1000,
            },
            {
              id: `a-${session.messages.length + 2}`,
              role: 'assistant',
              content: '',
              reasoning: body.thinking ? '先读取独立端口状态与节点池列表…' : undefined,
              thinking_enabled: body.thinking,
              tool_calls: [
                {
                  id: 'tc-1',
                  name: 'list_access_ports',
                  label: '查询独立代理端口',
                  arguments: {},
                  status: 'completed',
                  result_summary: '发现 1 个熔断阻断端口',
                  is_mutating: false,
                  requires_approval: false,
                },
              ],
              created_at_ms: 1001,
            },
          ],
        }
        return jsonResponse({ success: true, data: session })
      }
      if (url === '/api/ai/approvals' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body)) as { approval_id: string; approved: boolean }
        expect(body).toEqual({ approval_id: '42', approved: true })
        serviceRunning = false
        session = {
          session_id: 'default',
          running: false,
          messages: [
            ...session.messages,
            {
              id: 'a-approved',
              role: 'assistant',
              content: '已按您的确认停止代理服务。',
              thinking_enabled: true,
              tool_calls: [
                {
                  id: 'tc-stop',
                  name: 'stop_service',
                  label: '停止代理服务',
                  arguments: {},
                  status: 'completed',
                  result_summary: '代理服务已停止',
                  is_mutating: true,
                  requires_approval: true,
                },
              ],
              created_at_ms: 2000,
            },
          ],
        }
        return jsonResponse({ success: true, data: session })
      }
      if (url === '/api/ai/clear' && init?.method === 'POST') {
        session = { session_id: 'default', running: false, messages: [] }
        return jsonResponse({ success: true, data: session })
      }
      throw new Error(`Unexpected request: ${url}`)
    })

    rs.stubGlobal('fetch', fetchMock)
    const user = userEvent.setup()
    render(() => <App />)

    // Click "AI 排查" directly on global circuit-breaker alert banner
    const alertBanner = await screen.findByRole('alert')
    await user.click(within(alertBanner).getByRole('button', { name: 'AI 排查' }))

    const drawer = await screen.findByRole('complementary', { name: 'AI 助手' })
    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/ai/messages',
        expect.objectContaining({
          method: 'POST',
          body: expect.stringContaining('防回退阻断'),
        }),
      )
    })
    expect(await within(drawer).findByText('查询独立代理端口')).toBeInTheDocument()

    // Simulate SSE turn completion + parked L3 approval on next turn with Deep Thinking enabled
    const sse = MockEventSource.instances[0]
    expect(sse).toBeTruthy()
    sse.emit({
      type: 'turn_finished',
      session: {
        ...session,
        running: false,
        messages: session.messages.map((m) => (
          m.role === 'assistant'
            ? { ...m, content: '发现 `开发端口 (:20101)` 绑定的 `dead-node` 不存在。\n- 建议改绑 `hk-01`' }
            : m
        )),
      },
    })

    expect(await within(drawer).findByText(/建议改绑/)).toBeInTheDocument()

    // Enable "深度思考" toggle and send a destructive command ("停止代理服务")
    const thinkingSwitch = within(drawer).getByRole('switch', { name: '深度思考' })
    await user.click(thinkingSwitch)
    expect(thinkingSwitch).toHaveAttribute('aria-checked', 'true')
    expect(window.localStorage.getItem('harbor-ai-thinking')).toBe('1')

    const composer = within(drawer).getByRole('textbox', { name: '向 AI 助手提问或粘贴分享链接' })
    await user.type(composer, '帮我停止代理服务')
    await user.click(within(drawer).getByRole('button', { name: '发送' }))

    expect(await within(drawer).findByText('思考过程')).toBeInTheDocument()

    // Emit turn_parked with L3 stop_service approval card
    sse.emit({
      type: 'turn_parked',
      session: {
        ...session,
        running: false,
        pending_approval: {
          approval_id: '42',
          tool_call_id: 'tc-stop',
          tool_name: 'stop_service',
          title: '停止 Harbor 代理服务',
          impact: '停止后透明分流与所有独立代理端口将暂停转发。',
          arguments: {},
          created_at_ms: 1500,
        },
      },
    })

    const approvalRegion = await within(drawer).findByRole('region', { name: '待确认高危操作' })
    expect(within(approvalRegion).getByText('停止 Harbor 代理服务')).toBeInTheDocument()
    await user.click(within(approvalRegion).getByRole('button', { name: '批准执行' }))

    expect(await within(drawer).findByText('已按您的确认停止代理服务。')).toBeInTheDocument()

    // Clear continuous session via bottom composer clear pill -> disappears once empty
    await user.click(within(drawer).getByRole('button', { name: '清空对话' }))
    expect(await within(drawer).findByText('Harbor 智能网络助手')).toBeInTheDocument()
    expect(within(drawer).queryByRole('button', { name: '清空对话' })).toBeNull()
  })
})
