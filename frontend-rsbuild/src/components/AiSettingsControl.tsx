import { Show, createMemo, createSignal } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { ICON } from '../tokens'
import { formatBytes } from '../utils'
import { describeInstallStage, type useAiAssistant } from '../hooks/useAiAssistant'
import type { ToastTone } from '../hooks/useApi'
import { Button, ProgressBar } from './ui'
import {
  CircleAlertIcon,
  CopyIcon,
  DownloadIcon,
  KeyRoundIcon,
  RefreshCwIcon,
  SparklesIcon,
  Trash2Icon,
} from './icons'

export interface AiSettingsControlProps {
  ai: ReturnType<typeof useAiAssistant>
  showToast: (message: string, tone?: ToastTone) => number
}

export function AiSettingsControl(props: AiSettingsControlProps): JSX.Element {
  const ai = () => props.ai
  const [editingKey, setEditingKey] = createSignal(false)
  const [keyInput, setKeyInput] = createSignal('')
  const [verifyKey, setVerifyKey] = createSignal(true)

  const plugin = () => ai().aiStatus().plugin
  const keyInfo = () => ai().aiStatus().key

  const pluginStateMeta = createMemo(() => {
    switch (plugin().state) {
      case 'installed':
        return {
          label: `已就绪${plugin().installed_version ? ` · ${plugin().installed_version}` : ''}`,
          dot: ai().aiStatus().process_running ? 'emerald pulse' : 'emerald',
        }
      case 'outdated':
        return {
          label: `可更新 (${plugin().installed_version || '旧版'} → v${plugin().expected_version.replace(/^v/, '')})`,
          dot: 'amber',
        }
      case 'installing':
        return { label: '正在安装…', dot: 'cobalt pulse' }
      case 'unsupported_platform':
        return { label: '当前架构无预编译包', dot: 'amber' }
      case 'error':
        return { label: '引擎异常', dot: 'crimson' }
      default:
        return { label: '未安装（0 MB 占用）', dot: 'muted' }
    }
  })

  const installProgressPercent = createMemo(() => {
    const p = plugin()
    if (p.total_bytes && p.total_bytes > 0) {
      return Math.min(100, Math.round((p.downloaded_bytes / p.total_bytes) * 100))
    }
    return 0
  })

  const copyPath = async () => {
    const path = plugin().binary_path
    if (!path) return
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(path)
        props.showToast('已复制伴生引擎路径', 'success')
      }
    } catch {
      props.showToast('复制失败，请手动选中复制', 'error')
    }
  }

  const handleSaveKey = async (event: Event) => {
    event.preventDefault()
    const ok = await ai().saveApiKey(keyInput(), verifyKey())
    if (ok) {
      setKeyInput('')
      setEditingKey(false)
    }
  }

  return (
    <div class="ai-settings-panel" aria-label="内置 AI 助手设置">
      <div class="ai-settings-summary-bar">
        <div class="ai-settings-badges">
          <span class="ai-settings-pill">
            <span
              class={['status-dot', keyInfo().configured ? 'emerald' : 'muted']}
              aria-hidden="true"
            />
            <span>
              {keyInfo().configured
                ? `DeepSeek Key 已配置 (${keyInfo().masked_key || 'sk-****'})`
                : 'DeepSeek Key 未配置'}
            </span>
          </span>

          <span class="ai-settings-pill">
            <span class={['status-dot', pluginStateMeta().dot]} aria-hidden="true" />
            <span>引擎：{pluginStateMeta().label}</span>
          </span>

          <Show when={ai().isPluginUsable()}>
            <span class="mono-tag slate">
              {ai().aiStatus().process_running ? '进程运行中' : '闲置自动休眠 (0 MB)'}
            </span>
          </Show>
        </div>

        <Button
          tone="primary"
          size="sm"
          icon={<SparklesIcon size={ICON.xs} />}
          onClick={() => ai().openDrawer()}
        >
          打开 AI 助手 (⌘J)
        </Button>
      </div>

      <div class="ai-settings-grid">
        {/* Card A: DeepSeek API Key */}
        <div class="ai-settings-card">
          <div class="ai-settings-card-head">
            <div class="ai-settings-card-title">
              <KeyRoundIcon size={14} />
              <span>官方 DeepSeek API Key</span>
            </div>
            <Show when={keyInfo().configured && !editingKey()}>
              <div class="ai-settings-inline-actions">
                <Button
                  tone="secondary"
                  size="sm"
                  onClick={() => setEditingKey(true)}
                >
                  更换 Key
                </Button>
                <Button
                  tone="ghost"
                  size="sm"
                  loading={ai().deletingKey()}
                  onClick={() => { void ai().deleteApiKey() }}
                >
                  清除
                </Button>
              </div>
            </Show>
          </div>

          <p class="ai-settings-card-sub">
            凭据以 0600 权限独立保存在私有 ai-secret.json，绝不写入 config.yaml；内置 api.deepseek.com 直连引导规则防止代理断网死锁。
          </p>

          <Show when={!keyInfo().configured || editingKey()}>
            <form class="ai-key-form" onSubmit={handleSaveKey}>
              <input
                type="password"
                class="ai-key-input mono"
                aria-label="设置页 DeepSeek API Key"
                placeholder="输入官方 DeepSeek API Key (sk-...)"
                autocomplete="off"
                spellcheck={false}
                value={keyInput()}
                onInput={(event) => setKeyInput(event.currentTarget.value)}
              />
              <div class="ai-settings-form-foot">
                <label class="ai-verify-check">
                  <input
                    type="checkbox"
                    checked={verifyKey()}
                    onChange={(event) => setVerifyKey(event.currentTarget.checked)}
                  />
                  <span>联网验证有效性</span>
                </label>
                <div class="ai-settings-inline-actions">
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
                  <Button
                    type="submit"
                    tone="primary"
                    size="sm"
                    loading={ai().savingKey()}
                    disabled={!keyInput().trim()}
                  >
                    保存 Key
                  </Button>
                </div>
              </div>
            </form>
          </Show>
        </div>

        {/* Card B: harbor-ai Companion Binary */}
        <div class="ai-settings-card">
          <div class="ai-settings-card-head">
            <div class="ai-settings-card-title">
              <DownloadIcon size={14} />
              <span>harbor-ai 按需伴生引擎</span>
            </div>
            <div class="ai-settings-inline-actions">
              <Show when={plugin().state === 'not_installed' || plugin().state === 'error'}>
                <Button
                  tone="secondary"
                  size="sm"
                  icon={<DownloadIcon size={ICON.xs} />}
                  loading={ai().installingPlugin()}
                  disabled={!plugin().disk_space_ok}
                  onClick={() => { void ai().installPlugin() }}
                >
                  下载并启用
                </Button>
              </Show>
              <Show when={plugin().state === 'outdated'}>
                <Button
                  tone="primary"
                  size="sm"
                  icon={<RefreshCwIcon size={ICON.xs} />}
                  loading={ai().installingPlugin()}
                  disabled={!plugin().disk_space_ok}
                  onClick={() => { void ai().installPlugin() }}
                >
                  更新引擎
                </Button>
              </Show>
              <Show when={ai().isPluginUsable()}>
                <Button
                  tone="ghost"
                  size="sm"
                  icon={<Trash2Icon size={ICON.xs} />}
                  loading={ai().uninstallingPlugin()}
                  onClick={() => { void ai().uninstallPlugin() }}
                >
                  卸载引擎
                </Button>
              </Show>
            </div>
          </div>

          <p class="ai-settings-card-sub">
            {plugin().binary_size_bytes
              ? `已安装体积 ${formatBytes(plugin().binary_size_bytes)} · `
              : ''}
            {plugin().free_disk_bytes !== undefined
              ? `数据分区可用空间 ${formatBytes(plugin().free_disk_bytes)} · `
              : ''}
            仅在发起对话或审批时拉起，空闲 5 分钟自动退出。
          </p>

          <Show when={!plugin().disk_space_ok}>
            <div class="ai-inline-alert warning" role="alert">
              <CircleAlertIcon size={14} />
              <span>
                目标分区可用空间不足 {formatBytes(plugin().min_free_disk_bytes)}，已阻止在线下载以保护设备闪存。
              </span>
            </div>
          </Show>

          <Show when={ai().installingPlugin() || plugin().state === 'installing'}>
            <div class="ai-install-progress">
              <div class="ai-install-meta">
                <span>{describeInstallStage(plugin())}</span>
                <Show when={plugin().downloaded_bytes > 0}>
                  <span class="mono">
                    {formatBytes(plugin().downloaded_bytes)}
                    {plugin().total_bytes ? ` / ${formatBytes(plugin().total_bytes)}` : ''}
                  </span>
                </Show>
              </div>
              <ProgressBar
                value={installProgressPercent()}
                indeterminate={!plugin().total_bytes || plugin().install_stage !== 'downloading'}
                label="伴生引擎下载进度"
              />
            </div>
          </Show>

          <Show when={plugin().binary_path}>
            <div class="ai-offline-path-box">
              <code class="mono" title={plugin().binary_path}>{plugin().binary_path}</code>
              <button
                type="button"
                class="icon-button subtle"
                aria-label="复制伴生引擎路径"
                title="复制路径"
                onClick={() => { void copyPath() }}
              >
                <CopyIcon size={13} />
              </button>
            </div>
          </Show>
        </div>
      </div>
    </div>
  )
}
