import { renderHook } from '@solidjs/testing-library'
import { flush } from 'solid-js'
import { afterEach, expect, it, rs } from '@rstest/core'
import { useWebSocket } from './useWebSocket'

class Socket {
  static CONNECTING = 0
  static OPEN = 1
  static instances: Socket[] = []
  readyState = 1
  closedCount = 0
  onclose: (() => void) | null = null
  onopen: (() => void) | null = null
  onerror: (() => void) | null = null
  onmessage: ((event: { data: string }) => void) | null = null
  constructor() { Socket.instances.push(this) }
  close() {
    this.closedCount++
    this.readyState = 3
  }
}

afterEach(() => {
  rs.useRealTimers()
  rs.unstubAllGlobals()
  Reflect.deleteProperty(document, 'hidden')
  Socket.instances = []
})

function visibility(hidden: boolean) {
  Object.defineProperty(document, 'hidden', { configurable: true, value: hidden })
  document.dispatchEvent(new Event('visibilitychange'))
}

it('does not reconnect when the retained socket closes after the page becomes hidden', async () => {
  rs.useFakeTimers()
  rs.stubGlobal('WebSocket', Socket)
  visibility(false)
  const { cleanup } = renderHook(() => useWebSocket('ws://localhost/mock', () => {}))
  flush()
  expect(Socket.instances).toHaveLength(1)
  visibility(true)
  Socket.instances[0].onclose?.()
  await rs.advanceTimersByTimeAsync(60_000)
  expect(Socket.instances).toHaveLength(1)
  visibility(false)
  expect(Socket.instances).toHaveLength(2)
  Socket.instances[1].onclose?.()
  await rs.advanceTimersByTimeAsync(1500)
  expect(Socket.instances).toHaveLength(3)
  cleanup()
  await rs.advanceTimersByTimeAsync(60_000)
  expect(Socket.instances).toHaveLength(3)
})

it('does not open an initial connection in a hidden page', () => {
  rs.stubGlobal('WebSocket', Socket)
  visibility(true)
  renderHook(() => useWebSocket('ws://localhost/mock', () => {}))
  flush()
  expect(Socket.instances).toHaveLength(0)
  visibility(false)
  expect(Socket.instances).toHaveLength(1)
})

it('preserves exponential backoff when server opens 101 then immediately closes without data, and resets after a valid message', async () => {
  rs.useFakeTimers()
  rs.spyOn(Math, 'random').mockReturnValue(0)
  rs.stubGlobal('WebSocket', Socket)
  visibility(false)

  const onClose = rs.fn()
  const { cleanup } = renderHook(() => useWebSocket('ws://localhost/mock', () => {}, true, { onClose }))
  flush()
  expect(Socket.instances).toHaveLength(1)

  // First failure: server upgrades 101 (onopen) then closes immediately (upstream down) -> retryCount 0 => 1000ms
  Socket.instances[0].onopen?.()
  Socket.instances[0].onclose?.()
  expect(onClose).toHaveBeenCalledTimes(1)
  await rs.advanceTimersByTimeAsync(999)
  expect(Socket.instances).toHaveLength(1)
  await rs.advanceTimersByTimeAsync(1)
  expect(Socket.instances).toHaveLength(2)

  // Second consecutive failure with onopen -> backoff must grow to 2000ms (not reset to 1000ms)
  Socket.instances[1].onopen?.()
  Socket.instances[1].onclose?.()
  await rs.advanceTimersByTimeAsync(1500)
  expect(Socket.instances).toHaveLength(2)
  await rs.advanceTimersByTimeAsync(500)
  expect(Socket.instances).toHaveLength(3)

  // Receiving a valid JSON message resets retryCount back to 0 -> next close waits 1000ms
  Socket.instances[2].onopen?.()
  Socket.instances[2].onmessage?.({ data: '{"ok":true}' })
  Socket.instances[2].onclose?.()
  await rs.advanceTimersByTimeAsync(1000)
  expect(Socket.instances).toHaveLength(4)

  cleanup()
  rs.restoreAllMocks()
})

it('closes silent half-open sockets after silenceTimeoutMs, pauses while hidden, and honors manual close()', async () => {
  rs.useFakeTimers()
  rs.spyOn(Math, 'random').mockReturnValue(0)
  rs.stubGlobal('WebSocket', Socket)
  visibility(false)

  const onClose = rs.fn()
  const { result, cleanup } = renderHook(() =>
    useWebSocket('ws://localhost/mock', () => {}, true, { onClose, silenceTimeoutMs: 6000 }),
  )
  flush()
  const first = Socket.instances[0]
  first.onopen?.()

  // Messages keep the watchdog alive
  await rs.advanceTimersByTimeAsync(4000)
  first.onmessage?.({ data: '{"up":1,"down":2}' })
  await rs.advanceTimersByTimeAsync(4000)
  expect(first.closedCount).toBe(0)

  // Silence beyond 6000ms closes dead socket, invokes onClose, and schedules reconnect
  await rs.advanceTimersByTimeAsync(2000)
  expect(first.closedCount).toBe(1)
  expect(onClose).toHaveBeenCalledTimes(1)
  await rs.advanceTimersByTimeAsync(1000)
  expect(Socket.instances).toHaveLength(2)

  // Closing a CONNECTING socket defers close() until onopen instead of aborting mid-handshake
  const second = Socket.instances[1]
  second.readyState = Socket.CONNECTING
  result.close()
  expect(second.closedCount).toBe(0)
  second.readyState = Socket.OPEN
  second.onopen?.()
  expect(second.closedCount).toBe(1)

  // Manual close() must not revive on visibilitychange
  visibility(true)
  visibility(false)
  expect(Socket.instances).toHaveLength(2)

  cleanup()
  rs.restoreAllMocks()
})
