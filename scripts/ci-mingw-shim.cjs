// CI shim: workflow 把 GNU linker 写死为 C:\msys64\mingw64\bin\x86_64-w64-mingw32-gcc.exe，
// 但新版 windows-latest 镜像的 MSYS2 只剩 base（无 mingw64 gcc），gcc 在 C:\mingw64\bin。
// 环境变量优先级高于 cargo config，仓内配置覆盖不了，故在 CI 的 npm ci 阶段
// （早于 Cargo test）建 junction 把旧路径指向现存 mingw，并补 llvm-ar。
// 仅 CI + Windows 执行；本地开发 no-op。workflow 改对路径后可删本文件与 postinstall。
const fs = require("fs");
const path = require("path");

// RC.EXE 风格参数 -> windres 参数翻译器（见下方资源编译注释）。
// 入参形如: /fo <out.lib> /I <out_dir> [/D <macro>] [/I <dir>] <file>.rc
// 转发为: windres --input <file>.rc --output <out.lib> --output-format=coff
//         --target pe-x86-64 -c 65001 --include-dir <dir>... -D <macro>...
const RC_WRAPPER_C = String.raw`
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <ctype.h>

static char *xstrdup(const char *s) {
    size_t n = strlen(s) + 1;
    char *p = (char *)malloc(n);
    if (p) memcpy(p, s, n);
    return p;
}

/* 把 arg 以 Windows 命令行规则加引号追加到 buf（动态扩容） */
static void append_quoted(char **buf, size_t *len, size_t *cap, const char *arg) {
    size_t need = *len + strlen(arg) * 2 + 4;
    if (need > *cap) {
        *cap = need * 2;
        *buf = (char *)realloc(*buf, *cap);
    }
    char *w = *buf + *len;
    if (*len) *w++ = ' ';
    *w++ = '"';
    int backslashes = 0;
    for (const char *r = arg; *r; r++) {
        if (*r == '\\') { backslashes++; continue; }
        if (*r == '"') {
            for (int i = 0; i < backslashes * 2 + 1; i++) *w++ = '\\';
            *w++ = '"';
        } else {
            for (int i = 0; i < backslashes; i++) *w++ = '\\';
            *w++ = *r;
        }
        backslashes = 0;
    }
    for (int i = 0; i < backslashes * 2; i++) *w++ = '\\';
    *w++ = '"';
    *w = '\0';
    *len = (size_t)(w - *buf);
}

int main(int argc, char **argv) {
    const char *out = NULL;
    const char *resource = NULL;
    const char *includes[64]; int ninc = 0;
    const char *defines[64]; int ndef = 0;
    for (int i = 1; i < argc; i++) {
        const char *a = argv[i];
        if ((a[0] == '/' || a[0] == '-') && a[1]) {
            char c = (char)tolower((unsigned char)a[1]);
            if (c == 'f' && tolower((unsigned char)a[2]) == 'o') {
                out = a[3] ? a + 3 : (i + 1 < argc ? argv[++i] : NULL);
            } else if (c == 'i') {
                const char *v = a[2] ? a + 2 : (i + 1 < argc ? argv[++i] : NULL);
                if (v && ninc < 64) includes[ninc++] = v;
            } else if (c == 'd') {
                const char *v = a[2] ? a + 2 : (i + 1 < argc ? argv[++i] : NULL);
                if (v && ndef < 64) defines[ndef++] = v;
            } else if (c == 'c') {
                if (!a[2] && i + 1 < argc) i++; /* /c <codepage>，windres 侧固定 65001 */
            }
            /* 其余 RC.EXE 开关（/nologo /v /x /r 等）忽略 */
        } else {
            resource = a;
        }
    }
    if (!out || !resource) {
        fprintf(stderr, "rc-wrapper: missing /fo output or resource file\n");
        return 2;
    }
    /* windres 与本 wrapper 同目录（shim 把两者都放 mingw bin） */
    char exe[MAX_PATH];
    DWORD n = GetModuleFileNameA(NULL, exe, MAX_PATH);
    char windres[MAX_PATH];
    if (n > 0 && n < MAX_PATH) {
        char *slash = strrchr(exe, '\\');
        if (slash) *slash = '\0';
        snprintf(windres, MAX_PATH, "%s\\windres.exe", exe);
    } else {
        snprintf(windres, MAX_PATH, "windres.exe");
    }
    if (GetFileAttributesA(windres) == INVALID_FILE_ATTRIBUTES)
        snprintf(windres, MAX_PATH, "C:\\mingw64\\bin\\windres.exe");

    char *cmd = NULL; size_t len = 0, cap = 0;
    append_quoted(&cmd, &len, &cap, windres);
    append_quoted(&cmd, &len, &cap, "--input");
    append_quoted(&cmd, &len, &cap, resource);
    append_quoted(&cmd, &len, &cap, "--output");
    append_quoted(&cmd, &len, &cap, out);
    append_quoted(&cmd, &len, &cap, "--output-format=coff");
    append_quoted(&cmd, &len, &cap, "--target");
    append_quoted(&cmd, &len, &cap, "pe-x86-64");
    append_quoted(&cmd, &len, &cap, "-c");
    append_quoted(&cmd, &len, &cap, "65001");
    for (int i = 0; i < ninc; i++) {
        append_quoted(&cmd, &len, &cap, "--include-dir");
        append_quoted(&cmd, &len, &cap, includes[i]);
    }
    for (int i = 0; i < ndef; i++) {
        char *d = (char *)malloc(strlen(defines[i]) + 3);
        sprintf(d, "-D%s", defines[i]);
        append_quoted(&cmd, &len, &cap, d);
        free(d);
    }
    STARTUPINFOA si; PROCESS_INFORMATION pi;
    ZeroMemory(&si, sizeof(si)); si.cb = sizeof(si);
    ZeroMemory(&pi, sizeof(pi));
    if (!CreateProcessA(NULL, cmd, NULL, NULL, FALSE, 0, NULL, NULL, &si, &pi)) {
        fprintf(stderr, "rc-wrapper: CreateProcess %s failed: %lu\n", windres, GetLastError());
        return 3;
    }
    WaitForSingleObject(pi.hProcess, INFINITE);
    DWORD code = 1;
    GetExitCodeProcess(pi.hProcess, &code);
    CloseHandle(pi.hProcess);
    CloseHandle(pi.hThread);
    return (int)code;
}
`;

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
  // 资源编译（embed-resource 3.0.12 源码核对，CI#102/#103 两轮教训）：
  // build script 按 host 工具链编译，CI host 是 MSVC，故走 windows_msvc.rs：
  // 先读 RC_$TARGET / RC 环境变量，没有则找 Windows SDK 的 rc.exe，
  // 一律以 RC.EXE 风格参数（/fo <out> /I <dir> /D <macro> <file>.rc）调用。
  // 它不会按 gnu 规则找 windres（带前缀名只在非 Windows host 找，
  // Windows+gnu host 找 PATH 里的无前缀 windres，本配置都不是）。
  // 故：RC 直接指 windres 会被 /fo 参数打爆（CI#103 Usage panic）；
  // 不设 RC 则回退 SDK rc.exe 生成 MSVC 格式 .lib，GNU ld 不识别（CI#102）。
  // 解法：现编一个参数翻译 wrapper 当 RC，把 /fo//I//D 翻成 windres 的
  // --input/--output/--output-format=coff/--include-dir/-D，生成 GNU COFF。
  const binDir = path.join(linkDir, "bin");
  const windres = path.join(binDir, "windres.exe");
  const prefixedWindres = path.join(binDir, "x86_64-w64-mingw32-windres.exe");
  if (fs.existsSync(windres) && !fs.existsSync(prefixedWindres)) {
    fs.copyFileSync(windres, prefixedWindres);
    console.log("[ci-mingw-shim] 补 x86_64-w64-mingw32-windres.exe");
  }
  const wrapper = path.join(binDir, "rc-wrapper.exe");
  if (fs.existsSync(windres) && !fs.existsSync(wrapper)) {
    const src = path.join(require("os").tmpdir(), "rc-wrapper.c");
    fs.writeFileSync(src, RC_WRAPPER_C);
    require("child_process").execFileSync(
      path.join(binDir, "gcc.exe"),
      ["-O2", "-o", wrapper, src],
      { stdio: "inherit" }
    );
    console.log("[ci-mingw-shim] 编译 rc-wrapper.exe");
  }
  if (process.env.GITHUB_ENV && fs.existsSync(wrapper)) {
    fs.appendFileSync(
      process.env.GITHUB_ENV,
      `RC_X86_64_PC_WINDOWS_GNU=${wrapper}\nRC=${wrapper}\n`
    );
    console.log("[ci-mingw-shim] GITHUB_ENV RC ->", wrapper);
  }
  console.log("[ci-mingw-shim] linker exists:", fs.existsSync(gcc), "ar exists:", fs.existsSync(ar), "windres exists:", fs.existsSync(prefixedWindres), "rc-wrapper exists:", fs.existsSync(wrapper));
} catch (e) {
  // shim 失败不挡 npm ci，CI 后续步骤会如实报错
  console.log("[ci-mingw-shim] 失败（不阻断）:", e.message);
}
