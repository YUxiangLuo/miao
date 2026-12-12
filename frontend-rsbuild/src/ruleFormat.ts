// 自定义规则的字段/目标选项与展示格式化
// 与后端 src/validation.rs 的白名单保持一致
import type { RuleInfo } from './types/api'
import type { CategoryTone } from './utils'

export interface RuleFieldOption {
  value: string
  label: string
  placeholder: string
}

export const RULE_FIELD_OPTIONS: RuleFieldOption[] = [
  { value: 'domain_suffix', label: '域名后缀', placeholder: 'example.com' },
  { value: 'domain', label: '精确域名', placeholder: 'www.example.com' },
  { value: 'domain_keyword', label: '域名关键词', placeholder: 'google' },
  { value: 'ip_cidr', label: 'IP/CIDR', placeholder: '192.168.0.0/16' },
  { value: 'source_ip_cidr', label: '来源 IP/CIDR', placeholder: '192.168.1.0/24' },
  { value: 'port', label: '目标端口', placeholder: '443' },
  { value: 'port_range', label: '端口范围', placeholder: '1000:2000' },
  { value: 'protocol', label: '嗅探协议', placeholder: 'quic / tls / http…' },
  { value: 'process_name', label: '进程名', placeholder: 'curl' },
  { value: 'process_path', label: '进程路径', placeholder: '/usr/bin/curl' },
]

export function ruleFieldOptions(platform = 'linux'): RuleFieldOption[] {
  if (platform !== 'windows') return RULE_FIELD_OPTIONS
  return RULE_FIELD_OPTIONS.map((option) => {
    if (option.value === 'process_name') {
      return { ...option, placeholder: 'qbittorrent.exe' }
    }
    if (option.value === 'process_path') {
      return { ...option, placeholder: 'C:\\Program Files\\qBittorrent\\qbittorrent.exe' }
    }
    return option
  })
}

export interface RuleTargetOption {
  value: string
  label: string
}

export const RULE_TARGET_OPTIONS: RuleTargetOption[] = [
  { value: 'proxy', label: '代理' },
  { value: 'direct', label: '直连' },
  { value: 'reject', label: '拦截' },
]

// 嗅探协议选项,与后端 src/validation.rs 的 VALID_PROTOCOLS 保持一致
export const PROTOCOL_OPTIONS: RuleTargetOption[] = [
  { value: 'http', label: 'http' },
  { value: 'tls', label: 'tls' },
  { value: 'quic', label: 'quic' },
  { value: 'stun', label: 'stun' },
  { value: 'dns', label: 'dns' },
  { value: 'bittorrent', label: 'bittorrent' },
  { value: 'dtls', label: 'dtls' },
  { value: 'ssh', label: 'ssh' },
  { value: 'rdp', label: 'rdp' },
  { value: 'ntp', label: 'ntp' },
]

export function ruleFieldLabel(field: string): string {
  return RULE_FIELD_OPTIONS.find((option) => option.value === field)?.label || field
}

// 规则字段 chip 色调（.mono-tag 变体）：严格使用无状态冷色分类子集，
// 绝不借用红/琥珀/绿/主蓝状态通道
const RULE_FIELD_TONES: Record<string, CategoryTone> = {
  domain: 'indigo',
  domain_suffix: 'indigo',
  domain_keyword: 'indigo',
  ip_cidr: 'sky',
  source_ip_cidr: 'sky',
  process_name: 'violet',
  process_path: 'violet',
  package_name: 'violet',
  port: 'teal',
  port_range: 'teal',
  protocol: 'teal',
}

export function ruleFieldTone(field: string | undefined): CategoryTone {
  if (!field) return 'slate'
  if (RULE_FIELD_TONES[field]) return RULE_FIELD_TONES[field]
  if (field.includes('domain')) return 'indigo'
  if (field.includes('ip_cidr')) return 'sky'
  if (field.includes('process') || field.includes('package')) return 'violet'
  if (field.includes('port') || field === 'protocol') return 'teal'
  return 'slate'
}

export function ruleTargetLabel(target: string | null | undefined): string {
  return RULE_TARGET_OPTIONS.find((option) => option.value === target)?.label || target || '未知'
}

/** describeRule 的结构化分支 */
export interface StructuredRuleDescription {
  structured: true
  field: string
  fieldLabel: string
  value: string
  target: string | null
}

/** describeRule 的兜底分支：手写任意 JSON 规则 */
export interface RawRuleDescription {
  structured: false
  raw: string
}

export type RuleDescription = StructuredRuleDescription | RawRuleDescription

// 规范化后端返回的 RuleInfo;手写规则可能没有 target,调用方不得臆造
export function describeRule(info: RuleInfo | null | undefined): RuleDescription {
  if (info?.field && info?.value) {
    return {
      structured: true,
      field: info.field,
      fieldLabel: ruleFieldLabel(info.field),
      value: info.value,
      target: info.target || null,
    }
  }
  return { structured: false, raw: info?.raw || '' }
}
