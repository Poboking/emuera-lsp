//! **Emuera ERB 语言前端** —— 词法器、逻辑行读取器、语句解析器、词表。
//!
//! 本 crate 是 `erbcc-rs`（eraTW 安卓移植仓的 Rust 编译器）**语言前端闭包**的独立副本，
//! 由 `sync.py` 从上游逐字节抽取（`upstream.lock` 记录上游 git rev 与逐文件 sha256）。
//!
//! ## 为什么要独立成 crate
//!
//! 语言服务（`emuera-lsp`）需要的是「编译器怎么理解 ERB」这一半：诊断判据必须与编译器同源，
//! 否则就会退化成「像不像 ERB」的启发式（上一版正是这么错的：逐物理行 `flag::NONE` 词法，
//! 在真实语料上 90% 误报）。但上游 `erbcc-rs` 是 60+ 模块的构建期工具（容器编码、增量编译、
//! 四件套对拍、JVM 腿……），path 依赖它等于要求使用者同机 checkout 兄弟仓 —— 实测新 clone 编不过。
//!
//! 抽取后的边界：
//!
//! | 在本 crate 里 | 不在本 crate 里（留在上游） |
//! |---|---|
//! | [`lexer`] 词法器 / [`logical`] 逻辑行与预处理 / [`stmt`] 语句解析 | 容器编码（`container`）、IR（`ir`） |
//! | [`tables`] 内建函数与指令表 / [`keywords`] CSV 关键字折叠 | 增量编译与新鲜度（`incremental`/`freshness`） |
//! | [`config`] `emuera.config` 开关与 ERH 宏表 / [`scan`] `_Rename.csv` | 表达式到指令的降级（`family`/`args`） |
//! | [`types`] 错误类型 / [`java_unicode_upper`] 大小写归一 | 构建编排（`pipeline`）、对拍器与 CLI |
//!
//! ## 唯一非上游文件
//!
//! [`corpus_cache`] 是 IO shim：上游那份依赖 `pipeline`（整套构建编排，只为一处并行映射），
//! 对语言前端是纯负担。shim 保持上游的**控制流与语义**（命中缓存才走快路径，未命中就老老实实
//! 走 `std::fs`），只是不缓存 —— 语言服务自己有一份文档缓存，不需要第二层。见该文件 KDoc。
//!
//! ## 同步口径
//!
//! 上游改了 `lexer.rs` / `logical.rs` / `stmt.rs` / 词表 TSV 时：
//!
//! ```bash
//! python crates/erbcc-lang/sync.py --upstream <...>/tools/erbcc-rs   # 重新抽取
//! python crates/erbcc-lang/sync.py --upstream ... --check           # 只报漂移
//! cargo test -p erbcc-lang                                          # 前端自测
//! ```
//!
//! `sync.py` 带**闭包自检**：上游若新增了闭包外耦合（例如 `stmt` 开始引用 `ir`），脚本当场报错
//! 退出，不会静默少拷文件。这条闸是本 crate 与「裸 vendoring」的区别 —— 副本会不会漂，机器说了算。

pub mod config;
pub mod corpus_cache;
pub mod embedded;
pub mod java_unicode_upper;
pub mod keywords;
pub mod lexer;
pub mod logical;
pub mod scan;
pub mod stmt;
pub mod tables;
pub mod types;

/// 本副本对应的上游 crate 名（诊断/日志里标明「谁的口径」）。
pub const UPSTREAM_CRATE: &str = "erbcc-rs";
