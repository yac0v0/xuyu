//! 记忆引擎已独立为絮记 Xuji（ya-chang/xuji，Apache-2.0），絮语是其
//! 第一个客户。此处仅再导出 xuji-core 的 memory 模块，保持
//! `xuyu_core::memory::*` 路径与既有调用方不变；引擎修复（第三方
//! 冒充锚点、口语形态抽取、地址截断等）随 xuji-core 版本升级进入。
//! 版本锁定见 Cargo.toml 的 xuji-core git 依赖 tag。

pub use xuji_core::memory::*;
