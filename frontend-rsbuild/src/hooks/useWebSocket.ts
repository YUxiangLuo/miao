import { createEffect, createMemo, type Accessor } from 'solid-js'

const BASE_DELAY = 1000
const MAX_DELAY = 15000

export interface UseWebSocketOptions {
  onClose?: () => void
  silenceTimeoutMs?: number
}

/**
 * 健壮的 WebSocket 原语
 * - 指数退避重连（延迟封顶，无次数上限；仅在收到有效消息后重置退避）
 * - 页面可见性感知与静默超时检测（识别半开 TCP 连接）
 * - 正常/异常关闭区分处理
 */
export function useWebSocket<T = unknown>(
  url: Accessor<string> | string,
  onMessage: (data: T) => void,
  enabled: Accessor<boolean> | boolean = true,
  options?: UseWebSocketOptions,
) {
  const getUrl = typeof url === 'function' ? url : () => url
  const getEnabled = typeof enabled === 'function' ? enabled : () => enabled
  const silenceTimeoutMs = options?.silenceTimeoutMs ?? 0

  let ws: WebSocket | null = null
  let retryCount = 0
  let retryTimer: number | null = null
  let silenceTimer: number | null = null
  let isEnabled = false
  let currentUrl = ''

  const getRetryDelay = () => {
    const delay = Math.min(BASE_DELAY * Math.pow(2, retryCount), MAX_DELAY)
    return delay + Math.random() * 500
  }

  const clearSilenceTimer = () => {
    if (silenceTimer !== null) {
      window.clearTimeout(silenceTimer)
      silenceTimer = null
    }
  }

  const clearRetryTimer = () => {
    if (retryTimer !== null) {
      window.clearTimeout(retryTimer)
      retryTimer = null
    }
  }

  const scheduleReconnect = () => {
    if (!isEnabled || document.hidden) return
    clearRetryTimer()
    const delay = getRetryDelay()
    retryCount++
    retryTimer = window.setTimeout(() => {
      retryTimer = null
      if (isEnabled && !document.hidden) connect()
    }, delay)
  }

  const detachAndClose = (socket: WebSocket) => {
    socket.onclose = null
    socket.onerror = null
    socket.onmessage = null
    socket.onopen = null
    if (socket.readyState === WebSocket.OPEN) {
      socket.close(1000, 'Normal closure')
    } else if (socket.readyState === WebSocket.CONNECTING) {
      // Avoid closing mid-handshake (emits browser console error and noisy proxy resets)
      socket.onopen = () => {
        socket.onopen = null
        socket.close(1000, 'Normal closure')
      }
    }
  }

  const cleanup = () => {
    clearRetryTimer()
    clearSilenceTimer()
    if (ws) {
      const socket = ws
      ws = null
      detachAndClose(socket)
    }
  }

  const armSilenceWatchdog = (socket: WebSocket) => {
    clearSilenceTimer()
    if (silenceTimeoutMs <= 0 || document.hidden) return
    silenceTimer = window.setTimeout(() => {
      silenceTimer = null
      if (ws !== socket) return
      ws = null
      detachAndClose(socket)
      options?.onClose?.()
      scheduleReconnect()
    }, silenceTimeoutMs)
  }

  const connect = () => {
    if (!isEnabled || document.hidden || !currentUrl) return
    if (ws && ws.readyState === WebSocket.CONNECTING) return

    cleanup()

    try {
      const socket = new WebSocket(currentUrl)
      ws = socket

      socket.onopen = () => {
        if (ws !== socket) return
        armSilenceWatchdog(socket)
      }

      socket.onmessage = (event) => {
        if (ws !== socket) return
        armSilenceWatchdog(socket)
        try {
          const data = JSON.parse(event.data) as T
          retryCount = 0
          onMessage(data)
        } catch {
          // ignore parse errors
        }
      }

      socket.onclose = () => {
        if (ws !== socket) return
        clearSilenceTimer()
        ws = null
        options?.onClose?.()
        scheduleReconnect()
      }

      socket.onerror = () => {
        // onclose handles reconnection
      }
    } catch {
      scheduleReconnect()
    }
  }

  const targetUrlMemo = createMemo(() => getUrl())
  const activeMemo = createMemo(() => getEnabled())

  createEffect(
    () => ({ targetUrl: targetUrlMemo(), active: activeMemo() }),
    ({ targetUrl, active }) => {
      currentUrl = targetUrl
      isEnabled = active

      if (active) {
        retryCount = 0
        connect()
      } else {
        cleanup()
      }

      const handleVisibilityChange = () => {
        if (document.hidden) {
          clearRetryTimer()
          clearSilenceTimer()
        } else if (isEnabled) {
          if (!ws) {
            retryCount = 0
            connect()
          } else if (ws.readyState === WebSocket.OPEN) {
            armSilenceWatchdog(ws)
          }
        }
      }

      document.addEventListener('visibilitychange', handleVisibilityChange)
      return () => {
        document.removeEventListener('visibilitychange', handleVisibilityChange)
        cleanup()
      }
    },
  )

  const close = () => {
    isEnabled = false
    cleanup()
  }

  return { close }
}
