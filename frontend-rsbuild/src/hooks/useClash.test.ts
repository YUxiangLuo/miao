import { renderHook, waitFor } from '@solidjs/testing-library'
import { createSignal, flush } from 'solid-js'
import { afterEach, describe, expect, it, rs } from '@rstest/core'
import {
  MAX_TRAFFIC_HISTORY,
  collectNodeProtocols,
  collectRuleTargetNodes,
  enrichConnectionsSnapshot,
  isClashProxyGroup,
  mergeDisplayMeasurements,
  useConnections,
  useDelays,
  useTraffic,
} from './useClash'

function deferredResponse() {
  let resolve!: (response: Response) => void
  const promise = new Promise<Response>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

function connectionsResponse(id: string): Response {
  return {
    ok: true,
    json: async () => ({
      connections: [{ id, upload: 0, download: 0 }],
      uploadTotal: 0,
      downloadTotal: 0,
    }),
  } as Response
}

afterEach(() => {
  rs.unstubAllGlobals()
})

describe('isClashProxyGroup', () => {
  it('accepts selector and urltest groups from clash api', () => {
    expect(isClashProxyGroup('Selector')).toBe(true)
    expect(isClashProxyGroup('URLTest')).toBe(true)
    expect(isClashProxyGroup('Direct')).toBe(false)
    expect(isClashProxyGroup(undefined)).toBe(false)
  })
})

describe('useConnections', () => {
  it('ignores an older response that finishes after a newer request', async () => {
    const first = deferredResponse()
    const second = deferredResponse()
    rs.stubGlobal('fetch', rs.fn()
      .mockImplementationOnce(() => first.promise)
      .mockImplementationOnce(() => second.promise))
    const { result } = renderHook(() => useConnections(() => true, '/api/clash'))

    const firstCall = result.fetchConnections()
    const secondCall = result.fetchConnections()

    second.resolve(connectionsResponse('new'))
    await secondCall
    expect(result.connectionsInfo().connections[0]?.id).toBe('new')

    first.resolve(connectionsResponse('old'))
    await firstCall
    expect(result.connectionsInfo().connections[0]?.id).toBe('new')
  })
})

describe('mergeDisplayMeasurements', () => {
  const t1 = Date.parse('2026-09-22T10:00:00Z')
  const t2 = Date.parse('2026-09-22T10:05:00Z')
  const t3 = Date.parse('2026-09-22T10:10:00Z')

  const proxies = {
    proxy: { type: 'URLTest', all: ['hk-1', 'hk-2', 'hk-zero'], history: [{ time: '2026-09-22T10:10:00Z', delay: 50 }] },
    'hk-1': {
      type: 'Hysteria2',
      history: [
        { time: '2026-09-22T10:00:00Z', delay: 180 },
        { time: '2026-09-22T10:05:00Z', delay: 95 },
      ],
    },
    'hk-2': {
      type: 'VLESS',
      history: [{ time: '2026-09-22T10:05:00Z', delay: 120 }],
    },
    'hk-zero': {
      type: 'Trojan',
      history: [{ time: '2026-09-22T10:05:00Z', delay: 0 }],
    },
  }

  it('ignores URLTest history when the active group is not URLTest', () => {
    const merged = mergeDisplayMeasurements({
      proxies,
      isUrlTestGroup: false,
      delays: { 'hk-1': 210 },
      delayMeasuredAt: { 'hk-1': t1 },
    })
    expect(merged).toEqual({
      delays: { 'hk-1': 210 },
      measuredAt: { 'hk-1': t1 },
    })
  })

  it('merges chronological latest history vs manual probes in URLTest mode', () => {
    const merged = mergeDisplayMeasurements({
      proxies,
      isUrlTestGroup: true,
      delays: { 'hk-1': 210, 'hk-2': -1 },
      delayMeasuredAt: { 'hk-1': t1, 'hk-2': t3 },
    })
    expect(merged.delays).toEqual({
      'hk-1': 95,
      'hk-2': -1,
    })
    expect(merged.measuredAt).toEqual({
      'hk-1': t2,
      'hk-2': t3,
    })
    expect(merged.delays.proxy).toBeUndefined()
    expect(merged.delays['hk-zero']).toBeUndefined()
  })
})

describe('enrichConnectionsSnapshot & Clash node collectors', () => {
  it('clamps sub-second poll intervals and counter resets when computing speeds', () => {
    const first = enrichConnectionsSnapshot(
      {
        uploadTotal: 100,
        downloadTotal: 500,
        connections: [{ id: 'c1', upload: 100, download: 500, start: '', chains: [], rule: 'final', rulePayload: '', metadata: {} }],
      },
      { at: 0, connections: new Map() },
      1_000,
    )
    expect(first.info.connections[0]).toMatchObject({ uploadSpeed: 0, downloadSpeed: 0 })

    const second = enrichConnectionsSnapshot(
      {
        uploadTotal: 140,
        downloadTotal: 800,
        connections: [{ id: 'c1', upload: 40, download: 800, start: '', chains: [], rule: 'final', rulePayload: '', metadata: {} }],
      },
      first.snapshot,
      1_200,
    )
    expect(second.info.connections[0]).toMatchObject({ uploadSpeed: 0, downloadSpeed: 300 })
  })

  it('collects non-group node protocols and rule target candidates', () => {
    const proxies = {
      proxy: { type: 'Selector', all: ['hk-1', 'direct'] },
      direct: { type: 'Direct' },
      'hk-1': { type: 'Hysteria2' },
    }
    expect(collectNodeProtocols(proxies)).toEqual({ direct: 'Direct', 'hk-1': 'Hysteria2' })
    expect(collectRuleTargetNodes([{ tag: 'manual-1' }, { tag: 'hk-1' }], proxies)).toEqual(['manual-1', 'hk-1'])
  })
})

describe('useDelays batch progress and cancellation', () => {
  it('tracks completed batch progress and preserves finished measurements when cancelled mid-flight', async () => {
    const secondProbe = deferredResponse()
    rs.stubGlobal('fetch', rs.fn(async (input, init?: RequestInit) => {
      const url = String(input)
      if (url.includes(encodeURIComponent('jp-fast'))) {
        return {
          ok: true,
          json: async () => ({ delay: 42 }),
        } as Response
      }
      if (url.includes(encodeURIComponent('jp-pending'))) {
        init?.signal?.addEventListener('abort', () => {
          secondProbe.resolve({
            ok: false,
            json: async () => ({}),
          } as Response)
        })
        return secondProbe.promise
      }
      throw new Error(`Unexpected delay URL: ${url}`)
    }))

    const { result } = renderHook(() => useDelays())
    const batchPromise = result.testGroupDelays('/api/clash', 'proxy', ['jp-fast', 'jp-pending'])

    await waitFor(() => {
      flush()
      expect(result.delays()['jp-fast']).toBe(42)
    })
    expect(result.batchProgress()).toMatchObject({
      running: true,
      completed: 1,
      total: 2,
    })
    expect(result.testingNodes()['jp-pending']).toBe(true)

    result.cancelGroupDelays()
    await batchPromise
    flush()

    expect(result.testingGroup()).toBe('')
    expect(result.batchProgress().running).toBe(false)
    expect(result.testingNodes()).toEqual({})
    expect(result.delays()['jp-fast']).toBe(42)
    expect(result.delays()['jp-pending']).toBeUndefined()
  })
})

describe('useTraffic', () => {
  class TrafficSocket {
    static CONNECTING = 0
    static OPEN = 1
    static instances: TrafficSocket[] = []
    readyState = 1
    onopen: (() => void) | null = null
    onclose: (() => void) | null = null
    onerror: (() => void) | null = null
    onmessage: ((event: { data: string }) => void) | null = null
    constructor() { TrafficSocket.instances.push(this) }
    close() { this.readyState = 3 }
  }

  afterEach(() => {
    rs.useRealTimers()
    TrafficSocket.instances = []
  })

  it('caps history at MAX_TRAFFIC_HISTORY, clamps negatives, prunes samples older than 60s, and resets on close/not-ready', () => {
    rs.useFakeTimers()
    rs.setSystemTime(1_000_000)
    rs.stubGlobal('WebSocket', TrafficSocket)

    const [ready, setReady] = createSignal(true)
    const { result, cleanup } = renderHook(() => useTraffic(ready))
    flush()
    expect(TrafficSocket.instances).toHaveLength(1)
    const ws = TrafficSocket.instances[0]
    ws.onopen?.()

    // Negative values clamp to 0; history caps at 60 entries
    for (let i = 0; i < MAX_TRAFFIC_HISTORY + 5; i++) {
      rs.setSystemTime(1_000_000 + i * 500)
      ws.onmessage?.({ data: JSON.stringify({ up: i === 0 ? -10 : i * 10, down: i * 100 }) })
    }
    flush()
    expect(result.trafficHistory()).toHaveLength(MAX_TRAFFIC_HISTORY)
    expect(result.trafficHistory()[0]).toMatchObject({ up: 50, down: 500 })
    expect(result.traffic()).toEqual({ up: 640, down: 6400 })

    // After a 90s gap (e.g. tab sleep), old samples outside the 60s window are pruned;
    // pure-proxy session totals (upTotal / downTotal) are parsed and clamped to >= 0
    rs.setSystemTime(1_000_000 + 64 * 500 + 90_000)
    ws.onmessage?.({
      data: JSON.stringify({ up: -5, down: 1200, upTotal: -100, downTotal: 524288 }),
    })
    flush()
    expect(result.traffic()).toEqual({ up: 0, down: 1200, upTotal: 0, downTotal: 524288 })
    expect(result.trafficHistory()).toHaveLength(1)

    // WebSocket disconnect immediately clears frozen speeds, totals, and history
    ws.onclose?.()
    flush()
    expect(result.traffic()).toEqual({})
    expect(result.trafficHistory()).toEqual([])

    // Becoming not ready also clears state cleanly
    setReady(false)
    flush()
    expect(result.traffic()).toEqual({})
    expect(result.trafficHistory()).toEqual([])
    cleanup()
  })
})
