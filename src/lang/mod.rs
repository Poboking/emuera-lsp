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
pub mod vars;
pub mod tables;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use erbcc_lang::lexer::{ErbLexer, LexerConfig};
use erbcc_lang::stmt::StmtParser;

pub use config::ProjectConfig;

/// 语义层的不可变快照：词表 + 项目配置。整个进程一份，`Arc` 共享给所有请求。
///
/// 换项目（`didChangeWorkspaceFolders` / 配置变更）时整体重建并热替换 —— 不做原地改，
/// 避免「读到一半配置变了」的撕裂。
pub struct LangHost {
    pub project: ProjectConfig,
    pub keywords: keywords::KeywordIndex,
    /// 项目上下文的代际：每次从磁盘重载（改 `_Rename.csv` / `*.erh` / `emuera.config`）就 +1。
    ///
    /// 它与 `SymbolIndex::epoch()` 一起构成**分析缓存与语义高亮的唯一合法性判据**：
    /// 旧实现拿「项目根路径长度」当哈希（`host_epoch`），既与内容无关、也永远不变，
    /// 于是配置改了、宏表改了，所有缓存照样命中。
    pub generation: u64,
}

impl LangHost {
    /// 无项目上下文（单文件打开、工作区没给根）：词表可用，配置取出厂值。
    pub fn without_project() -> Self {
        Self {
            project: ProjectConfig::empty(),
            keywords: keywords::KeywordIndex::empty(),
            generation: 0,
        }
    }

    /// 以游戏根装载项目上下文（首代）。
    pub fn with_project(root: &std::path::Path) -> Self {
        Self::with_project_at(root, 1)
    }

    /// 以游戏根装载项目上下文，并指定代际（重载时用 `旧代 + 1`）。
    pub fn with_project_at(root: &std::path::Path, generation: u64) -> Self {
        let project = ProjectConfig::load(root);
        let mut keywords = keywords::KeywordIndex::load(&root.join("CSV"));
        // ERD 用户变量关键字表（`#DIM` 数组的 `NAME@dim` 名表）：语料里确有 `.erd`，
        // 不装的话 `MY_TABLE:甲` 这类下标在补全里永远给不出来。
        keywords.load_erd(&root.join("ERB"), &root.join("CSV"));
        Self { project, keywords, generation }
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

    /// 改名表替换（`[[原名]]` → 值）。读行层语义，与 erbcc `meta_build::apply_rename` 同口径。
    pub fn apply_rename<'a>(&self, s: &'a str) -> Cow<'a, str> {
        let (text, spans) = self.rename_line(s);
        if spans.is_empty() {
            Cow::Borrowed(s)
        } else {
            Cow::Owned(text)
        }
    }

    /// 同上，但**带偏移映射**：返回 `(替换后的行, 每处替换的坐标)`。
    ///
    /// 为什么需要：`[[夢子]]` 换成 `88` 会改变行内长度，编译器给的错误列是**替换后**的列，
    /// 而编辑器里的列是**原文**的列 —— 直接拿替换后的列去标红，行内有 `[[…]]` 时列会偏左。
    /// 这里记下每处替换的坐标，[`map_col_to_original`] 就能把列映回原文。
    ///
    /// 实现与上游「逐键全量替换」等价但更快：改名表的键恒为 `[[名字]]` 全串，于是单趟扫描
    /// `[[` … `]]` 再按名字查表即可，O(行长) 而不是 O(行长 × 键数)（键数 2,056）。
    pub fn rename_line(&self, s: &str) -> (String, Vec<RenameSpan>) {
        if self.project.rename_map.is_empty() || !s.contains("[[") {
            return (s.to_string(), Vec::new());
        }
        let mut out = String::with_capacity(s.len());
        let mut spans: Vec<RenameSpan> = Vec::new();
        let bytes = s.as_bytes();
        let mut i = 0usize;
        while i < s.len() {
            if bytes[i] == b'[' && i + 1 < s.len() && bytes[i + 1] == b'[' {
                if let Some(close_rel) = s[i + 2..].find("]]") {
                    let inner = &s[i + 2..i + 2 + close_rel];
                    if let Some(v) = self.project.rename_map.get(inner) {
                        spans.push(RenameSpan {
                            new_pos: out.len(),
                            old_pos: i,
                            new_len: v.len(),
                            old_len: inner.len() + 4,
                        });
                        out.push_str(v);
                        i += inner.len() + 4;
                        continue;
                    }
                }
            }
            // 逐字符推进（保证 UTF-8 边界）
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        (out, spans)
    }

    /// 词法开关的一行说明（日志/状态栏用）。
    pub fn lexer_note(&self) -> &str {
        &self.project.note
    }
}

/// 进程级共享的语义快照。
pub type SharedHost = Arc<LangHost>;

/// 一处改名替换的坐标：`new_pos`/`old_pos` 是各自串里的字节起点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenameSpan {
    pub new_pos: usize,
    pub old_pos: usize,
    pub new_len: usize,
    pub old_len: usize,
}

/// 把「替换后」的字节列映回「原文」的字节列。
///
/// 落在某处替换内部的列（例如错误正好指向替换出来的数字）映到该替换的起点 —— 那是原文里
/// `[[名字]]` 的位置，用户一眼能对上。
pub fn map_col_to_original(spans: &[RenameSpan], new_col: usize) -> usize {
    let mut delta: isize = 0;
    for sp in spans {
        if new_col < sp.new_pos {
            break;
        }
        if new_col < sp.new_pos + sp.new_len {
            return sp.old_pos;
        }
        delta += sp.new_len as isize - sp.old_len as isize;
    }
    (new_col as isize - delta).max(0) as usize
}

/// 内建函数名是否是「已落地」能力（未落地的 placeholder 不进补全候选）。
pub fn is_placeholder(name: &str) -> bool {
    tables::builtins().get(name).map(|r| r.placeholder).unwrap_or(false)
}

/// 词法器的默认配置（供测试与无项目路径使用）。
pub fn factory_lexer_config() -> LexerConfig {
    LexerConfig::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host_with_rename(pairs: &[(&str, &str)]) -> LangHost {
        let mut project = ProjectConfig::empty();
        for (name, value) in pairs {
            project.rename.push((format!("[[{name}]]"), value.to_string()));
            project.rename_map.insert(name.to_string(), value.to_string());
        }
        LangHost { project, keywords: keywords::KeywordIndex::empty(), generation: 1 }
    }

    #[test]
    fn rename_line_records_spans_for_column_mapping() {
        let host = host_with_rename(&[("夢子", "88")]);
        let src = "CFLAG:[[夢子]] = 1";
        let (out, spans) = host.rename_line(src);
        assert_eq!(out, "CFLAG:88 = 1");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].old_pos, 6);
        assert_eq!(spans[0].old_len, "[[夢子]]".len());
        assert_eq!(spans[0].new_pos, 6);
        assert_eq!(spans[0].new_len, 2);
        // 替换之后的列必须映回原文（`[[夢子]]` 10 字节换成 `88` 2 字节 ⇒ 差 8）
        assert_eq!(map_col_to_original(&spans, 10), 18);
        // 落在替换内部的列映到替换起点
        assert_eq!(map_col_to_original(&spans, 7), 6);
    }

    #[test]
    fn rename_line_without_matches_is_identity() {
        let host = host_with_rename(&[("夢子", "88")]);
        let (out, spans) = host.rename_line("PRINT 1");
        assert_eq!(out, "PRINT 1");
        assert!(spans.is_empty());
        assert!(matches!(host.apply_rename("PRINT 1"), Cow::Borrowed(_)));
    }

    #[test]
    fn rename_map_is_keyed_by_inner_name() {
        let host = host_with_rename(&[("夢子", "88"), ("神綺", "89")]);
        let (out, spans) = host.rename_line("CFLAG:[[神綺]] = CFLAG:[[夢子]]");
        assert_eq!(out, "CFLAG:89 = CFLAG:88");
        assert_eq!(spans.len(), 2);
    }
}