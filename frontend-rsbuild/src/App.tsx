import { Match, Show, Switch, createEffect, createSignal } from 'solid-js'
import { LogoIcon, ToastStack } from './components/ui'
import { DesktopWindowChrome } from './components/DesktopWindowChrome'
import { NodeModal } from './components/node-modal/NodeModal'
import { VpsTasks } from './components/VpsTasks'
import { AppShell } from './components/AppShell'
import { SetupWizard } from './views/SetupWizard'
import { useAppController } from './hooks/useAppController'

const LOADING_CARD_DELAY_MS = 250

export type AppScreenMode = 'loading' | 'backend-unreachable' | 'onboarding' | 'dashboard'

export function resolveAppScreenMode(state: {
  firstLoadDone: boolean
  statusLoaded: boolean
  needsOnboarding: boolean
}): AppScreenMode {
  if (!state.firstLoadDone) return 'loading'
  if (!state.statusLoaded) return 'backend-unreachable'
  if (state.needsOnboarding) return 'onboarding'
  return 'dashboard'
}

export default function App() {
  const app = useAppController()
  const [showLoadingCard, setShowLoadingCard] = createSignal(false)
  const screenMode = () => resolveAppScreenMode({
    firstLoadDone: app.firstLoadDone(),
    statusLoaded: app.statusLoaded(),
    needsOnboarding: app.needsOnboarding(),
  })

  // Local loopback status resolves in a few milliseconds; delay the loading
  // card briefly so startup jumps straight to the dashboard without flashing.
  createEffect(
    () => screenMode() === 'loading',
    (loading) => {
      if (!loading) {
        setShowLoadingCard(false)
        return
      }
      const timer = window.setTimeout(() => setShowLoadingCard(true), LOADING_CARD_DELAY_MS)
      return () => window.clearTimeout(timer)
    },
  )

  return (
    <>
      <DesktopWindowChrome />
      <Switch>
        <Match when={screenMode() === 'loading'}>
          <div class="shell-state-screen">
            <Show when={showLoadingCard()}>
              <div class="shell-state-card" role="status">
                <LogoIcon size={40} />
                <strong>正在连接 Harbor…</strong>
                <span class="shell-state-sub">正在读取运行状态与节点配置</span>
              </div>
            </Show>
          </div>
        </Match>

      <Match when={screenMode() === 'backend-unreachable'}>
        <div class="shell-state-screen">
          <div class="shell-state-card" role="status">
            <LogoIcon size={40} />
            <strong>无法连接 Harbor 服务，正在重连…</strong>
            <span class="shell-state-sub">请确认 Harbor 服务进程正在运行</span>
          </div>
        </div>
      </Match>

      <Match when={screenMode() === 'onboarding'}>
        <SetupWizard
          onAddSub={app.handleOnboardingAddSub}
          pendingActions={app.pendingActions()}
          onOpenAddNode={app.openNodeModal}
          showToast={app.showToast}
          onScanVerge={app.scanClashVerge}
          onImportVerge={app.importClashVergeSubs}
          vpsSupported={app.status().vps_supported !== false}
        />
        <VpsTasks tasks={app.vpsTasks()} />
        <ToastStack toasts={app.toasts()} onDismiss={app.dismissToast} />
        <NodeModal
          open={app.showNodeModal()}
          initialMode={app.nodeModalMode()}
          nodeType={app.nodeType()}
          setNodeType={app.setNodeType}
          form={app.nodeForm()}
          setForm={app.setNodeForm}
          loading={app.vpsDeploying() || ['addNode', 'importNodes'].some((action) => app.pendingActions().has(action))}
          onClose={app.closeNodeModal}
          onSubmit={app.handleAddNode}
          onImport={app.handleImportNodes}
          onDeployVps={app.handleDeployVps}
          vpsSupported={app.status().vps_supported !== false}
          relayCandidates={app.ruleNodeNames()}
        />
      </Match>

        <Match when={screenMode() === 'dashboard'}>
          <AppShell app={app} />
        </Match>
      </Switch>
    </>
  )
}
