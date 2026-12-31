import { describe, expect, it } from 'vitest'
import { normalizeThinkingEffort, supportsThinkingEffort, THINKING_EFFORT_OPTIONS } from '../lib/thinkingEffort'
import { extractDocxText, parsePersonaFile } from '../lib/personaFile'

describe('thinkingEffort（桌面同步移动定版）', () => {
  it('四档默认关，非法归一关闭', () => {
    expect(THINKING_EFFORT_OPTIONS.map((o) => o.value)).toEqual(['none', 'low', 'high', 'max'])
    expect(normalizeThinkingEffort(undefined)).toBe('none')
    expect(normalizeThinkingEffort('bogus')).toBe('none')
    expect(normalizeThinkingEffort('max')).toBe('max')
  })
  it('仅 DeepSeek 系显示档位', () => {
    expect(supportsThinkingEffort('deepseek-chat')).toBe(true)
    expect(supportsThinkingEffort('gpt-4o')).toBe(false)
    expect(supportsThinkingEffort('')).toBe(false)
  })
})

describe('personaFile 结构化导入', () => {
  it('md 标题/字段行切段落到桌面字段', () => {
    const r = parsePersonaFile('# 小雨\n\n## 性格\n温柔慢热\n\n标签：治愈, 海边\n口头禅：嗯嗯~\n\n【背景】\n住在海边小镇。\n\n示例对话：\n{{user}}: 你好\n{{char}}: 你好呀', 'x.md')
    expect(r.structured).toBe(true)
    expect(r.name).toBe('小雨')
    expect(r.traits).toEqual(['治愈', '海边'])
    expect(r.catchphrase).toBe('嗯嗯~')
    expect(r.persona).toContain('【性格】\n温柔慢热')
    expect(r.persona).toContain('住在海边小镇')
    expect(r.persona).toContain('{{char}}: 你好呀')
  })
  it('无标题纯文本整段作 persona（兼容旧行为）', () => {
    const r = parsePersonaFile('你是一个温柔的人。', 'a.txt')
    expect(r.structured).toBe(false)
    expect(r.persona).toBe('你是一个温柔的人。')
  })
  it('docx 本地解压取正文再结构化', async () => {
    const xml = '<w:document><w:body><w:p><w:r><w:t>名字：小雪</w:t></w:r></w:p><w:p><w:r><w:t>性格：清冷</w:t></w:r></w:p></w:body></w:document>'
    const buf = makeStoredZip('word/document.xml', new TextEncoder().encode(xml))
    const text = await extractDocxText(buf)
    expect(text).toContain('名字：小雪')
    const r = parsePersonaFile(text, 'x.docx')
    expect(r.name).toBe('小雪')
    expect(r.persona).toContain('清冷')
  })
})

/** 最小 stored zip（method=0）构造，供 docx 解析实测。 */
function makeStoredZip(name: string, data: Uint8Array): Uint8Array {
  const nameBytes = new TextEncoder().encode(name)
  const local = new DataView(new ArrayBuffer(30))
  local.setUint32(0, 0x04034b50, true)
  local.setUint32(18, data.length, true)
  local.setUint32(22, data.length, true)
  local.setUint16(26, nameBytes.length, true)
  const centralOff = 30 + nameBytes.length + data.length
  const central = new DataView(new ArrayBuffer(46))
  central.setUint32(0, 0x02014b50, true)
  central.setUint32(20, data.length, true)
  central.setUint32(24, data.length, true)
  central.setUint16(28, nameBytes.length, true)
  const eocd = new DataView(new ArrayBuffer(22))
  eocd.setUint32(0, 0x06054b50, true)
  eocd.setUint16(10, 1, true)
  eocd.setUint32(12, 46 + nameBytes.length, true)
  eocd.setUint32(16, centralOff, true)
  const out = new Uint8Array(centralOff + 46 + nameBytes.length + 22)
  out.set(new Uint8Array(local.buffer), 0)
  out.set(nameBytes, 30)
  out.set(data, 30 + nameBytes.length)
  out.set(new Uint8Array(central.buffer), centralOff)
  out.set(nameBytes, centralOff + 46)
  out.set(new Uint8Array(eocd.buffer), centralOff + 46 + nameBytes.length)
  return out
}
