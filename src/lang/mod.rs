//! 语义层：一切「ERB 是什么意思」的判断都来自这里，且全部转手自 `erbcc-rs`（同源编译器）。
//!
//! | 子模块 | 职责 | 权威 |
//! |---|---|---|
//! | [`tables`] | 词表（内建函数 / 指令别名 / 语句码 / 变量族） | erbcc-rs 的 `tests/data/*.tsv`，编译期嵌入 |
//! | [`project`] | 项目上下文（`emuera.config` / ERH 宏表 / 改名表） | erbcc-rs 的 `config` + `scan` |
//! | [`keywords`] | CSV 关键字表的**可枚举投影**（补全用；与 `KeywordTables::fold` 逐条对拍） | erbcc-rs 的 `keywords` |
//! | [`lex`] | 单文件分析：逻辑行 → 词法 → 语句解析 → 诊断/符号 | erbcc-rs 的 `logical` + `stmt` |
//! | [`index`] | 项目级符号索引（跨文件定义/引用/工作区符号） | 本 crate |

pub mod config;
pub mod index;
pub mod keywords;
pub mod lex;
pub mod tables;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use erbcc_rs::lexer::{ErbLexer, LexerConfig};
use erbcc_rs::stmt::StmtParser;

pub use config::ProjectConfig;

/// 语义层的不可变快照：词表 + 项目配置。整个进程一份，`Arc` 共享给所有请求。
///
/// 换项目（`didChangeWorkspaceFolders` / 配置变更）时整体重建并热替换 —— 不做原地改，
/// 避免「读到一半配置变了」的撕裂。
pub struct LangHost {
    pub project: ProjectConfig,
    pub keywords: keywords::KeywordIndex,
}

impl LangHost {
    /// 无项目上下文（单文件打开、工作区没给根）：词表可用，配置取出厂值。
    pub fn without_project() -> Self {
        Self { project: ProjectConfig::empty(), keywords: keywords::KeywordIndex::empty() }
    }

    /// 以游戏根装载项目上下文。
    pub fn with_project(root: &std::path::Path) -> Self {
        let project = ProjectConfig::load(root);
        let keywords = keywords::KeywordIndex::load(&root.join("CSV"));
        Self { project, keywords }
    }

    /// 词法器（配置含 `emuera.config` 开关与 ERH 宏表）。
    pub fn lexer(&self) -> ErbLexer {
        ErbLexer::new(self.project.lexer.clone())
    }

    /// 语句解析器。`user_methods` = 项目级 `#FUNCTION` 名集合（来自索引）。
    pub fn parser<'a>(&'a self, user_methods: &'a BTreeSet<String>) -> StmtParser<'a> {
        StmtParser::new(tables::functables())
            .with_user_methods(user_methods)
            .with_lexer_config(self.project.lexer.clone())
    }

    /// `[IF]` 预处理可用的宏名。
    pub fn macros(&self) -> &[String] {
        &self.project.macros
    }

    /// 改名表替换（`[[原名]]` → 值）。读行层语义，与 erbcc `meta_build::apply_rename` 同口径：
    /// 键按键长降序，逐键全量替换。
    pub fn apply_rename<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if self.project.rename.is_empty() || !s.contains("[[") {
            return Cow::Borrowed(s);
        }
        let mut cur = s.to_string();
        for (k, v) in &self.project.rename {
            if cur.contains(k.as_str()) {
                cur = cur.replace(k.as_str(), v);
            }
        }
        Cow::Owned(cur)
    }

    /// 词法开关的一行说明（日志/状态栏用）。
    pub fn lexer_note(&self) -> &str {
        &self.project.note
    }
}

/// 进程级共享的语义快照。
pub type SharedHost = Arc<LangHost>;

/// 语义层版本：词表与项目配置的整体代数。索引/缓存拿它判失效。
pub fn host_epoch(host: &LangHost) -> u64 {
    // 项目根路径 + 改名表长度 + 宏数量足够区分「同一进程内换了项目/改了配置」。
    let root = host.project.root.as_ref().map(|p| p.to_string_lossy().len()).unwrap_or(0) as u64;
    root * 1_000_003 + host.project.rename.len() as u64 * 31 + host.project.macros.len() as u64
}

/// 内建函数名是否是「已落地」能力（未落地的 placeholder 不进补全候选）。
pub fn is_placeholder(name: &str) -> bool {
    tables::builtins().get(name).map(|r| r.placeholder).unwrap_or(false)
}

/// 词法器的默认配置（供测试与无项目路径使用）。
pub fn factory_lexer_config() -> LexerConfig {
    LexerConfig::default()
}
