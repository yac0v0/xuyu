// src/renderer/lib/appLog.ts
// 全局详细日志（与移动端同规格）：中央日志器，环形缓冲 + 批量落盘本地文件
// （Rust log:append → app_data/logs/app.log，2MB 轮转），设置页一键导出。
// 每条：时间 / 级别 / 模块 / 事件 / 详情。详情只记量级与元数据（字数、
// token 估算、计数、id），不记聊天/人设/记忆全文。
//
// 密钥打码双重：写入环形缓冲前先打码（本文件 redactSecrets），落盘与导出时
// Rust 再用 store::export_scan 的同一套形态打码一遍（redact_text）。
// 形态与 Rust export_scan::PATTERNS 对齐：sk- / Bearer / Authorization /
// 标注赋值（api_key=…、密码是…）/ 已知服务商令牌 / JWT / URL 凭据与参数令牌，
// 另加对象键名打码（apiKey/password/token/secret/authorization…）与 dpapi: 密文。

export type LogLevel = 'debug' | 'info' | 'warn' | 'error'

export interface LogEntry {
  ts: string
  level: LogLevel
  module: string
  event: string
  detail: string
}

export const LOG_RING_MAX = 2000
const DETAIL_MAX = 2000
const FLUSH_DELAY_MS = 800

const SECRET_KEY = /api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|secret|password|passwd|pwd|token|authorization|credential/i

// 与 Rust export_scan::PATTERNS 同形态（不含本机路径：日志导出本就要给用户
// 自己看数据位置，路径不是密钥；密钥形态一个不少）。
const SECRET_PATTERNS: RegExp[] = [
  /-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|$)/g,
  /\bsk-(?:proj-|ant-|live-)?[A-Za-z0-9_-]{8,}/g,
  /\b(?:sk|rk)_live_[A-Za-z0-9]{8,}|\bwhsec_[A-Za-z0-9]{8,}|\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{8,}|\bgithub_pat_[A-Za-z0-9_]{8,}|\bAKIA[0-9A-Z]{16}\b|\bAIza[A-Za-z0-9_-]{10,}|\bxox[baprs]-[A-Za-z0-9-]{8,}|\bglpat-[A-Za-z0-9_-]{8,}|\bhf_[A-Za-z0-9]{10,}|\bnpm_[A-Za-z0-9]{10,}|\bGOCSPX-[A-Za-z0-9_-]{8,}|\bya29\.[A-Za-z0-9_-]{8,}/g,
  /\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}/g,
  /\bbearer[:\s]+[A-Za-z0-9._~+/=-]{8,}/gi,
  /\bauthorization\s*[:=：]\s*(?:basic\s+)?[A-Za-z0-9._~+/=-]{8,}/gi,
  /\b(?:api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|secret[_-]?key|password|passwd|pwd|token|secret)\s*\\?["']?\s*[:=：]\s*\\?["']?[A-Za-z0-9._~+/=-]{4,}/gi,
  /(?:密钥|密码|口令|令牌)\s*(?:是|为)?\s*[:：=]\s*\\?["']?[A-Za-z0-9._~+/=-]{4,}/g,
  /[a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^\s/@:]+:[^\s/@]{4,}@[^\s/"'<>]+/g,
  /[?&#](?:api[_-]?key|access[_-]?token|auth[_-]?token|token|secret|password|pwd|auth|key)=[A-Za-z0-9._~+/=-]{8,}/gi,
  /\bdpapi:[A-Za-z0-9+/=_-]{8,}/g
]

/** 文本打码：命中密钥形态整段换成 ***（保留标签前缀便于定位，如 api_key=***）。 */
export function redactText(text: string): string {
  let out = text
  for (const pattern of SECRET_PATTERNS) {
    out = out.replace(pattern, (matched) => {
      const sep = matched.search(/[:=：]/)
      // 标注赋值只露标签：api_key=*** / Authorization: ***
      if (sep > 0 && sep <= 24 && /key|token|secret|password|passwd|pwd|authorization|密钥|密码|口令|令牌/i.test(matched.slice(0, sep))) {
        return `${matched.slice(0, sep + 1)}***`
      }
      if (/^bearer/i.test(matched)) return 'Bearer ***'
      return '***'
    })
  }
  return out
}

function redactValue(value: unknown, depth: number): unknown {
  if (typeof value === 'string') return redactText(value)
  if (value === null || typeof value !== 'object' || depth > 4) return value
  if (Array.isArray(value)) return value.slice(0, 50).map((item) => redactValue(item, depth + 1))
  const out: Record<string, unknown> = {}
  for (const [key, item] of Object.entries(value as Record<string, unknown>)) {
    out[key] = SECRET_KEY.test(key) && item !== undefined && item !== '' && item !== null
      ? '***'
      : redactValue(item, depth + 1)
  }
  return out
}

/** 任意详情 → 已打码字符串（对象按敏感键名整值打码，字符串按形态打码）。 */
export function redactSecrets(value: unknown): string {
  if (value === undefined || value === null) return ''
  let text: string
  if (value instanceof Error) text = `${value.name}: ${value.message}`
  else if (typeof value === 'string') text = value
  else {
    try {
      text = JSON.stringify(redactValue(value, 0)) ?? String(value)
    } catch {
      text = String(value)
    }
  }
  text = redactText(text)
  return text.length > DETAIL_MAX ? `${text.slice(0, DETAIL_MAX)}…(截断)` : text
}

const ring: LogEntry[] = []
let pending: string[] = []
let flushTimer: ReturnType<typeof setTimeout> | null = null
let flushing = false
let initialized = false

export function formatLogLine(entry: LogEntry): string {
  return `[${entry.ts}] [${entry.level.toUpperCase()}] [${entry.module}] ${entry.event}${entry.detail ? ` ${entry.detail}` : ''}`
}

async function flushPending(): Promise<void> {
  if (flushing || pending.length === 0) return
  const invoke = typeof window !== 'undefined' ? window.electronAPI?.invoke : undefined
  if (!invoke) return // 无 Tauri 桥（测试/纯浏览器）：只留环形缓冲，导出走内存
  flushing = true
  const lines = pending
  pending = []
  try {
    await invoke('log:append', { lines })
  } catch {
    // 落盘失败不递归记日志、不阻塞业务；把行放回队首等下次，超限丢最旧。
    pending = [...lines, ...pending].slice(-LOG_RING_MAX)
  } finally {
    flushing = false
  }
}

function scheduleFlush(): void {
  if (flushTimer) return
  flushTimer = setTimeout(() => {
    flushTimer = null
    void flushPending()
  }, FLUSH_DELAY_MS)
}

/** 记一条日志：先打码再进环形缓冲，并排队批量落盘。绝不抛错。 */
export function logEvent(level: LogLevel, module: string, event: string, detail?: unknown): LogEntry {
  const entry: LogEntry = {
    ts: new Date().toISOString(),
    level,
    module: redactText(String(module)).slice(0, 40),
    event: redactText(String(event)).slice(0, 120),
    detail: redactSecrets(detail)
  }
  ring.push(entry)
  if (ring.length > LOG_RING_MAX) ring.splice(0, ring.length - LOG_RING_MAX)
  pending.push(formatLogLine(entry))
  if (pending.length > LOG_RING_MAX) pending.splice(0, pending.length - LOG_RING_MAX)
  scheduleFlush()
  return entry
}

export const appLog = {
  debug: (module: string, event: string, detail?: unknown): LogEntry => logEvent('debug', module, event, detail),
  info: (module: string, event: string, detail?: unknown): LogEntry => logEvent('info', module, event, detail),
  warn: (module: string, event: string, detail?: unknown): LogEntry => logEvent('warn', module, event, detail),
  error: (module: string, event: string, detail?: unknown): LogEntry => logEvent('error', module, event, detail)
}

export function getLogEntries(): LogEntry[] {
  return [...ring]
}

/** 组装导出文本（内存口径）：头部 + 全部条目，整体再打码一遍（双重）。 */
export function buildLogExport(header: Record<string, unknown> = {}): string {
  const head = [
    '絮语 Xuyu 诊断日志',
    `导出时间: ${new Date().toISOString()}`,
    ...Object.entries(header).map(([key, value]) => `${key}: ${redactSecrets(value)}`),
    '说明: 日志不含聊天/人设/记忆全文，密钥已打码。',
    '---'
  ]
  return redactText([...head, ...ring.map(formatLogLine)].join('\n'))
}

/**
 * 导出日志文件：先把缓冲落盘，再由 Rust 读本地日志文件（含历史轮转段）
 * 再次打码后弹保存框。无 Tauri 桥时退回浏览器下载内存文本。
 */
export async function exportLogs(header: Record<string, unknown> = {}): Promise<{ path?: string }> {
  logEvent('info', 'log', 'export-requested', { entries: ring.length })
  await flushPending()
  const invoke = typeof window !== 'undefined' ? window.electronAPI?.invoke : undefined
  if (invoke) {
    const result = (await invoke('log:export', {
      header: Object.entries(header).map(([k, v]) => `${k}: ${redactSecrets(v)}`).join('\n')
    })) as { path?: string } | null
    return { path: result?.path }
  }
  const blob = new Blob([buildLogExport(header)], { type: 'text/plain;charset=utf-8' })
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = `xuyu-log-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, '-')}.log`
  anchor.click()
  URL.revokeObjectURL(url)
  return {}
}

/** 启动埋点 + 全局未捕获错误入日志（只装一次）。 */
export function initAppLog(detail?: unknown): void {
  if (initialized) return
  initialized = true
  logEvent('info', 'app', 'startup', detail)
  if (typeof window !== 'undefined') {
    window.addEventListener('error', (event) => {
      logEvent('error', 'app', 'window-error', { message: event.message, source: event.filename, line: event.lineno })
    })
    window.addEventListener('unhandledrejection', (event) => {
      logEvent('error', 'app', 'unhandled-rejection', event.reason instanceof Error ? event.reason : String(event.reason))
    })
    window.addEventListener('beforeunload', () => {
      void flushPending()
    })
  }
}

/** 测试专用：清缓冲与待落盘队列。 */
export function __resetAppLogForTest(): void {
  ring.length = 0
  pending = []
  initialized = false
  if (flushTimer) {
    clearTimeout(flushTimer)
    flushTimer = null
  }
}
