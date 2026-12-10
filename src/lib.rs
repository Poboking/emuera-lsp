//! emuera-lsp —— Emuera ERB 语言服务器（全 Rust）。
//!
//! 分层：
//! - [`analysis`]：纯判据，零 LSP 类型、零 IO，可独立单测；语义全部来自 vendored erbcc-lang。
//! - [`backend`]：LSP 协议翻译 + 文档表。
//!
//! 不手抄任何词表：内建函数 / opcode / 关键字都从 vendor/erbcc-lang 的表与词法器派生。
//! 上游来源与同步口径见 `vendor/erbcc-lang/src/lib.rs`。

pub mod analysis;
pub mod backend;
