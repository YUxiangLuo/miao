import { renderHook } from '@solidjs/testing-library'
import { createSignal, flush } from 'solid-js'
import { afterEach, expect, it, rs } from '@rstest/core'
import { useStatus, useNodes } from './useResources'
import { useDelays, useProxies } from './useClash'
import {
  isInitialLoadComplete,
  shouldAutoTestCurrentNode,
  shouldEnterOnboarding,
  useAppData,
  VERSION_POLL_INTERVAL,
  VERSION_RETRY_DELAYS_MS,
} from './useAppData'
import { resolveAppScreenMode } from '../App'
import { usePolling } from './usePolling'
import { INITIAL_AI_SESSION, INITIAL_AI_STATUS, useAiAssistant } from './useAiAssistant'
import { READ_TIMEOUT_MS } from './request'
import { nodeMock, statusMock } from '../testFixtures'

function deferred() {
  let resolve!: (value: Response) => void
  const promise = new Promise<Response>((done) => { resolve = done })
  return { resolve, promise }
}

function response(data: unknown) {
  return { ok: true, json: async () => data } as Response
}

afterEach(() => {
  rs.useRealTimers()
  rs.unstubAllGlobals()
})

it('retains cached nodes on read failure and clears the error only after successful recovery', async () => {
  const node = nodeMock({ tag: 'cached-node' })
  const fetch = rs.fn()
    .mockResolvedValueOnce(response({ success: true, data: [node] }))
    .mockRejectedValueOnce(new Error('connection lost'))
    .mockResolvedValueOnce(response({ success: true, data: [] }))
  rs.stubGlobal('fetch', fetch)
  const { result } = renderHook(() => useNodes())
  expect(await result.fetchNodes()).toEqual({ status: 'success', data: [node] })
  expect(await result.fetchNodes()).toEqual({ status: 'error', error: 'connection lost' })
  expect(result.nodes()).toEqual([node])
  expect(result.nodesError()).toBe('connection lost')
  await result.fetchNodes()
  expect(result.nodesError()).toBe('')
  expect(result.nodes()).toEqual([])
})

it('does not publish an error from an obsolete list request', async () => {
  const old = deferred()
  rs.stubGlobal('fetch', rs.fn()
    .mockImplementationOnce(() => old.promise)
    .mockResolvedValueOnce(response({ success: true, data: [] })))
  const { result } = renderHook(() => useNodes())
  const previous = result.fetchNodes()
  await result.fetchNodes()
  old.resolve(response({ success: false, message: 'obsolete error' }))
  expect(await previous).toEqual({ status: 'superseded' })
  expect(result.nodesError()).toBe('')
  expect(result.nodesAvailable()).toBe(true)
})

it('uses the request-start revision even through a retained refresh callback', async () => {
  const pending = deferred()
  const fetchMock = rs.fn().mockResolvedValue(response({ success: true, data: [] }))
  rs.stubGlobal('fetch', fetchMock)
  const [revision, setRevision] = createSignal(1)
  const { result } = renderHook(() => useNodes(revision))
  const retained = result.fetchNodes
  await retained()
  setRevision(2)
  flush()
  await result.fetchNodes()
  expect(result.nodesCurrent()).toBe(true)
  await retained()
  expect(result.nodesCurrent()).toBe(true)

  fetchMock.mockImplementationOnce(() => pending.promise)
  const inFlight = retained()
  setRevision(3)
  flush()
  pending.resolve(response({ success: true, data: [] }))
  await inFlight
  expect(result.nodesCurrent()).toBe(false)
  await retained()
  expect(result.nodesCurrent()).toBe(true)
})

it('keeps the latest status when an older response arrives last', async () => {
  const old = deferred()
  const fresh = deferred()
  rs.stubGlobal('fetch', rs.fn().mockImplementationOnce(() => old.promise).mockImplementationOnce(() => fresh.promise))
  const { result } = renderHook(() => useStatus())
  const a = result.fetchStatus()
  const b = result.fetchStatus()
  fresh.resolve(response({ success: true, data: statusMock({ running: true }) }))
  await b
  expect(result.status().ready).toBe(true)
  old.resolve(response({ success: true, data: statusMock({ running: false }) }))
  await a
  expect(result.status().ready).toBe(true)
})

it('discards proxy responses from before the service stopped', async () => {
  const old = deferred()
  rs.stubGlobal('fetch', rs.fn(() => old.promise))
  const [ready, setReady] = createSignal(true)
  const { result } = renderHook(() => useProxies(ready))
  const a = result.fetchProxies()
  setReady(false)
  flush()
  expect(result.proxies()).toEqual({})
  old.resolve(response({ proxies: { proxy: { type: 'Selector', all: ['old-node'], now: 'old-node' } } }))
  await a
  expect(result.primaryGroup()).toBeNull()
})

it('discards measurements after their generation is cleared', async () => {
  const old = deferred()
  rs.stubGlobal('fetch', rs.fn(() => old.promise))
  const { result } = renderHook(() => useDelays())
  const a = result.testDelay('/api/clash', 'old-node')
  result.clearDelays()
  old.resolve(response({ delay: 123 }))
  await a
  expect(result.delays()['old-node']).toBeUndefined()
})

it('gates fresh and retained proxy callbacks while stopped and allows restart', async () => {
  const fetchMock = rs.fn(async () => response({ proxies: { proxy: { type: 'Selector', all: ['node'], now: 'node' } } }))
  rs.stubGlobal('fetch', fetchMock)
  const [ready, setReady] = createSignal(true)
  const { result } = renderHook(() => useProxies(ready))
  const retained = result.fetchProxies
  setReady(false)
  flush()
  await retained()
  await result.fetchProxies()
  expect(result.proxies()).toEqual({})
  expect(fetchMock).not.toHaveBeenCalled()
  setReady(true)
  flush()
  await retained()
  expect(result.primaryGroup()?.now).toBe('node')
})

it.each([false, true])('waits for revised configuration before onboarding (new node: %s)', async (hasNode) => {
  rs.useFakeTimers()
  let revision = 1
  let pending = deferred()
  rs.stubGlobal('fetch', rs.fn(async (input: string) => {
    if (input === '/api/status') return response({ success: true, data: statusMock({ ready: false, data_revision: revision }) })
    if (input === '/api/nodes' && revision === 2) return pending.promise
    return response({ success: true, data: input === '/api/version' ? {} : [] })
  }))
  const { result } = renderHook(() => useAppData())
  flush()
  await rs.advanceTimersByTimeAsync(0)
  flush()
  expect(result.needsOnboarding()).toBe(true)
  revision = 2
  await result.fetchStatus()
  flush()
  expect(result.needsOnboarding()).toBe(false)
  const nodes = hasNode ? [nodeMock({ tag: 'new-node' })] : []
  pending.resolve(response({ success: true, data: nodes }))
  await rs.advanceTimersByTimeAsync(0)
  flush()
  expect(result.needsOnboarding()).toBe(!hasNode)
  pending = deferred()
  await rs.advanceTimersByTimeAsync(30_000)
  flush()
  expect(result.needsOnboarding()).toBe(!hasNode)
  pending.resolve(response({ success: true, data: nodes }))
  await rs.advanceTimersByTimeAsync(0)
  flush()
  expect(result.needsOnboarding()).toBe(!hasNode)
})

it('times out a stuck initial read and recovers through polling', async () => {
  rs.useFakeTimers()
  const fetchMock = rs.fn()
    .mockImplementationOnce(() => new Promise(() => {}))
    .mockResolvedValue(response({ success: true, data: statusMock({ running: true }) }))
  rs.stubGlobal('fetch', fetchMock)
  const { result } = renderHook(() => {
    const status = useStatus()
    usePolling([status.fetchStatus])
    return status
  })
  flush()
  await Promise.resolve()
  await rs.advanceTimersByTimeAsync(READ_TIMEOUT_MS)
  expect(result.statusSettled()).toBe(true)
  expect(result.statusLoaded()).toBe(false)
  await rs.advanceTimersByTimeAsync(3000)
  expect(result.statusLoaded()).toBe(true)
  expect(result.status().ready).toBe(true)
})

it('cancels the remaining batch queue when measurements are cleared', async () => {
  const fetchMock = rs.fn(() => new Promise<Response>(() => {}))
  rs.stubGlobal('fetch', fetchMock)
  const { result } = renderHook(() => useDelays())
  const batch = result.testGroupDelays('/api/clash', 'proxy', Array.from({ length: 20 }, (_, i) => `node-${i}`))
  expect(fetchMock).toHaveBeenCalledTimes(6)
  result.clearDelays()
  await batch
  expect(fetchMock).toHaveBeenCalledTimes(6)
  expect(result.testingGroup()).toBe('')
  expect(result.testingNodes()).toEqual({})
})

it('refreshes configuration on revision changes instead of every health poll', async () => {
  rs.useFakeTimers()
  let revision = 1
  const reads: string[] = []
  rs.stubGlobal('fetch', rs.fn(async (input: string) => {
    reads.push(input)
    if (input === '/api/status') return response({ success: true, data: statusMock({ data_revision: revision }) })
    return response({ success: true, data: input === '/api/version' ? {} : [] })
  }))
  renderHook(() => useAppData())
  flush()
  await rs.advanceTimersByTimeAsync(0)
  flush()
  expect(reads.filter((path) => path === '/api/subs')).toHaveLength(1)
  await rs.advanceTimersByTimeAsync(9000)
  expect(reads.filter((path) => path === '/api/subs')).toHaveLength(1)
  revision++
  await rs.advanceTimersByTimeAsync(3000)
  flush()
  expect(reads.filter((path) => path === '/api/subs')).toHaveLength(2)
})

it('evaluates startup, onboarding, and auto-probe gates without false positives', () => {
  expect(isInitialLoadComplete({
    statusSettled: true, statusLoaded: false, subsSettled: false, nodesSettled: false, rulesSettled: false,
  })).toBe(true)
  expect(resolveAppScreenMode({ firstLoadDone: true, statusLoaded: false, needsOnboarding: false }))
    .toBe('backend-unreachable')

  const baseOnboarding = {
    firstLoadDone: true,
    statusLoaded: true,
    backendUnreachable: false,
    initializing: false,
    ready: false,
    subsCurrent: true,
    nodesCurrent: true,
    rulesCurrent: true,
    subsAvailable: true,
    nodesAvailable: true,
    subsError: '',
    nodesError: '',
    rulesError: '',
    subsCount: 0,
    nodesCount: 0,
  }
  expect(shouldEnterOnboarding(baseOnboarding)).toBe(true)
  expect(shouldEnterOnboarding({ ...baseOnboarding, backendUnreachable: true })).toBe(false)
  expect(shouldEnterOnboarding({ ...baseOnboarding, nodesCurrent: false })).toBe(false)
  expect(shouldEnterOnboarding({ ...baseOnboarding, rulesError: 'timeout' })).toBe(false)
  expect(shouldEnterOnboarding({ ...baseOnboarding, subsCount: 1 })).toBe(false)

  expect(shouldAutoTestCurrentNode({
    ready: true, initializing: false, currentNodeName: 'hk-1', isUrlTestGroup: false, lastAutoTestedNode: '',
  })).toBe(true)
  expect(shouldAutoTestCurrentNode({
    ready: true, initializing: false, currentNodeName: 'hk-1', isUrlTestGroup: true, lastAutoTestedNode: '',
  })).toBe(false)
  expect(shouldAutoTestCurrentNode({
    ready: true, initializing: false, currentNodeName: 'hk-1', isUrlTestGroup: false, lastAutoTestedNode: 'hk-1',
  })).toBe(false)
})

it('re-checks version automatically when kernel transitions to ready and retries transient failures', async () => {
  rs.useFakeTimers()
  let ready = false
  let versionAttempt = 0
  rs.stubGlobal('fetch', rs.fn(async (input: string) => {
    if (input === '/api/status') {
      return response({ success: true, data: statusMock({ running: ready, ready, data_revision: 1 }) })
    }
    if (input === '/api/clash/proxies') return response({ proxies: {} })
    if (input === '/api/clash/connections') return response({ connections: [] })
    if (input === '/api/version') {
      versionAttempt += 1
      if (!ready) {
        return response({
          success: true,
          data: {
            current: 'v0.55.1',
            latest: null,
            has_update: false,
            download_url: null,
            upgrade_supported: true,
            check_status: 'skipped',
          },
        })
      }
      if (versionAttempt === 2) {
        return response({
          success: true,
          data: {
            current: 'v0.55.1',
            latest: null,
            has_update: false,
            download_url: null,
            upgrade_supported: true,
            check_status: 'timeout',
            check_error: 'timeout',
          },
        })
      }
      return response({
        success: true,
        data: {
          current: 'v0.55.1',
          latest: 'v0.56.0',
          has_update: true,
          download_url: 'https://github.com/YUxiangLuo/miao/releases/download/v0.56.0/harbor-linux-arm64',
          upgrade_supported: true,
          check_status: 'ok',
        },
      })
    }
    return response({ success: true, data: [] })
  }))

  const { result } = renderHook(() => useAppData())
  flush()
  await rs.advanceTimersByTimeAsync(0)
  flush()

  // Initial fetch while kernel not ready still populates current version.
  expect(versionAttempt).toBe(1)
  expect(result.versionInfo().current).toBe('v0.55.1')
  expect(result.versionInfo().has_update).toBe(false)

  // Once kernel becomes ready, version check runs automatically without manual refresh.
  ready = true
  await result.fetchStatus()
  flush()
  await rs.advanceTimersByTimeAsync(0)
  flush()
  expect(versionAttempt).toBe(2)
  expect(result.versionInfo().check_status).toBe('timeout')

  // Transient failure self-heals via bounded short backoff (60s) instead of waiting 30m.
  await rs.advanceTimersByTimeAsync(VERSION_RETRY_DELAYS_MS[0])
  flush()
  expect(versionAttempt).toBe(3)
  expect(result.versionInfo().has_update).toBe(true)
  expect(result.versionInfo().latest).toBe('v0.56.0')

  // Periodic polling keeps checking after 30 minutes.
  await rs.advanceTimersByTimeAsync(VERSION_POLL_INTERVAL)
  flush()
  expect(versionAttempt).toBeGreaterThanOrEqual(4)
})

function assistantHook() {
  return renderHook(() => useAiAssistant({
    activeNav: () => 'overview',
    showToast: rs.fn(),
    fetchStatus: rs.fn(),
  } as unknown as Parameters<typeof useAiAssistant>[0])).result
}

it('a delayed session read cannot repopulate a cleared drawer', async () => {
  const previous = deferred()
  const empty = { session_id: 'default', running: false, messages: [] }
  const fetch = rs.fn()
    .mockImplementationOnce(() => previous.promise)
    .mockResolvedValueOnce(response({ success: true, data: empty }))
  rs.stubGlobal('fetch', fetch)
  const result = assistantHook()
  const before = result.fetchAiSession()
  expect(await result.clearSession()).toBe(true)
  flush()
  expect(result.session().messages).toHaveLength(0)
  previous.resolve(response({ success: true, data: { ...empty, messages: [{ role: 'user', content: 'earlier' }] } }))
  await before
  flush()
  expect(result.session().messages).toHaveLength(0)
})

it('ignores late message and approval replies after clearing the session', async () => {
  for (const operation of ['send', 'approve']) {
    const delayed = deferred()
    rs.stubGlobal('fetch', rs.fn()
      .mockImplementationOnce(() => delayed.promise)
      .mockResolvedValueOnce(response({ success: true, data: INITIAL_AI_SESSION })))
    const ai = assistantHook()
    const action = operation === 'send' ? ai.sendMessage('test') : ai.resolveApproval('9', true)
    expect(await ai.clearSession()).toBe(true)
    delayed.resolve(response({ success: true, data: { ...INITIAL_AI_SESSION, running: true } }))
    await action
    flush()
    expect(ai.session()).toEqual(INITIAL_AI_SESSION)
    expect(ai.aiStatus().active_turn).toBe(false)
  }
})

it('prefers newer events to pending reads and detaches the event source across clear', async () => {
  type Listener = (event: { data: string }) => void
  const sources: Array<{ onmessage: Listener | null, close: () => void }> = []
  rs.stubGlobal('EventSource', class {
    onmessage: Listener | null = null
    close = rs.fn()
    constructor() { sources.push(this) }
  })
  const previous = deferred()
  rs.stubGlobal('fetch', rs.fn((url: string) => {
    if (url === '/api/ai/session') return previous.promise
    return Promise.resolve(response({ success: true, data: url.endsWith('/clear') ? INITIAL_AI_SESSION : INITIAL_AI_STATUS }))
  }))
  const ai = assistantHook()
  ai.openDrawer()
  flush()
  const old = sources[0].onmessage!
  const next = { ...INITIAL_AI_SESSION, running: true }
  const event = { data: JSON.stringify({ type: 'session_snapshot', session: next }) }
  old(event)
  previous.resolve(response({ success: true, data: INITIAL_AI_SESSION }))
  await Promise.resolve()
  flush()
  expect(ai.session()).toEqual(next)
  expect(await ai.clearSession()).toBe(true)
  flush()
  old(event)
  flush()
  expect(sources[0].close).toHaveBeenCalled()
  expect(ai.session()).toEqual(INITIAL_AI_SESSION)
  expect(ai.aiStatus().active_turn).toBe(false)
})

it('reloads the authoritative session after a failed clear', async () => {
  const restored = { ...INITIAL_AI_SESSION, session_id: 'current' }
  rs.stubGlobal('fetch', rs.fn()
    .mockResolvedValueOnce(response({ success: false, message: 'clear failed' }))
    .mockResolvedValueOnce(response({ success: true, data: restored })))
  const ai = assistantHook()
  expect(await ai.clearSession()).toBe(false)
  await rs.waitFor(() => {
    flush()
    expect(ai.session()).toEqual(restored)
  })
})
