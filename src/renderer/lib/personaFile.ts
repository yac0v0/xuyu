// 结构化人设文件导入（docx/md/txt）：复用移动端 persona-file.ts 的切段/同义词/
// docx 本地解压逻辑，落点适配桌面字段（name/persona/traits/catchphrase）。
// 纯本地解析、零 Token；无标题纯文本整段作 persona（兼容旧整段替换行为）。

export const PERSONA_FILE_MAX_BYTES = 2 * 1024 * 1024

export function personaFileSizeError(size: number): string | null {
  if (!Number.isFinite(size) || size <= PERSONA_FILE_MAX_BYTES) return null
  const mb = (size / 1024 / 1024).toFixed(1).replace(/\.0$/, '')
  return `人设文件过大（${mb}MB，上限 2MB），已取消读取`
}

export function decodePersonaFile(buf: ArrayBuffer | Uint8Array): { text: string; encoding: 'utf-8' | 'gbk' } {
  const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf)
  try {
    return { text: new TextDecoder('utf-8', { fatal: true }).decode(bytes).replace(/^\uFEFF/, ''), encoding: 'utf-8' }
  } catch {
    return { text: new TextDecoder('gbk').decode(bytes).replace(/^\uFEFF/, ''), encoding: 'gbk' }
  }
}

export function isDocxFile(filename: string, buf: ArrayBuffer | Uint8Array): boolean {
  const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf)
  return /\.docx$/i.test(filename) || (bytes[0] === 0x50 && bytes[1] === 0x4b)
}

/** docx 本地解 zip 取 word/document.xml（移动端同实现，零依赖）。 */
export async function extractDocxText(buf: ArrayBuffer | Uint8Array): Promise<string> {
  const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf)
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  let eocd = -1
  for (let i = bytes.length - 22; i >= 0; i--) {
    if (view.getUint32(i, true) === 0x06054b50) { eocd = i; break }
  }
  if (eocd < 0) throw new Error('不是有效的 docx 文件')
  const count = view.getUint16(eocd + 10, true)
  let off = view.getUint32(eocd + 16, true)
  const dec = new TextDecoder()
  for (let n = 0; n < count; n++) {
    if (view.getUint32(off, true) !== 0x02014b50) break
    const method = view.getUint16(off + 10, true)
    const compSize = view.getUint32(off + 20, true)
    const nameLen = view.getUint16(off + 28, true)
    const extraLen = view.getUint16(off + 30, true)
    const commentLen = view.getUint16(off + 32, true)
    const localOff = view.getUint32(off + 42, true)
    const name = dec.decode(bytes.subarray(off + 46, off + 46 + nameLen))
    if (name === 'word/document.xml') {
      const lNameLen = view.getUint16(localOff + 26, true)
      const lExtraLen = view.getUint16(localOff + 28, true)
      const start = localOff + 30 + lNameLen + lExtraLen
      const comp = bytes.subarray(start, start + compSize)
      let xmlBytes: Uint8Array
      if (method === 0) xmlBytes = comp
      else if (method === 8) {
        const stream = new Response(comp as BodyInit).body!.pipeThrough(new DecompressionStream('deflate-raw'))
        xmlBytes = new Uint8Array(await new Response(stream).arrayBuffer())
      } else throw new Error(`docx 压缩方式不支持（${method}）`)
      return dec.decode(xmlBytes)
        .replace(/<w:tab[^>]*\/>/g, '\t')
        .replace(/<\/w:p>/g, '\n')
        .replace(/<[^>]+>/g, '')
        .replace(/&lt;/g, '<').replace(/&gt;/g, '>')
        .replace(/&quot;/g, '"').replace(/&apos;/g, "'")
        .replace(/&amp;/g, '&')
        .replace(/\n{3,}/g, '\n\n').trim()
    }
    off += 46 + nameLen + extraLen + commentLen
  }
  throw new Error('docx 里没有正文（word/document.xml）')
}

export interface PersonaFileResult {
  name: string
  persona: string
  traits: string[]
  catchphrase: string
  warnings: string[]
  structured: boolean
}

type FieldKey = 'name' | 'traits' | 'catchphrase' | 'personality' | 'background' | 'speaking' | 'relation' | 'bottomLine' | 'greeting' | 'examples' | 'lorebook' | 'extra'

const SYNONYMS: Record<string, FieldKey> = {
  名字: 'name', 网名: 'name', 姓名: 'name', 昵称: 'name', 名称: 'name', name: 'name',
  标签: 'traits', 性格标签: 'traits',
  口头禅: 'catchphrase',
  性格: 'personality', 人设: 'personality', 设定: 'personality', 性格特点: 'personality', 人物性格: 'personality', 人物设定: 'personality',
  背景: 'background', 经历: 'background', 世界观: 'background', 背景故事: 'background', 人物背景: 'background', 身世: 'background',
  说话方式: 'speaking', 语气: 'speaking', 口癖: 'speaking', 说话风格: 'speaking', 语言风格: 'speaking',
  关系: 'relation', 与我的关系: 'relation', 关系定位: 'relation',
  底线: 'bottomLine', 禁忌: 'bottomLine', 雷区: 'bottomLine', 底线与禁忌: 'bottomLine',
  开场白: 'greeting', 第一句话: 'greeting', 开场: 'greeting', 第一句: 'greeting',
  示例对话: 'examples', 对话示例: 'examples', 对话样例: 'examples', 示例: 'examples',
  世界书: 'lorebook', 世界书条目: 'lorebook',
  // 桌面无对应字段的移动端字段：并入背景不丢
  备注: 'extra', 签名: 'extra', 性别: 'extra', 年龄: 'extra', 生日: 'extra', 地区: 'extra', 分组: 'extra', 作息: 'extra'
}

const SECTION_LABEL: Partial<Record<FieldKey, string>> = {
  personality: '性格', background: '背景', speaking: '说话方式', relation: '关系',
  bottomLine: '底线', greeting: '开场白', examples: '示例对话', lorebook: '世界书'
}

function normalizeLabel(raw: string): string {
  return raw.replace(/[\s*_`#]/g, '').replace(/[:：]$/, '')
}

export function parsePersonaFile(text: string, filename: string): PersonaFileResult {
  const warnings: string[] = []
  const body = text.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n')
  const fileName = (filename.split(/[\\/]/).pop() ?? '').replace(/\.(md|markdown|txt|docx)$/i, '').trim()
  if (!body.trim()) {
    return { name: fileName, persona: '', traits: [], catchphrase: '', warnings: ['文件内容为空，只取了文件名作名字。'], structured: false }
  }
  const sections: Array<{ key: FieldKey | 'unknown'; title: string; lines: string[] }> = []
  const preamble: string[] = []
  let current: (typeof sections)[number] | null = null
  let sawHeader = false
  let nameFromTitle = ''
  const push = (key: FieldKey | 'unknown', title: string, inline: string) => {
    current = { key, title, lines: inline ? [inline] : [] }
    sections.push(current)
    sawHeader = true
  }
  for (const rawLine of body.split('\n')) {
    const line = rawLine.trim()
    const probe = line.replace(/^[-*+]\s+/, '').replace(/^>\s?/, '')
    const md = probe.match(/^(#{1,6})\s+(.+)$/)
    if (md) {
      const heading = md[2].trim()
      const colonAt = heading.search(/[:：]/)
      const headKey = colonAt > 0 ? SYNONYMS[normalizeLabel(heading.slice(0, colonAt))] : undefined
      if (headKey) push(headKey, heading, heading.slice(colonAt + 1).trim())
      else {
        const key = SYNONYMS[normalizeLabel(heading)]
        if (key) push(key, heading, '')
        else if (md[1].length === 1 && !nameFromTitle && !sections.length) { nameFromTitle = heading.replace(/[*_`]/g, '').trim(); current = null; sawHeader = true }
        else push('unknown', heading, '')
      }
      continue
    }
    const bracket = probe.match(/^【([^】]{1,20})】\s*[:：]?\s*(.*)$/)
    if (bracket) {
      const key = SYNONYMS[normalizeLabel(bracket[1])]
      push(key ?? 'unknown', bracket[1].trim(), bracket[2].trim())
      continue
    }
    const colon = probe.match(/^([^\s：:，,。；;、]{1,12})\s*[:：]\s?(.*)$/)
    if (colon) {
      const key = SYNONYMS[normalizeLabel(colon[1])]
      if (key) { push(key, colon[1], colon[2].trim()); continue }
    }
    const cur = current as (typeof sections)[number] | null
    if (cur) cur.lines.push(rawLine)
    else preamble.push(rawLine)
  }
  if (!sawHeader) {
    return { name: '', persona: body.trim(), traits: [], catchphrase: '', warnings, structured: false }
  }
  // 只有一级标题+正文（无结构化字段）：整段保留原文作 persona，只额外取名字，
  // 兼容旧版 .md 整段替换行为，不把标题吞掉。
  if (!sections.length) {
    return { name: '', persona: body.trim(), traits: [], catchphrase: '', warnings, structured: false }
  }
  let name = ''
  let traits: string[] = []
  let catchphrase = ''
  const parts: string[] = []
  const extra: string[] = []
  const pre = preamble.join('\n').trim()
  if (pre) extra.push(pre)
  for (const sec of sections) {
    const content = sec.lines.join('\n').trim()
    if (!content && sec.key !== 'unknown') continue
    if (sec.key === 'name') { if (!name) name = content.split('\n')[0].trim(); continue }
    if (sec.key === 'traits') { traits = content.split(/[,，、;；/|\s]+/).map((s) => s.trim()).filter(Boolean); continue }
    if (sec.key === 'catchphrase') { catchphrase = content.split('\n')[0].trim(); continue }
    if (sec.key === 'unknown' || sec.key === 'extra') {
      extra.push(sec.title ? `${sec.title}：${content}` : content)
      if (sec.key === 'unknown') warnings.push(`未识别段落「${sec.title}」已并入背景。`)
      continue
    }
    parts.push(`【${SECTION_LABEL[sec.key] ?? sec.title}】\n${content}`)
  }
  if (extra.length) parts.push(`【背景】\n${extra.join('\n')}`)
  return {
    name: name || nameFromTitle,
    persona: parts.join('\n\n'),
    traits, catchphrase, warnings, structured: true
  }
}
