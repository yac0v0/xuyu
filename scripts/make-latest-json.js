// 生成 Tauri updater 静态清单 latest.json。
//
// 用法一（CI artifact / 任意含 .sig 的目录）：
//   node scripts/make-latest-json.js <sig文件或含sig的目录> <版本> [基础URL] [输出路径]
//   例: node scripts/make-latest-json.js ./xuyu-windows-bundles 2.2.18
//       → 当前目录生成 latest.json，url 默认 https://xuyu.lxi.be/download/Xuyu-Setup-2.2.18.exe
//
// 用法二（旧调用兼容，release.bat / build-release.ps1）：
//   node scripts/make-latest-json.js <tauri.conf.json> <归档目录> <版本> [基础URL]
//       → 在归档目录生成 latest.json
//
// 没有 .sig 就直接报错退出，绝不生成无签名/假签名的清单——
// updater 开了 requireSignedVersion，假清单只会让所有客户端更新失败。
// 签名只能来自 CI（TAURI_SIGNING_PRIVATE_KEY 在 GitHub Secrets，
// artifact 名 xuyu-windows-bundles）或本机用同一把私钥 tauri build 产出的 .sig。

const fs = require('fs')
const path = require('path')

const args = process.argv.slice(2)
let sigTarget
let version
let baseUrl
let outPath

if (args[0] && args[0].endsWith('.json') && args[2]) {
  // 旧模式: <conf> <归档目录> <版本> [基础URL]
  sigTarget = args[1]
  version = args[2]
  baseUrl = args[3] || 'https://xuyu.lxi.be/download'
  outPath = path.join(args[1], 'latest.json')
} else {
  sigTarget = args[0]
  version = args[1]
  baseUrl = args[2] || 'https://xuyu.lxi.be/download'
  outPath = args[3] || path.join(process.cwd(), 'latest.json')
}
baseUrl = baseUrl.replace(/\/$/, '')

if (!sigTarget || !version) {
  console.error('用法: node scripts/make-latest-json.js <sig文件或含sig的目录> <版本> [基础URL] [输出路径]')
  process.exit(1)
}
if (!/^\d+\.\d+\.\d+$/.test(version)) {
  console.error(`版本号不合法: ${version}`)
  process.exit(1)
}
if (!baseUrl.startsWith('https://')) {
  console.error(`基础URL 必须是 https:// 开头: ${baseUrl}`)
  process.exit(1)
}

// 在目录里找对应版本的 .sig：兼容 CI artifact 的原始 bundle 名
// （絮语 Xuyu_<版本>_x64-setup.exe.sig）与归档改名（Xuyu-Setup-<版本>.exe.sig）。
function findSig(target) {
  if (!fs.existsSync(target)) {
    console.error(`找不到: ${target}`)
    process.exit(1)
  }
  if (fs.statSync(target).isFile()) return target
  const candidates = fs
    .readdirSync(target)
    .filter((name) => name.endsWith('.sig') && name.includes(version))
  if (candidates.length === 0) {
    console.error(
      `目录 ${target} 里没有版本 ${version} 的 .sig 文件。\n` +
        '签名来自 CI artifact（xuyu-windows-bundles）或本机 tauri build，' +
        '没有 .sig 不能生成 latest.json。'
    )
    process.exit(1)
  }
  if (candidates.length > 1) {
    console.error(`找到多个 ${version} 的 .sig，请指定具体文件: ${candidates.join(', ')}`)
    process.exit(1)
  }
  return path.join(target, candidates[0])
}

const sigPath = findSig(sigTarget)
const signature = fs.readFileSync(sigPath, 'utf8').trim()

// minisign 签名是 base64，解码后首行应为 untrusted comment: signature from tauri secret key，
// 且内嵌 version 必须与目标版本一致，防止拿旧版 sig 套新版本号。
const decoded = Buffer.from(signature, 'base64').toString('utf8')
if (!decoded.startsWith('untrusted comment: signature from tauri secret key')) {
  console.error(`${sigPath} 不是 Tauri updater 签名（minisign 格式校验失败），拒绝生成清单`)
  process.exit(1)
}
if (!decoded.includes(`version:${version}`)) {
  console.error(`签名内嵌版本与目标版本 ${version} 不符（签名文件: ${path.basename(sigPath)}），拒绝生成清单`)
  process.exit(1)
}

const latest = {
  version,
  notes: `絮语 Xuyu ${version} 更新`,
  pub_date: new Date().toISOString(),
  platforms: {
    'windows-x86_64': {
      signature,
      url: `${baseUrl}/Xuyu-Setup-${version}.exe`
    }
  }
}

fs.writeFileSync(outPath, JSON.stringify(latest, null, 2) + '\n', 'utf8')
console.log(`已生成 ${outPath}（version=${version}，sig=${path.basename(sigPath)}）`)
console.log(`下一步: 把 latest.json 与 Xuyu-Setup-${version}.exe 一起部署到 ${baseUrl} 对应目录，并同步仓库根 latest.json`)
