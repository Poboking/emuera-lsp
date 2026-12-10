//! erbcc-lang —— Emuera ERB 语言前端的最小 vendored 子集。
//!
//! 来源：`eratw-android/tools/erbcc-rs`（同账号公开仓 `eratw-android-port`）。
//! 本 crate 只含语言服务需要的两个模块，逐字复制自上游，不做语义改动：
//! - [`lexer`]：`ErbLexer` / `CharStream` / `Token` / `LexError`（口径 = Emuera 默认）
//! - [`tables`]：`BuiltinTable` / `OpcodeTable`（TSV 数据随仓嵌入）
//!
//! 同步口径：上游 erbcc-rs 改了 lexer.rs / tables.rs / tests/data/*.tsv 时，
//! 把对应文件重新复制过来并跑 emuera-lsp 全套测试；不要在 vendored 副本里单独改语义。
//!
//! 为什么 vendor 而不是发布到 crates.io：上游 erbcc-rs 是构建期工具、尚未独立发布，
//! 且这套词表与 eraTW 4.981 语义基线绑定；vendoring 让本仓 clone 即可编译、零外部私有依赖。

pub mod lexer;
pub mod tables;
