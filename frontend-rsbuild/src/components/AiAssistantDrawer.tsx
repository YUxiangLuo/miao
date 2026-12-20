import { For, Match, Show, Switch, createEffect, createMemo, createSignal } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { ICON } from '../tokens'
import { formatBytes } from '../utils'
import { describeInstallStage, type useAiAssistant } from '../hooks/useAiAssistant'
import type { ToastTone } from '../hooks/useApi'
import type { AiChatMessage, AiPendingApproval, AiToolCallView } from '../types/api'
import { Button, ProgressBar } from './ui'
import {
  BrainIcon,
  CheckIcon,
  ChevronRightIcon,
  CircleAlertIcon,
  CircleXIcon,
  CopyIcon,
  DownloadIcon,
  KeyRoundIcon,
  LoaderCircleIcon,
  PanelRightCloseIcon,
  RefreshCwIcon,
  SendIcon,
  ShieldAlertIcon,
  SparklesIcon,
  SquareIcon,
  Trash2Icon,
  XIcon,
} from './icons'

type AiController = ReturnType<typeof useAiAssistant>

export interface AiAssistantDrawerProps {
  ai: AiController
  isDocked: boolean
  showToast: (message: string, tone?: ToastTone) => number
}

const QUICK_PROMPTS: ReadonlyArray<{ label: string; prompt: string }> = [
  {
    label: '全面体检当前代理与延迟',
    prompt: '请帮我全面体检当前代理服务状态、默认出口节点延迟和外网连通性，并给出优化建议。',
  },
  {
    label: '批量测速并切换到最快节点',
    prompt: '请测速当前可用节点池，帮我切换到延迟最低且稳定的节点。',
  },
  {
    label: '排查分流隔离与熔断阻断',
    prompt: '请检查局域网设备专席、独立代理端口与自定义规则是否存在节点失效导致的熔断阻断。',
  },
  {
    label: '检查订阅源与手动节点健康度',
    prompt: '请检查所有订阅源的拉取状态与手动节点配置，看看有没有异常或失效项。',
  },
]

function renderInlineMarkdown(text: string): JSX.Element[] {
  const tokens: JSX.Element[] = []
  const pattern = /(`[^`\n]+`|\*\*[^*\n]+\*\*)/g
  let lastIndex = 0
  let match: RegExpExecArray | null

  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      tokens.push(text.slice(lastIndex, match.index))
    }
    const token = match[0]
    if (token.startsWith('`') && token.endsWith('`')) {
      tokens.push(<code class="ai-inline-code">{token.slice(1, -1)}</code>)
    } else if (token.startsWith('**') && token.endsWith('**')) {
      tokens.push(<strong>{token.slice(2, -2)}</strong>)
    } else {
      tokens.push(token)
    }
    lastIndex = pattern.lastIndex
  }

  if (lastIndex < text.length) {
    tokens.push(text.slice(lastIndex))
  }
  return tokens
}

function renderMarkdownProseBlock(block: string): JSX.Element[] {
  const lines = block.split('\n')
  const elements: JSX.Element[] = []
  let i = 0

  while (i < lines.length) {
    const raw = lines[i]
    const trimmed = raw.trim()
    if (!trimmed) {
      i += 1
      continue
    }

    const headingMatch = /^(#{1,4})\s+(.+)$/.exec(trimmed)
    if (headingMatch) {
      elements.push(<div class="ai-md-heading">{renderInlineMarkdown(headingMatch[2])}</div>)
      i += 1
      continue
    }

    if (/^[-*]\s+/.test(trimmed)) {
      const items: string[] = []
      while (i < lines.length && /^[-*]\s+/.test(lines[i].trim())) {
        items.push(lines[i].trim().replace(/^[-*]\s+/, ''))
        i += 1
      }
      elements.push(
        <ul class="ai-md-list">
          <For each={items}>{(item) => <li>{renderInlineMarkdown(item)}</li>}</For>
        </ul>,
      )
      continue
    }

    if (/^\d+\.\s+/.test(trimmed)) {
      const items: string[] = []
      while (i < lines.length && /^\d+\.\s+/.test(lines[i].trim())) {
        items.push(lines[i].trim().replace(/^\d+\.\s+/, ''))
        i += 1
      }
      elements.push(
        <ol class="ai-md-list ordered">
          <For each={items}>{(item) => <li>{renderInlineMarkdown(item)}</li>}</For>
        </ol>,
      )
      continue
    }

    const paragraphLines: string[] = []
    while (
      i < lines.length
      && lines[i].trim() !== ''
      && !/^(#{1,4})\s+/.test(lines[i].trim())
      && !/^[-*]\s+/.test(lines[i].trim())
      && !/^\d+\.\s+/.test(lines[i].trim())
    ) {
      paragraphLines.push(lines[i])
      i += 1
    }
    elements.push(
      <p class="ai-md-p">
        {paragraphLines.map((line, idx) => (
          <>
            {idx > 0 ? <br /> : null}
            {renderInlineMarkdown(line)}
          </>
        ))}
      </p>,
    )
  }

  return elements
}

export function renderSafeMarkdown(content: string): JSX.Element {
  const segments: Array<{ kind: 'prose' | 'code'; text: string; lang?: string }> = []
  const fenceRe = /```([a-zA-Z0-9_-]*)\n?([\s\S]*?)```/g
  let lastIndex = 0
  let match: RegExpExecArray | null

  while ((match = fenceRe.exec(content)) !== null) {
    if (match.index > lastIndex) {
      segments.push({ kind: 'prose', text: content.slice(lastIndex, match.index) })
    }
    segments.push({
      kind: 'code',
      lang: match[1] || undefined,
      text: match[2].replace(/\n$/, ''),
    })
    lastIndex = fenceRe.lastIndex
  }

  if (lastIndex < content.length) {
    segments.push({ kind: 'prose', text: content.slice(lastIndex) })
  }

  return (
    <div class="ai-md-root">
      <For each={segments}>
        {(seg) => (
          <Switch>
            <Match when={seg.kind === 'code'}>
              <pre class="ai-code-block">
                <code>{seg.text}</code>
              </pre>
            </Match>
            <Match when={seg.kind === 'prose'}>
              {renderMarkdownProseBlock(seg.text)}
            </Match>
          </Switch>
        )}
      </For>
    </div>
  )
}

function ToolCallCapsule(props: { call: AiToolCallView }) {
  const statusTone = () => {
    switch (props.call.status) {
      case 'completed':
        return 'completed'
      case 'parked':
        return 'parked'
      case 'failed':
      case 'rejected':
        return 'failed'
      default:
        return 'running'
    }
  }

  return (
    <div class={['ai-tool-pill', statusTone()]}>
      <span class="ai-tool-icon" aria-hidden="true">
        <Switch>
          <Match when={props.call.status === 'running'}>
            <LoaderCircleIcon size={12} class="spin" />
          </Match>
          <Match when={props.call.status === 'completed'}>
            <CheckIcon size={12} />
          </Match>
          <Match when={props.call.status === 'parked'}>
            <ShieldAlertIcon size={12} />
          </Match>
          <Match when={props.call.status === 'failed' || props.call.status === 'rejected'}>
            <CircleXIcon size={12} />
          </Match>
        </Switch>
      </span>
      <span class="ai-tool-label">{props.call.label || props.call.name}</span>
      <Show when={props.call.result_summary}>
        {(summary) => (
          <span class="ai-tool-summary" title={summary()}>
            {summary()}
          </span>
        )}
      </Show>
    </div>
  )
}

function AssistantMessageCard(props: { message: AiChatMessage; isLatestRunning: boolean }) {
  return (
    <article class="ai-msg ai-msg-assistant" aria-label="AI 回复">
      <Show when={props.message.reasoning && props.message.reasoning.trim().length > 0}>
        <details
          class="ai-thinking-card"
          open={props.isLatestRunning && !props.message.content.trim()}
        >
          <summary class="ai-thinking-summary">
            <span class="ai-thinking-title">
              <BrainIcon size={13} />
              <span>思考过程</span>
            </span>
            <ChevronRightIcon size={13} class="ai-thinking-chevron" />
          </summary>
          <div class="ai-thinking-body">{props.message.reasoning}</div>
        </details>
      </Show>

      <Show when={props.message.tool_calls.length > 0}>
        <div class="ai-tool-list" role="list" aria-label="工具执行记录">
          <For each={props.message.tool_calls}>
            {(call) => <ToolCallCapsule call={call} />}
          </For>
        </div>
      </Show>

      <Show when={props.message.content.trim().length > 0}>
        <div class="ai-msg-prose">
          {renderSafeMarkdown(props.message.content)}
        </div>
      </Show>

      <Show
        when={
          props.isLatestRunning
          && !props.message.content.trim()
          && !props.message.reasoning?.trim()
          && props.message.tool_calls.length === 0
        }
      >
        <div class="ai-typing-indicator" role="status">
          <LoaderCircleIcon size={13} class="spin" />
          <span>正在思考与连接 Harbor…</span>
        </div>
      </Show>

      <Show when={props.message.error}>
        {(err) => (
          <div class="ai-msg-error" role="alert">
            <CircleAlertIcon size={14} />
            <span>{err()}</span>
          </div>
        )}
      </Show>
    </article>
  )
}

function PendingApprovalCard(props: {
  approval: AiPendingApproval
  resolvingId: string
  onResolve: (approvalId: string, approved: boolean) => void
}) {
  const argPreview = createMemo(() => {
    const entries = Object.entries(props.approval.arguments || {}).filter(
      ([, val]) => val !== undefined && val !== null && val !== '',
    )
    if (entries.length === 0) return ''
    return entries
      .map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`)
      .join(' · ')
  })

  const busy = () => Boolean(props.resolvingId)

  return (
    <section class="ai-approval-card" role="region" aria-label="待确认高危操作">
      <div class="ai-approval-head">
        <span class="ai-approval-badge">
          <ShieldAlertIcon size={14} />
          <span>高危操作待确认</span>
        </span>
        <span class="mono-tag slate">{props.approval.tool_name}</span>
      </div>
      <div class="ai-approval-title">{props.approval.title}</div>
      <p class="ai-approval-impact">{props.approval.impact}</p>
      <Show when={argPreview()}>
        {(preview) => <code class="ai-approval-args">{preview()}</code>}
      </Show>
      <div class="ai-approval-actions">
        <Button
          tone="danger"
          size="sm"
          loading={props.resolvingId === props.approval.approval_id}
          disabled={busy() && props.resolvingId !== props.approval.approval_id}
          onClick={() => props.onResolve(props.approval.approval_id, true)}
        >
          批准执行
        </Button>
        <Button
          tone="secondary"
          size="sm"
          disabled={busy()}
          onClick={() => props.onResolve(props.approval.approval_id, false)}
        >
          取消操作
        </Button>
      </div>
    </section>
  )
}

export function AiAssistantDrawer(props: AiAssistantDrawerProps): JSX.Element {
  const ai = () => props.ai
  const [keyInput, setKeyInput] = createSignal('')
  const [verifyKey, setVerifyKey] = createSignal(true)
  const [editingKey, setEditingKey] = createSignal(false)

  let scrollEl: HTMLDivElement | undefined
  let textareaEl: HTMLTextAreaElement | undefined

  const copyText = async (value: string, label: string) => {
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(value)
        props.showToast(`已复制${label}`, 'success')
      }
    } catch {
      props.showToast('复制失败，请手动选中复制', 'error')
    }
  }

  const syncTextareaHeight = () => {
    if (!textareaEl) return
    textareaEl.style.height = 'auto'
    const next = Math.min(132, Math.max(40, textareaEl.scrollHeight))
    textareaEl.style.height = `${next}px`
  }

  // Scroll to bottom when new messages, streaming deltas, or approval cards arrive.
  const scrollSignature = createMemo(() => {
    const sess = ai().session()
    const last = sess.messages[sess.messages.length - 1]
    return [
      ai().drawerOpen() ? '1' : '0',
      sess.messages.length,
      last?.id ?? '',
      last?.content.length ?? 0,
      last?.reasoning?.length ?? 0,
      last?.tool_calls.length ?? 0,
      sess.pending_approval?.approval_id ?? '',
    ].join(':')
  })

  createEffect(
    () => scrollSignature(),
    () => {
      if (!ai().drawerOpen() || !scrollEl) return
      const el = scrollEl
      const distance = el.scrollHeight - el.scrollTop - el.clientHeight
      if (distance < 140 || ai().session().messages.length <= 2) {
        queueMicrotask(() => {
          el.scrollTop = el.scrollHeight
        })
      }
    },
  )

  createEffect(
    () => ai().draft(),
    () => {
      queueMicrotask(syncTextareaHeight)
    },
  )

  const handleSaveKey = async (event: Event) => {
    event.preventDefault()
    const ok = await ai().saveApiKey(keyInput(), verifyKey())
    if (ok) {
      setKeyInput('')
      setEditingKey(false)
    }
  }

  const handleComposerKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing || event.keyCode === 229) return
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault()
      if (!ai().isBusy() && ai().draft().trim() && !ai().pendingApproval()) {
        void ai().sendMessage()
      }
    }
  }

  const handleDrawerKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing || event.keyCode === 229) return
    if (event.key === 'Escape') {
      event.stopPropagation()
      ai().closeDrawer()
    }
  }

  const installProgressPercent = createMemo(() => {
    const plugin = ai().aiStatus().plugin
    if (plugin.total_bytes && plugin.total_bytes > 0) {
      return Math.min(100, Math.round((plugin.downloaded_bytes / plugin.total_bytes) * 100))
    }
    return 0
  })

  const runtimeBadge = createMemo(() => {
    if (ai().isBusy()) {
      return { label: '运行中', dot: 'cobalt pulse', tone: 'active' }
    }
    if (ai().pendingApproval()) {
      return { label: '待确认', dot: 'amber pulse', tone: 'warning' }
    }
    if (!ai().isReadyToChat()) {
      return { label: '待启用', dot: 'muted', tone: 'idle' }
    }
    if (ai().aiStatus().process_running) {
      return { label: '引擎就绪', dot: 'emerald', tone: 'ready' }
    }
    return { label: '按需休眠', dot: 'muted', tone: 'idle' }
  })

  return (
    <Show when={ai().drawerOpen()}>
      <Show when={!props.isDocked}>
        <div
          class="ai-drawer-scrim"
          aria-hidden="true"
          onClick={() => ai().closeDrawer()}
        />
      </Show>

      <aside
        class={['ai-drawer', props.isDocked ? 'is-docked' : 'is-overlay']}
        role={props.isDocked ? 'complementary' : 'dialog'}
        aria-modal={props.isDocked ? undefined : 'true'}
        aria-label="AI 助手"
        onKeyDown={handleDrawerKeyDown}
      >
        <header class="ai-drawer-header" data-tauri-drag-region="true">
          <div class="ai-drawer-title-group">
            <span class="ai-drawer-icon" aria-hidden="true">
              <SparklesIcon size={15} />
            </span>
            <h2 class="ai-drawer-title">AI 助手</h2>
            <span class={['ai-runtime-chip', runtimeBadge().tone]}>
              <span class={['status-dot', runtimeBadge().dot]} aria-hidden="true" />
              <span>{runtimeBadge().label}</span>
            </span>
          </div>

          <div class="ai-drawer-header-actions" data-tauri-drag-region="false">
            <Show when={ai().isReadyToChat()}>
              <button
                type="button"
                class="icon-button"
                aria-label="清空对话"
                title="清空对话记录"
                disabled={
                  (ai().session().messages.length === 0 && !ai().pendingApproval())
                  || ai().isBusy()
                  || ai().clearing()
                }
                onClick={() => { void ai().clearSession() }}
              >
                <Trash2Icon size={15} />
              </button>
            </Show>
            <button
              type="button"
              class="icon-button"
              aria-label="收起 AI 助手"
              title="收起 AI 助手 (⌘J)"
              onClick={() => ai().closeDrawer()}
            >
              {props.isDocked ? <PanelRightCloseIcon size={16} /> : <XIcon size={16} />}
            </button>
          </div>
        </header>

        <Show
          when={ai().isReadyToChat()}
          fallback={
            <div class="ai-onboarding-scroll">
              <div class="ai-onboarding-intro">
                <strong>启用内置 DeepSeek 网络助手</strong>
                <p>
                  按需唤醒独立伴生引擎，闲置 5 分钟自动退出归零；内置直连兜底规则，全局代理断网时仍可自动排障救砖。
                </p>
              </div>

              {/* Step 1: DeepSeek API Key */}
              <section class="ai-step-card" aria-label="步骤一：配置 DeepSeek API Key">
                <div class="ai-step-head">
                  <div class="ai-step-title">
                    <span class={['ai-step-num', { done: ai().aiStatus().key.configured }]}>
                      {ai().aiStatus().key.configured ? <CheckIcon size={12} /> : '1'}
                    </span>
                    <span>官方 DeepSeek API Key</span>
                  </div>
                  <Show when={ai().aiStatus().key.configured}>
                    <span class="ai-step-done-pill">已配置</span>
                  </Show>
                </div>

                <p class="ai-step-desc">
                  以 0600 私有权限独立存储于本机，不写入 config.yaml，仅连接官方 api.deepseek.com。
                </p>

                <Show
                  when={!ai().aiStatus().key.configured || editingKey()}
                  fallback={
                    <div class="ai-key-configured-bar">
                      <span class="ai-key-masked mono">
                        <KeyRoundIcon size={13} />
                        <span>{ai().aiStatus().key.masked_key || 'sk-****'}</span>
                      </span>
                      <div class="ai-key-actions">
                        <Button
                          tone="ghost"
                          size="sm"
                          onClick={() => setEditingKey(true)}
                        >
                          更换
                        </Button>
                      </div>
                    </div>
                  }
                >
                  <form class="ai-key-form" onSubmit={handleSaveKey}>
                    <input
                      type="password"
                      class="ai-key-input mono"
                      aria-label="DeepSeek API Key"
                      placeholder="sk-..."
                      autocomplete="off"
                      spellcheck={false}
                      value={keyInput()}
                      onInput={(event) => setKeyInput(event.currentTarget.value)}
                    />
                    <label class="ai-verify-check">
                      <input
                        type="checkbox"
                        checked={verifyKey()}
                        onChange={(event) => setVerifyKey(event.currentTarget.checked)}
                      />
                      <span>保存前联网验证 Key 有效性</span>
                    </label>
                    <div class="ai-step-actions">
                      <Button
                        type="submit"
                        tone="primary"
                        size="sm"
                        loading={ai().savingKey()}
                        disabled={!keyInput().trim()}
                      >
                        保存 API Key
                      </Button>
                      <Show when={editingKey()}>
                        <Button
                          tone="ghost"
                          size="sm"
                          onClick={() => {
                            setEditingKey(false)
                            setKeyInput('')
                          }}
                        >
                          取消
                        </Button>
                      </Show>
                    </div>
                  </form>
                </Show>
              </section>

              {/* Step 2: Companion Engine */}
              <section class="ai-step-card" aria-label="步骤二：启用 harbor-ai 伴生引擎">
                <div class="ai-step-head">
                  <div class="ai-step-title">
                    <span class={['ai-step-num', { done: ai().isPluginUsable() }]}>
                      {ai().isPluginUsable() ? <CheckIcon size={12} /> : '2'}
                    </span>
                    <span>harbor-ai 伴生引擎</span>
                  </div>
                  <Show when={ai().isPluginUsable()}>
                    <span class="ai-step-done-pill">已就绪</span>
                  </Show>
                </div>

                <p class="ai-step-desc">
                  独立原生编译组件（压缩包约 28 MB），持久化落盘且支持断点恢复与高危操作挂起确认。
                </p>

                <Show when={!ai().aiStatus().plugin.disk_space_ok}>
                  <div class="ai-inline-alert warning" role="alert">
                    <CircleAlertIcon size={14} />
                    <span>
                      目标分区剩余空间不足 {formatBytes(ai().aiStatus().plugin.min_free_disk_bytes)}
                      （当前剩余 {formatBytes(ai().aiStatus().plugin.free_disk_bytes ?? 0)}），为保护闪存已拦截在线下载。
                    </span>
                  </div>
                </Show>

                <Show when={ai().aiStatus().plugin.state === 'unsupported_platform'}>
                  <div class="ai-inline-alert warning" role="status">
                    <CircleAlertIcon size={14} />
                    <span>当前系统架构暂无官方预编译伴生引擎，可自行编译放入下方路径。</span>
                  </div>
                </Show>

                <Show when={ai().installingPlugin() || ai().aiStatus().plugin.state === 'installing'}>
                  <div class="ai-install-progress">
                    <div class="ai-install-meta">
                      <span>{describeInstallStage(ai().aiStatus().plugin)}</span>
                      <Show when={ai().aiStatus().plugin.downloaded_bytes > 0}>
                        <span class="mono">
                          {formatBytes(ai().aiStatus().plugin.downloaded_bytes)}
                          {ai().aiStatus().plugin.total_bytes
                            ? ` / ${formatBytes(ai().aiStatus().plugin.total_bytes)}`
                            : ''}
                        </span>
                      </Show>
                    </div>
                    <ProgressBar
                      value={installProgressPercent()}
                      indeterminate={!ai().aiStatus().plugin.total_bytes || ai().aiStatus().plugin.install_stage !== 'downloading'}
                      label="伴生引擎安装进度"
                    />
                  </div>
                </Show>

                <Show when={!ai().isPluginUsable()}>
                  <div class="ai-step-actions">
                    <Button
                      tone="primary"
                      size="sm"
                      icon={<DownloadIcon size={ICON.xs} />}
                      loading={ai().installingPlugin() || ai().aiStatus().plugin.state === 'installing'}
                      disabled={
                        !ai().aiStatus().plugin.disk_space_ok
                        || ai().aiStatus().plugin.state === 'unsupported_platform'
                      }
                      onClick={() => { void ai().installPlugin() }}
                    >
                      一键下载并启用引擎
                    </Button>
                    <Button
                      tone="secondary"
                      size="sm"
                      icon={<RefreshCwIcon size={ICON.xs} />}
                      disabled={ai().installingPlugin()}
                      onClick={() => { void ai().fetchAiStatus() }}
                    >
                      重新检测
                    </Button>
                  </div>
                </Show>

                <Show when={ai().aiStatus().plugin.binary_path}>
                  <details class="ai-offline-details">
                    <summary>离线环境手动放置路径</summary>
                    <div class="ai-offline-body">
                      <Show when={ai().aiStatus().plugin.asset_name}>
                        {(asset) => (
                          <div class="ai-offline-row">
                            <span>Release 资产：</span>
                            <code class="mono">{asset()}</code>
                          </div>
                        )}
                      </Show>
                      <div class="ai-offline-path-box">
                        <code class="mono">{ai().aiStatus().plugin.binary_path}</code>
                        <button
                          type="button"
                          class="icon-button subtle"
                          aria-label="复制引擎放置路径"
                          title="复制路径"
                          onClick={() => {
                            void copyText(ai().aiStatus().plugin.binary_path, '引擎路径')
                          }}
                        >
                          <CopyIcon size={13} />
                        </button>
                      </div>
                    </div>
                  </details>
                </Show>
              </section>

              <Show when={ai().inlineError()}>
                {(err) => (
                  <div class="ai-inline-alert danger" role="alert">
                    <CircleAlertIcon size={14} />
                    <span>{err()}</span>
                  </div>
                )}
              </Show>
            </div>
          }
        >
          {/* Ready Conversation View */}
          <Show when={ai().aiStatus().plugin.state === 'outdated'}>
            <div class="ai-outdated-strip" role="status">
              <span>
                引擎可更新至 v{ai().aiStatus().plugin.expected_version.replace(/^v/, '')}
              </span>
              <Button
                tone="secondary"
                size="sm"
                loading={ai().installingPlugin()}
                onClick={() => { void ai().installPlugin() }}
              >
                更新引擎
              </Button>
            </div>
          </Show>

          <div
            ref={(el) => { scrollEl = el }}
            class="ai-messages-scroll"
            role="log"
            aria-live="polite"
            aria-label="对话消息流"
          >
            <Show
              when={ai().session().messages.length > 0 || ai().pendingApproval()}
              fallback={
                <div class="ai-empty-state">
                  <span class="feature-icon-badge cobalt" aria-hidden="true">
                    <SparklesIcon size={18} />
                  </span>
                  <strong>Harbor 智能网络助手</strong>
                  <p>
                    可自然语言体检代理状态、批量测速并锁定最快节点、管理设备与端口分流隔离，或直接粘贴节点分享链接导入。
                  </p>
                  <div class="ai-quick-prompts">
                    <For each={QUICK_PROMPTS}>
                      {(item) => (
                        <button
                          type="button"
                          class="ai-prompt-chip"
                          onClick={() => { void ai().sendMessage(item.prompt) }}
                        >
                          <span>{item.label}</span>
                          <ChevronRightIcon size={13} />
                        </button>
                      )}
                    </For>
                  </div>
                </div>
              }
            >
              <For each={ai().session().messages}>
                {(msg, idx) => (
                  <Switch>
                    <Match when={msg.role === 'user'}>
                      <div class="ai-msg ai-msg-user" aria-label="我的消息">
                        <div class="ai-msg-user-bubble">{msg.content}</div>
                      </div>
                    </Match>
                    <Match when={msg.role === 'assistant'}>
                      <AssistantMessageCard
                        message={msg}
                        isLatestRunning={
                          ai().isBusy() && idx() === ai().session().messages.length - 1
                        }
                      />
                    </Match>
                  </Switch>
                )}
              </For>

              <Show when={ai().pendingApproval()}>
                {(approval) => (
                  <PendingApprovalCard
                    approval={approval()}
                    resolvingId={ai().resolvingApprovalId()}
                    onResolve={(approvalId, approved) => {
                      void ai().resolveApproval(approvalId, approved)
                    }}
                  />
                )}
              </Show>
            </Show>
          </div>

          <Show when={ai().inlineError()}>
            {(err) => (
              <div class="ai-composer-error" role="alert">
                <span>{err()}</span>
                <button
                  type="button"
                  class="icon-button subtle"
                  aria-label="关闭错误提示"
                  onClick={() => ai().setInlineError('')}
                >
                  <XIcon size={12} />
                </button>
              </div>
            )}
          </Show>

          <footer class="ai-composer">
            <textarea
              ref={(el) => { textareaEl = el }}
              class="ai-composer-input"
              aria-label="向 AI 助手提问或粘贴分享链接"
              placeholder={
                ai().pendingApproval()
                  ? '请先在上方批准或取消待确认操作…'
                  : '输入网络问题、调优指令，或直接粘贴分享链接…'
              }
              rows={2}
              value={ai().draft()}
              disabled={Boolean(ai().pendingApproval())}
              onInput={(event) => {
                ai().setDraft(event.currentTarget.value)
                syncTextareaHeight()
              }}
              onKeyDown={handleComposerKeyDown}
            />
            <div class="ai-composer-bar">
              <button
                type="button"
                role="switch"
                aria-checked={ai().thinkingEnabled() ? 'true' : 'false'}
                aria-label="深度思考"
                title="开启后切换至 deepseek-reasoner 深度推理模型"
                class={['ai-thinking-toggle', { active: ai().thinkingEnabled() }]}
                onClick={() => ai().toggleThinking()}
              >
                <BrainIcon size={13} />
                <span>深度思考</span>
              </button>

              <div class="ai-composer-actions">
                <Show
                  when={ai().isBusy()}
                  fallback={
                    <Button
                      tone="primary"
                      size="sm"
                      icon={<SendIcon size={13} />}
                      disabled={!ai().draft().trim() || Boolean(ai().pendingApproval())}
                      onClick={() => { void ai().sendMessage() }}
                    >
                      发送
                    </Button>
                  }
                >
                  <Button
                    tone="secondary"
                    size="sm"
                    icon={<SquareIcon size={12} />}
                    loading={ai().stopping()}
                    onClick={() => { void ai().stopTurn() }}
                  >
                    停止
                  </Button>
                </Show>
              </div>
            </div>
          </footer>
        </Show>
      </aside>
    </Show>
  )
}
