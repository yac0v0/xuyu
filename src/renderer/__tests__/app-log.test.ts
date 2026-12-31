// 全局详细日志：中央日志器 / 打码 / 导出（假 key 注入验证绝无明文）。
import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  __resetAppLogForTest,
  appLog,
  buildLogExport,
  exportLogs,
  getLogEntries,
  logEvent,
  redactSecrets,
  redactText,
  LOG_RING_MAX
} from '../lib/appLog'

const FAKE_KEY = 'sk-fakefakefakefake1234'

beforeEach(() => {
  __resetAppLogForTest()
  vi.restoreAllMocks()
})

describe('appLog 打码', () => {
  it('假 key 各种形态都不留明文', () => {
    const samples = [
      `key 是 ${FAKE_KEY} 别外传`,
      `Authorization: Bearer ${FAKE_KEY}`,
      `api_key=${FAKE_KEY}`,
      `{"apiKey":"${FAKE_KEY}"}`,
      '密码：hunter2hunter2',
      'https://api.example.com/v1?api_key=abcdefgh12345678',
      'dpapi:QUJDREVGR0hJSktMTU5PUFFSU1Q='
    ]
    for (const sample of samples) {
      const out = redactText(sample)
      expect(out).not.toContain(FAKE_KEY)
      expect(out).not.toContain('hunter2hunter2')
      expect(out).not.toContain('abcdefgh12345678')
      expect(out).not.toContain('QUJDREVGR0hJSktMTU5PUFFSU1Q')
    }
    expect(redactText(`api_key=${FAKE_KEY}`)).toBe('api_key=***')
  })

  it('对象按敏感键名整值打码，普通字段保留', () => {
    const out = redactSecrets({
      provider: 'deepseek',
      model: 'deepseek-chat',
      apiKey: FAKE_KEY,
      nested: { accessToken: FAKE_KEY, count: 3 },
      note: `上游报错带了 ${FAKE_KEY}`
    })
    expect(out).not.toContain(FAKE_KEY)
    expect(out).toContain('deepseek-chat')
    expect(out).toContain('"count":3')
    expect(out).toContain('"apiKey":"***"')
  })
})

describe('appLog 环形缓冲与导出', () => {
  it('导出含各模块事件且无明文假 key', () => {
    appLog.info('app', 'startup', { version: '2.2.18' })
    appLog.info('import', 'backup-imported', { written: 3 })
    appLog.info('chat', 'assemble-persona', { personaEstTokens: 120, packs: [{ id: 'p1', rulesEstTokens: 30 }] })
    appLog.info('usage', 'token-usage', { promptTokens: 100, completionTokens: 20, totalTokens: 120 })
    appLog.error('network', 'chat-send-failed', { error: `401 api_key=${FAKE_KEY}` })
    appLog.info('plugin', 'installed-file', { id: 'p1', type: 'prompt' })
    appLog.info('memory', 'injected', { coreAnchors: 2, relevant: 1 })

    const text = buildLogExport({ '版本': '2.2.18' })
    for (const module of ['[APP]', '[IMPORT]', '[CHAT]', '[USAGE]', '[NETWORK]', '[PLUGIN]', '[MEMORY]']) {
      // 级别与模块同行：[时间] [INFO] [module]
      expect(text.toLowerCase()).toContain(module.toLowerCase())
    }
    expect(text).toContain('assemble-persona')
    expect(text).toContain('token-usage')
    expect(text).not.toContain(FAKE_KEY)
    // 每条都有时间/级别/模块/事件
    const entry = getLogEntries()[0]
    expect(entry.ts).toMatch(/^\d{4}-\d{2}-\d{2}T/)
    expect(entry.level).toBe('info')
    expect(entry.module).toBe('app')
    expect(entry.event).toBe('startup')
  })

  it('环形缓冲封顶，旧条目被挤掉', () => {
    for (let i = 0; i < LOG_RING_MAX + 5; i += 1) logEvent('debug', 'test', `e${i}`)
    const entries = getLogEntries()
    expect(entries).toHaveLength(LOG_RING_MAX)
    expect(entries[0].event).toBe('e5')
    expect(entries[entries.length - 1].event).toBe(`e${LOG_RING_MAX + 4}`)
  })

  it('exportLogs 先落盘再走 log:export，送出的行已打码', async () => {
    const invoke = vi.fn(async (channel: string, _params?: unknown) => {
      if (channel === 'log:export') return { path: 'C:/tmp/絮语日志.log' }
      return { written: 1 }
    })
    ;(window as unknown as { electronAPI: unknown }).electronAPI = { invoke }
    appLog.error('network', 'chat-send-failed', { apiKey: FAKE_KEY, error: `Bearer ${FAKE_KEY}` })
    const result = await exportLogs({ '版本': '2.2.18' })
    expect(result.path).toContain('絮语日志.log')
    const channels = invoke.mock.calls.map((call) => call[0])
    expect(channels).toEqual(['log:append', 'log:export'])
    const appended = JSON.stringify(invoke.mock.calls[0][1])
    expect(appended).not.toContain(FAKE_KEY)
    expect(appended).toContain('[network]')
  })
})
