import { For, Show } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { ICON } from '../tokens'
import { getMotionPreference, setMotionPreference, type MotionPreference } from '../motion'
import { Button } from '../components/ui'
import { McpControl } from '../components/McpControl'
import { formatUptime } from '../utils'
import { describeVersionCheckFailure } from '../hooks/upgrade'
import type { useAppController } from '../hooks/useAppController'
import {
  ClockIcon,
  DownloadIcon,
  ShieldCheckIcon,
  SlidersIcon,
  WaypointsIcon,
} from '../components/icons'

type AppController = ReturnType<typeof useAppController>

export interface SettingsViewProps {
  app: AppController
  banners?: JSX.Element
  onOpenSchedule: () => void
}

const MOTION_OPTIONS: ReadonlyArray<{ value: MotionPreference; label: string }> = [
  { value: 'system', label: '跟随系统' },
  { value: 'full', label: '标准' },
  { value: 'reduced', label: '精简' },
  { value: 'off', label: '关闭' },
]

export function SettingsView(props: SettingsViewProps): JSX.Element {
  const app = () => props.app

  const currentVersion = () => `v${(app().versionInfo().current || '未知').replace(/^v/, '')}`
  const versionFailureHint = () => (
    app().versionInfo().has_update
      ? null
      : describeVersionCheckFailure(app().versionInfo(), app().versionError())
  )

  return (
    <>
      <header class="workspace-topbar" data-tauri-drag-region="true">
        <div class="workspace-topbar-left">
          <h1 class="page-title">系统设置</h1>
        </div>
      </header>

      {props.banners}

      {/* Group 1: Automation & AI Integration */}
      <section class="surface-box" aria-label="自动化与外部集成">
        <div class="surface-header">
          <h2 class="surface-title">自动化与 AI 接入</h2>
        </div>

        <div class="settings-row">
          <div class="settings-row-lead">
            <span class="feature-icon-badge indigo" aria-hidden="true">
              <ClockIcon size={16} />
            </span>
            <div class="row-main">
              <div class="row-title">订阅定时刷新</div>
              <div class="row-sub">
                按系统本地时区设置每日自动拉取订阅节点并热更新配置的时间点。
              </div>
            </div>
          </div>
          <div class="row-end">
            <Button
              tone="secondary"
              size="sm"
              icon={<ClockIcon size={ICON.xs} />}
              onClick={props.onOpenSchedule}
            >
              配置定时刷新
            </Button>
          </div>
        </div>

        <div class="settings-row-stack">
          <div class="settings-row-top">
            <div class="settings-row-lead">
              <span class="feature-icon-badge violet" aria-hidden="true">
                <WaypointsIcon size={16} />
              </span>
              <div class="row-main">
                <div class="row-title">Model Context Protocol (MCP)</div>
                <div class="row-sub">
                  开启后可通过本地 Streamable HTTP 端点接入 Claude Code 或 Codex 查询状态、测速与管理配置。
                </div>
              </div>
            </div>
          </div>

          <McpControl
            enabled={app().status().mcp}
            pending={app().pendingActions().has('toggleMcp')}
            onToggle={(enabled) => { void app().handleToggleMcp(enabled) }}
            showToast={app().showToast}
          />
        </div>
      </section>

      {/* Group 2: Interface Motion & System Runtime / Version */}
      <section class="surface-box" aria-label="界面与版本信息">
        <div class="surface-header">
          <h2 class="surface-title">界面与系统版本</h2>
        </div>

        <div class="settings-row">
          <div class="settings-row-lead">
            <span class="feature-icon-badge sky" aria-hidden="true">
              <SlidersIcon size={16} />
            </span>
            <div class="row-main">
              <div class="row-title">界面动效</div>
              <div class="row-sub">
                控制浮层、抽屉与节点重排过渡；精简模式消除位移缩放仅保留微淡入，关闭模式全部瞬时切换。
              </div>
            </div>
          </div>
          <div class="row-end">
            <div class="seg-rail" role="group" aria-label="界面动效">
              <For each={MOTION_OPTIONS}>
                {(opt) => {
                  const active = () => getMotionPreference() === opt.value
                  return (
                    <button
                      type="button"
                      class={['seg-btn', { active: active() }]}
                      aria-pressed={active() ? 'true' : 'false'}
                      onClick={() => setMotionPreference(opt.value)}
                    >
                      <span>{opt.label}</span>
                    </button>
                  )
                }}
              </For>
            </div>
          </div>
        </div>

        <div class="settings-row-stack">
          <div class="settings-row-top">
            <div class="settings-row-lead">
              <span class="feature-icon-badge teal" aria-hidden="true">
                <ShieldCheckIcon size={16} />
              </span>
              <div class="row-main">
                <div class="row-title">
                  <span>Harbor 版本与内核状态</span>
                </div>
                <div class="row-sub">
                  {app().upgrading() && app().upgradeMessage()
                    ? app().upgradeMessage()
                    : versionFailureHint()
                      ? versionFailureHint()
                      : app().versionInfo().upgrade_supported === false
                        ? '前往 GitHub Release 下载最新安装包（覆盖安装前请先从托盘退出）'
                        : '检查 GitHub Release 最新版本并支持在线无缝更新'}
                </div>
              </div>
            </div>

            <Show when={!app().versionInfo().has_update}>
              <div class="row-end">
                <Button
                  tone="secondary"
                  size="sm"
                  loading={app().upgrading() || app().checkingVersion()}
                  onClick={() => { void app().handleUpgradeClick() }}
                >
                  检查更新
                </Button>
              </div>
            </Show>
          </div>

          <Show when={app().versionInfo().has_update && app().versionInfo().latest}>
            {(latest) => (
              <div class="settings-update-banner" role="status">
                <div class="settings-update-main">
                  <span class="feature-icon-badge emerald" aria-hidden="true">
                    <DownloadIcon size={15} />
                  </span>
                  <div class="settings-update-text">
                    <strong>发现新版本 {latest()}</strong>
                    <span>
                      当前运行 {currentVersion()}，{app().versionInfo().upgrade_supported === false ? '可前往 Release 下载最新安装包' : '点击立即在线更新并自动重启'}
                    </span>
                  </div>
                </div>
                <Button
                  tone="primary"
                  size="sm"
                  loading={app().upgrading() || app().checkingVersion()}
                  onClick={() => { void app().handleUpgradeClick() }}
                >
                  {app().versionInfo().upgrade_supported === false ? '前往下载' : '立即更新'}
                </Button>
              </div>
            )}
          </Show>

          <div class="settings-runtime-grid">
            <div class="settings-runtime-stat">
              <span class="settings-runtime-label">当前版本</span>
              <span class="settings-runtime-value">{currentVersion()}</span>
            </div>
            <div class="settings-runtime-stat">
              <span class="settings-runtime-label">运行平台</span>
              <span class="settings-runtime-value">{app().status().platform || '—'}</span>
            </div>
            <div class="settings-runtime-stat">
              <span class="settings-runtime-label">内核进程</span>
              <span class="settings-runtime-value">
                {app().status().ready && app().status().pid != null ? `PID ${app().status().pid}` : '未运行'}
              </span>
            </div>
            <div class="settings-runtime-stat">
              <span class="settings-runtime-label">连续运行</span>
              <span class="settings-runtime-value">
                {app().status().ready ? formatUptime(app().status().uptime_secs) : '—'}
              </span>
            </div>
          </div>
        </div>
      </section>
    </>
  )
}
