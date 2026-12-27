// CI shim: workflow 把 GNU linker 写死为 C:\msys64\mingw64\bin\x86_64-w64-mingw32-gcc.exe，
// 但新版 windows-latest 镜像的 MSYS2 只剩 base（无 mingw64 gcc），gcc 在 C:\mingw64\bin。
// 环境变量优先级高于 cargo config，仓内配置覆盖不了，故在 CI 的 npm ci 阶段
// （早于 Cargo test）建 junction 把旧路径指向现存 mingw，并补 llvm-ar。
// 仅 CI + Windows 执行；本地开发 no-op。workflow 改对路径后可删本文件与 postinstall。
const fs = require("fs");
const path = require("path");

if (!process.env.CI || process.platform !== "win32") process.exit(0);

const linkDir = "C:\\msys64\\mingw64";
const mingwDir = "C:\\mingw64";
const gcc = path.join(linkDir, "bin", "x86_64-w64-mingw32-gcc.exe");

try {
  if (!fs.existsSync(gcc)) {
    if (!fs.existsSync(path.join(mingwDir, "bin", "gcc.exe"))) {
      console.log("[ci-mingw-shim] C:\\mingw64\\bin\\gcc.exe 不存在，跳过");
      process.exit(0);
    }
    fs.mkdirSync("C:\\msys64", { recursive: true });
    if (fs.existsSync(linkDir)) fs.rmSync(linkDir, { recursive: true, force: true });
    fs.symlinkSync(mingwDir, linkDir, "junction");
    console.log("[ci-mingw-shim] junction C:\\msys64\\mingw64 -> C:\\mingw64");
  }
  const ar = path.join(linkDir, "bin", "llvm-ar.exe");
  if (!fs.existsSync(ar)) {
    const llvmAr = "C:\\Program Files\\LLVM\\bin\\llvm-ar.exe";
    if (fs.existsSync(llvmAr)) {
      fs.copyFileSync(llvmAr, ar);
      console.log("[ci-mingw-shim] 补 llvm-ar.exe");
    }
  }
  console.log("[ci-mingw-shim] linker exists:", fs.existsSync(gcc), "ar exists:", fs.existsSync(ar));
} catch (e) {
  // shim 失败不挡 npm ci，CI 后续步骤会如实报错
  console.log("[ci-mingw-shim] 失败（不阻断）:", e.message);
}
