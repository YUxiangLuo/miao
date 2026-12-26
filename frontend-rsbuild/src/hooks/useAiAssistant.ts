import { createEffect, createMemo, createSignal, onSettled, untrack } from 'solid-js'
import { API_HEADERS } from '../utils'
import { fetchJson, WRITE_TIMEOUT_MS } from './request'
import type { useAppData } from './useAppData'
import { useLatestRequest } from './useLatestRequest'
import type {
  AiPluginStatus,
  AiSessionState,
  AiStatusResponse,
  ApiResponse,
  ResolveAiApprovalRequest,
  SaveAiKeyRequest,
  SaveAiKeyResponse,
  SendAiMessageRequest,
} from '../types/api'

type AppData = ReturnType<typeof useAppData>

const THINKING_STORAGE_KEY = 'harbor-ai-thinking'
const PLUGIN_INSTALL_TIMEOUT_MS = 300_000
const PLUGIN_POLL_MS = 450
const SESSION_FALLBACK_POLL_MS = 750

export const INITIAL_AI_STATUS: AiStatusResponse = {
  key: { configured: false },
  plugin: {
    state: 'not_installed',
    binary_path: '',
    expected_version: '',
    min_free_disk_bytes: 200 * 1024 * 1024,
    disk_space_ok: true,
    install_stage: 'idle',
    downloaded_bytes: 0,
  },
  process_running: false,
  active_turn: false,
}

export const INITIAL_AI_SESSION: AiSessionState = {
  session_id: 'default',
  running: false,
  messages: [],
}

interface AiSsePayload {
  type?: string
  running?: boolean
  process_running?: boolean
  active_turn?: boolean
  tool?: string
  data_revision?: number
  skipped?: number
  session?: AiSessionState
}

function readStoredThinking(): boolean {
  if (typeof window === 'undefined') return false
  try {
    return window.localStorage.getItem(THINKING_STORAGE_KEY) === '1'
  } catch {
    return false
  }
}

function persistThinking(enabled: boolean): void {
  if (typeof window === 'undefined') return
  try {
    window.localStorage.setItem(THINKING_STORAGE_KEY, enabled ? '1' : '0')
  } catch {
    // Ignore storage quota or privacy-mode errors.
  }
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

export function useAiShortcut(onToggle: () => void): void {
  onSettled(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (
        (event.metaKey || event.ctrlKey)
        && !event.shiftKey
        && !event.altKey
        && event.key.toLowerCase() === 'j'
      ) {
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

export function describeInstallStage(plugin: AiPluginStatus): string {
  switch (plugin.install_stage) {
    case 'checking_space':
      return '正在检查目标分区可用空间…'
    case 'resolving_release':
      return '正在查询同版本 Release 组件清单…'
    case 'downloading':
      return '正在下载伴生 AI 引擎压缩包…'
    case 'decompressing':
      return '正在校验 SHA-256 并解压引擎…'
    case 'verifying':
      return '正在执行本地启动校验…'
    case 'ready':
      return '伴生 AI 引擎已就绪'
    case 'failed':
      return plugin.error || '安装失败'
    default:
      return '等待安装'
  }
}

export function useAiAssistant(data: AppData) {
  const [drawerOpen, setDrawerOpen] = createSignal(false)
  const [aiStatus, setAiStatus] = createSignal<AiStatusResponse>(INITIAL_AI_STATUS)
  const [aiStatusLoaded, setAiStatusLoaded] = createSignal(false)
  const [session, setSession] = createSignal<AiSessionState>(INITIAL_AI_SESSION)
  const [sessionLoaded, setSessionLoaded] = createSignal(false)
  const [thinkingEnabled, setThinkingEnabledState] = createSignal(readStoredThinking())
  const [draft, setDraft] = createSignal('')

  const [savingKey, setSavingKey] = createSignal(false)
  const [deletingKey, setDeletingKey] = createSignal(false)
  const [installingPlugin, setInstallingPlugin] = createSignal(false)
  const [uninstallingPlugin, setUninstallingPlugin] = createSignal(false)
  const [sending, setSending] = createSignal(false)
  const [resolvingApprovalId, setResolvingApprovalId] = createSignal('')
  const [stopping, setStopping] = createSignal(false)
  const [clearing, setClearing] = createSignal(false)
  const [inlineError, setInlineError] = createSignal('')

  let lastSseSessionEventAt = 0
  const sessionReads = useLatestRequest()
  const [streamGeneration, setStreamGeneration] = createSignal(0)
  let generation = 0
  let revision = 0
  let pendingStatus: Promise<AiStatusResponse | null> | undefined

  // Reads are cancellable. Accepted writes may finish after a newer event or
  // a clear, so their responses also need an ordering check.
  const invalidateReads = () => {
    sessionReads.cancel()
    return ++revision
  }

  const publishSession = (next: AiSessionState, processRunning?: boolean) => {
    invalidateReads()
    setSession(next)
    setSessionLoaded(true)
    setAiStatus((prev) => ({
      ...prev,
      process_running: processRunning ?? prev.process_running,
      active_turn: next.running,
    }))
  }

  const setThinkingEnabled = (next: boolean) => {
    setThinkingEnabledState(next)
    persistThinking(next)
  }

  const toggleThinking = () => {
    setThinkingEnabled(!thinkingEnabled())
  }

  const isPluginUsable = createMemo(() => {
    const state = aiStatus().plugin.state
    return state === 'installed'
  })

  const isReadyToChat = createMemo(() => aiStatus().key.configured && isPluginUsable())

  const isBusy = createMemo(
    () => sending() || session().running || aiStatus().active_turn,
  )

  const pendingApproval = createMemo(() => session().pending_approval ?? null)

  const refreshWorkspaceResources = () => {
    void Promise.allSettled([
      data.fetchStatus(),
      data.fetchSubs(),
      data.fetchNodes(),
      data.fetchRules(),
      data.fetchTerminals(),
      data.fetchAccessPorts(),
      data.fetchProxies(),
    ])
  }

  const readAiStatus = async (): Promise<AiStatusResponse | null> => {
    const startedAt = revision
    try {
      const payload = await fetchJson<ApiResponse<AiStatusResponse>>('/api/ai/status')
      if (!payload.success || !payload.data) return null
      const next = payload.data
      const current = untrack(aiStatus)
      const status = startedAt === revision ? next : {
        ...next,
        active_turn: current.active_turn,
        process_running: current.process_running,
      }
      setAiStatus(status)
      setAiStatusLoaded(true)
      return status
    } catch {
      return null
    }
  }

  // Opening the drawer and triggering a diagnostic prompt can request the
  // same status in one render. Both callers need the result.
  const fetchAiStatus = () => {
    pendingStatus ??= readAiStatus().finally(() => { pendingStatus = undefined })
    return pendingStatus
  }

  const readSession = async (): Promise<AiSessionState | null> => {
    const read = sessionReads.begin()
    try {
      const payload = await fetchJson<ApiResponse<AiSessionState>>('/api/ai/session', { signal: read.signal })
      if (!read.isCurrent() || !payload.success || !payload.data) return null
      publishSession(payload.data)
      return payload.data
    } catch {
      return null
    }
  }

  const fetchAiSession = async () => {
    if (untrack(clearing) || untrack(sending) || untrack(resolvingApprovalId)) return null
    return readSession()
  }

  // Lazy load status when Settings page or AI Drawer is visited; load session when Drawer opens.
  createEffect(
    () => ({
      open: drawerOpen(),
      inSettings: data.activeNav() === 'settings',
    }),
    ({ open, inSettings }) => {
      if (open || inSettings) {
        void fetchAiStatus()
      }
      if (open) {
        void fetchAiSession()
      }
    },
  )

  // Poll status smoothly during companion plugin download & Zstd decompression.
  createEffect(
    () => installingPlugin() || aiStatus().plugin.state === 'installing',
    (active) => {
      if (!active || typeof window === 'undefined') return
      const timer = window.setInterval(() => {
        void fetchAiStatus()
      }, PLUGIN_POLL_MS)
      return () => window.clearInterval(timer)
    },
  )

  // Live SSE subscription while drawer is open or a turn is running in background.
  createEffect(
    () => !clearing() && (drawerOpen() || session().running || aiStatus().active_turn) ? streamGeneration() : null,
    (owner) => {
      if (owner === null || typeof window === 'undefined' || typeof EventSource === 'undefined') {
        return
      }

      const source = new EventSource('/api/ai/events')
      source.onmessage = (event) => {
        if (owner !== generation || !event.data) return
        let payload: AiSsePayload
        try {
          payload = JSON.parse(event.data) as AiSsePayload
        } catch {
          return
        }

        switch (payload.type) {
          case 'connected': {
            const active = Boolean(payload.active_turn)
            setAiStatus((prev) => ({
              ...prev,
              process_running: Boolean(payload.process_running),
              active_turn: active,
            }))
            if (active || untrack(session).running) {
              void fetchAiSession()
            }
            break
          }
          case 'process_state': {
            setAiStatus((prev) => ({
              ...prev,
              process_running: Boolean(payload.running),
            }))
            break
          }
          case 'harbor_mutated': {
            refreshWorkspaceResources()
            break
          }
          case 'turn_started':
          case 'session_snapshot':
          case 'turn_parked':
          case 'turn_finished':
          case 'turn_failed':
          case 'turn_stopped': {
            lastSseSessionEventAt = Date.now()
            if (payload.session) {
              publishSession(payload.session)
            }
            if (
              payload.type === 'turn_finished'
              || payload.type === 'turn_parked'
              || payload.type === 'turn_failed'
              || payload.type === 'turn_stopped'
            ) {
              void data.fetchStatus()
            }
            break
          }
          case 'resync_required': {
            void fetchAiSession()
            void fetchAiStatus()
            break
          }
          default:
            break
        }
      }

      return () => {
        source.onmessage = null
        source.close()
      }
    },
  )

  // Fallback session poll when running in environments without EventSource or on SSE stall.
  createEffect(
    () => session().running,
    (running) => {
      if (!running || typeof window === 'undefined') return
      const timer = window.setInterval(() => {
        if (typeof EventSource === 'undefined' || Date.now() - lastSseSessionEventAt > 1500) {
          void fetchAiSession()
        }
      }, SESSION_FALLBACK_POLL_MS)
      return () => window.clearInterval(timer)
    },
  )

  const openDrawer = (prefillPrompt?: string) => {
    setInlineError('')
    if (prefillPrompt && !untrack(draft).trim()) {
      setDraft(prefillPrompt)
    }
    setDrawerOpen(true)
  }

  const closeDrawer = () => {
    setDrawerOpen(false)
  }

  const toggleDrawer = () => {
    setInlineError('')
    setDrawerOpen((prev) => !prev)
  }

  const saveApiKey = async (rawKey: string, verify = true): Promise<boolean> => {
    const trimmed = rawKey.trim()
    if (!trimmed) {
      setInlineError('请输入 DeepSeek API Key')
      return false
    }
    setSavingKey(true)
    setInlineError('')
    try {
      const response = await fetchJson<ApiResponse<SaveAiKeyResponse>>(
        '/api/ai/key',
        {
          method: 'POST',
          headers: API_HEADERS,
          body: JSON.stringify({ api_key: trimmed, verify } satisfies SaveAiKeyRequest),
        },
        WRITE_TIMEOUT_MS,
      )
      if (!response.success || !response.data) {
        throw new Error(response.message || '保存 DeepSeek API Key 失败')
      }
      const saved = response.data
      setAiStatus((prev) => ({
        ...prev,
        key: {
          configured: saved.configured,
          masked_key: saved.masked_key,
        },
      }))
      data.showToast(
        saved.verified ? '已确认密钥可访问 DeepSeek Flash，密钥已保存到本机' : '密钥已保存到本机，尚未联网验证',
        'success',
      )
      return true
    } catch (error) {
      const msg = errorMessage(error)
      setInlineError(msg)
      data.showToast(msg, 'error')
      return false
    } finally {
      setSavingKey(false)
    }
  }

  const deleteApiKey = async (): Promise<boolean> => {
    setDeletingKey(true)
    setInlineError('')
    try {
      const response = await fetchJson<ApiResponse<unknown>>(
        '/api/ai/key',
        { method: 'DELETE', headers: API_HEADERS },
        WRITE_TIMEOUT_MS,
      )
      if (!response.success) {
        throw new Error(response.message || '清除 API Key 失败')
      }
      setAiStatus((prev) => ({
        ...prev,
        key: { configured: false },
        process_running: false,
      }))
      data.showToast('DeepSeek API Key 已清除', 'info')
      return true
    } catch (error) {
      const msg = errorMessage(error)
      setInlineError(msg)
      data.showToast(msg, 'error')
      return false
    } finally {
      setDeletingKey(false)
    }
  }

  const installPlugin = async (): Promise<boolean> => {
    setInstallingPlugin(true)
    setInlineError('')
    try {
      const response = await fetchJson<ApiResponse<AiPluginStatus>>(
        '/api/ai/plugin',
        { method: 'POST', headers: API_HEADERS },
        PLUGIN_INSTALL_TIMEOUT_MS,
      )
      if (!response.success || !response.data) {
        throw new Error(response.message || '安装 AI 引擎失败')
      }
      const installedPlugin = response.data
      setAiStatus((prev) => ({
        ...prev,
        plugin: installedPlugin,
      }))
      data.showToast('AI 伴生引擎已启用', 'success')
      return true
    } catch (error) {
      const msg = errorMessage(error)
      setInlineError(msg)
      void fetchAiStatus()
      data.showToast(msg, 'error')
      return false
    } finally {
      setInstallingPlugin(false)
    }
  }

  const uninstallPlugin = async (): Promise<boolean> => {
    setUninstallingPlugin(true)
    setInlineError('')
    try {
      const response = await fetchJson<ApiResponse<AiPluginStatus>>(
        '/api/ai/plugin',
        { method: 'DELETE', headers: API_HEADERS },
        WRITE_TIMEOUT_MS,
      )
      if (!response.success || !response.data) {
        throw new Error(response.message || '卸载 AI 引擎失败')
      }
      const nextPlugin = response.data
      setAiStatus((prev) => ({
        ...prev,
        plugin: nextPlugin,
        process_running: false,
        active_turn: false,
      }))
      data.showToast('AI 伴生引擎已卸载', 'info')
      return true
    } catch (error) {
      const msg = errorMessage(error)
      setInlineError(msg)
      data.showToast(msg, 'error')
      return false
    } finally {
      setUninstallingPlugin(false)
    }
  }

  const sendMessage = async (overridePrompt?: string): Promise<boolean> => {
    const prompt = (overridePrompt ?? untrack(draft)).trim()
    if (!prompt) return false
    if (untrack(isBusy) || untrack(clearing)) return false
    if (untrack(pendingApproval)) {
      setInlineError('请先批准或取消上方待确认的高危操作，再继续发送新消息')
      return false
    }

    const usedDraft = overridePrompt === undefined
    if (usedDraft) {
      setDraft('')
    }
    const owner = generation
    const startedAt = invalidateReads()
    setSending(true)
    setInlineError('')

    try {
      const response = await fetchJson<ApiResponse<AiSessionState>>(
        '/api/ai/messages',
        {
          method: 'POST',
          headers: API_HEADERS,
          body: JSON.stringify({
            prompt,
            thinking: untrack(thinkingEnabled),
          } satisfies SendAiMessageRequest),
        },
        WRITE_TIMEOUT_MS,
      )
      if (!response.success || !response.data) {
        throw new Error(response.message || '发送消息失败')
      }
      if (owner !== generation) return false
      if (startedAt === revision) publishSession(response.data, true)
      return true
    } catch (error) {
      if (owner !== generation) return false
      if (usedDraft && !untrack(draft)) {
        setDraft(prompt)
      }
      const msg = errorMessage(error)
      setInlineError(msg)
      data.showToast(msg, 'error')
      return false
    } finally {
      setSending(false)
    }
  }

  const triggerPrompt = async (prompt: string) => {
    const owner = generation
    setInlineError('')
    setDrawerOpen(true)

    let currentStatus = untrack(aiStatus)
    if (!untrack(aiStatusLoaded)) {
      const fetched = await fetchAiStatus()
      if (fetched) currentStatus = fetched
    }
    let currentSession = untrack(session)
    if (!untrack(sessionLoaded)) {
      const fetchedSession = await fetchAiSession()
      if (fetchedSession) currentSession = fetchedSession
    }

    if (owner !== generation) return
    const pluginOk = currentStatus.plugin.state === 'installed'
    if (
      currentStatus.key.configured
      && pluginOk
      && !currentSession.running
      && !currentStatus.active_turn
      && !currentSession.pending_approval
    ) {
      await sendMessage(prompt)
    } else {
      setDraft(prompt)
    }
  }

  const resolveApproval = async (approvalId: string, approved: boolean): Promise<boolean> => {
    if (!approvalId || untrack(resolvingApprovalId) || untrack(clearing)) return false
    const owner = generation
    const startedAt = invalidateReads()
    setResolvingApprovalId(approvalId)
    setInlineError('')
    try {
      const response = await fetchJson<ApiResponse<AiSessionState>>(
        '/api/ai/approvals',
        {
          method: 'POST',
          headers: API_HEADERS,
          body: JSON.stringify({
            approval_id: approvalId,
            approved,
          } satisfies ResolveAiApprovalRequest),
        },
        WRITE_TIMEOUT_MS,
      )
      if (!response.success || !response.data) {
        throw new Error(response.message || '提交操作审批失败')
      }
      if (owner !== generation) return false
      if (startedAt === revision) publishSession(response.data, true)
      refreshWorkspaceResources()
      return true
    } catch (error) {
      if (owner !== generation) return false
      const msg = errorMessage(error)
      setInlineError(msg)
      data.showToast(msg, 'error')
      return false
    } finally {
      setResolvingApprovalId('')
    }
  }

  const stopTurn = async (): Promise<boolean> => {
    if (untrack(stopping) || untrack(clearing)) return false
    const owner = generation
    invalidateReads()
    setStopping(true)
    setInlineError('')
    try {
      const response = await fetchJson<ApiResponse<unknown>>(
        '/api/ai/stop',
        { method: 'POST', headers: API_HEADERS },
        WRITE_TIMEOUT_MS,
      )
      if (!response.success) {
        throw new Error(response.message || '停止对话失败')
      }
      if (owner !== generation) return false
      await fetchAiSession()
      return true
    } catch (error) {
      if (owner !== generation) return false
      const msg = errorMessage(error)
      setInlineError(msg)
      data.showToast(msg, 'error')
      return false
    } finally {
      setStopping(false)
    }
  }

  const clearSession = async (): Promise<boolean> => {
    if (untrack(clearing)) return false
    generation++
    invalidateReads()
    setClearing(true)
    setInlineError('')
    try {
      const response = await fetchJson<ApiResponse<AiSessionState>>(
        '/api/ai/clear',
        { method: 'POST', headers: API_HEADERS },
        WRITE_TIMEOUT_MS,
      )
      if (!response.success || !response.data) {
        throw new Error(response.message || '清空对话失败')
      }
      publishSession(response.data, false)
      return true
    } catch (error) {
      const msg = errorMessage(error)
      setInlineError(msg)
      data.showToast(msg, 'error')
      void readSession()
      return false
    } finally {
      setClearing(false)
      setStreamGeneration(generation)
    }
  }

  return {
    drawerOpen,
    openDrawer,
    closeDrawer,
    toggleDrawer,
    aiStatus,
    aiStatusLoaded,
    fetchAiStatus,
    session,
    sessionLoaded,
    fetchAiSession,
    thinkingEnabled,
    setThinkingEnabled,
    toggleThinking,
    draft,
    setDraft,
    isPluginUsable,
    isReadyToChat,
    isBusy,
    pendingApproval,
    savingKey,
    deletingKey,
    installingPlugin,
    uninstallingPlugin,
    sending,
    resolvingApprovalId,
    stopping,
    clearing,
    inlineError,
    setInlineError,
    saveApiKey,
    deleteApiKey,
    installPlugin,
    uninstallPlugin,
    sendMessage,
    triggerPrompt,
    resolveApproval,
    stopTurn,
    clearSession,
  }
}
