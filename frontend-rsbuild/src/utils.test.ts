import { describe, expect, it } from '@rstest/core'
import {
  formatBytes,
  formatDelay,
  formatSpeed,
  formatSubscriptionError,
  formatUptime,
  getDelayTone,
  maskSubscription,
  validateHysteria2Obfs,
  validateNodeTag,
  validatePassword,
  validatePort,
  validateServer,
  validateSubscriptionUrl,
  validateTransport,
  validateUuid,
  validateVlessFlow,
  buildTransportPayload,
} from './utils'

describe('formatters', () => {
  it('formats uptime and throughput values', () => {
    expect(formatUptime(0)).toBe('--')
    expect(formatUptime(65)).toBe('1m 5s')
    expect(formatSpeed(1536)).toBe('1.5 KB/s')
    expect(formatBytes(1048576)).toBe('1.0 MB')
    expect(formatDelay(-1)).toBe('超时')
    expect(getDelayTone(undefined)).toBe('neutral')
    expect(getDelayTone(-1)).toBe('timeout')
    expect(getDelayTone(96)).toBe('fast')
    expect(getDelayTone(210)).toBe('medium')
    expect(getDelayTone(480)).toBe('slow')
  })

  it('masks subscription display text', () => {
    expect(maskSubscription('https://example.com/path/to/token123456')).toBe('example.com...en123456')
  })

  it('redacts raw subscription URLs and redundant reqwest suffixes from error messages', () => {
    const raw = 'Subscription server returned HTTP error for https://api.linkcube.dev/sub?target=clash&token=secret-123: HTTP status client error (403 Forbidden) for url (https://api.linkcube.dev/sub?target=clash&token=secret-123)'
    expect(formatSubscriptionError(raw)).toBe(
      'Subscription server returned HTTP error for api.linkcube.dev/sub: HTTP status client error (403 Forbidden)',
    )
    expect(
      formatSubscriptionError('Subscription server returned HTTP error: HTTP status client error (403 Forbidden)'),
    ).toBe('Subscription server returned HTTP error: HTTP status client error (403 Forbidden)')
  })
})

describe('validation', () => {
  it('accepts valid subscription URLs and node fields', () => {
    expect(validateSubscriptionUrl('https://example.com/sub?token=abc')).toBeNull()
    expect(validateNodeTag('香港节点 01')).toBeNull()
    expect(validateServer('node.example.com')).toBeNull()
    expect(validatePort(443)).toBeNull()
    expect(validatePassword('password123')).toBeNull()
    expect(validateUuid('123e4567-e89b-12d3-a456-426614174000')).toBeNull()
    expect(validateTransport('ws', '/path', 'example.com', '')).toBeNull()
    expect(validateVlessFlow('xtls-rprx-vision')).toBeNull()
    expect(validateHysteria2Obfs('salamander', 'obfs-secret')).toBeNull()
  })

  it('rejects invalid subscription URLs and node fields', () => {
    expect(validateSubscriptionUrl('ftp://example.com/sub')).toMatch(/HTTP/)
    expect(validateNodeTag('bad/tag')).toMatch(/只能包含/)
    expect(validateServer('localhost')).toMatch(/点号/)
    expect(validatePort(70000)).toMatch(/范围/)
    expect(validatePassword('short')).toMatch(/太短/)
    expect(validateUuid('not-a-uuid')).toMatch(/UUID/)
    expect(validateTransport('xhttp', '', '', '')).toMatch(/传输层/)
    expect(validateTransport('ws', 'path', '', '')).toMatch(/\//)
    expect(validateTransport('grpc', 'path', 'bad host', 'service')).toBeNull()
    expect(validateVlessFlow('bad-flow')).toMatch(/VLESS/)
    expect(validateHysteria2Obfs('', 'secret')).toMatch(/请先选择/)
  })
})

describe('payload helpers', () => {
  it('drops stale transport fields for the selected transport type', () => {
    expect(buildTransportPayload({
      transport_type: 'grpc',
      transport_path: 'path',
      transport_host: 'bad host',
      grpc_service_name: ' service ',
    })).toEqual({
      transport_type: 'grpc',
      grpc_service_name: 'service',
    })

    expect(buildTransportPayload({
      transport_type: 'tcp',
      transport_path: '/ws',
      transport_host: 'example.com',
      grpc_service_name: 'service',
    })).toEqual({
      transport_type: 'tcp',
    })
  })

  it('keeps path transport fields and drops gRPC service name', () => {
    expect(buildTransportPayload({
      transport_type: 'ws',
      transport_path: ' /ws ',
      transport_host: ' cdn.example.com ',
      grpc_service_name: 'service',
    })).toEqual({
      transport_type: 'ws',
      transport_path: '/ws',
      transport_host: 'cdn.example.com',
    })
  })
})
