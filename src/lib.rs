//! `emuera-lsp` —— Emuera ERB 语言服务器。
//!
//! 三层结构，单一职责：
//! - [`lang`]：语义层。词法 / 逻辑行 / 语句解析 / 词表全部来自 `erbcc-rs`（同源编译器），
//!   本 crate 只做「面向编辑器的投影」：位置换算、符号索引、诊断。
//! - [`doc`] + [`analyze`]：文档状态与按文件分析缓存（版本号驱动，可增量失效）。
//! - [`features`] + [`server`]：LSP 能力实现与主循环（去抖、后台索引、请求取消）。
//!
//! 设计红线：
//! 1. **位置一律 UTF-16 code unit**（LSP 规范），换算只走 [`text`]，别处不许自己算列。
//! 2. **不手抄词表、不复刻判据**：诊断 = 编译器的 `StmtParser` 结论，不是「像不像」的启发式。
//! 3. **一个语义只落一处**：编辑器可见的每一类信息（诊断/补全/悬停/跳转/高亮）都能追到
//!    [`analyze::FileAnalysis`] 或 [`lang::index`] 的单一产出点，不在能力实现里各算一遍。

pub mod analyze;
pub mod doc;
pub mod filecache;
pub mod features;
pub mod lang;
pub mod server;
pub mod text;

/// 服务名与版本（`initialize` 回给客户端）。
pub const SERVER_NAME: &str = "emuera-lsp";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
