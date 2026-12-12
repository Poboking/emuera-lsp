//! LSP 能力实现 —— 每个能力一个模块，全部是**纯函数**：`(上下文, 位置) → 协议类型`。
//!
//! 纪律：能力层不重新分析源码、不自己算位置。它只消费 [`Crate::analyze::FileAnalysis`]
//! 与 [`crate::lang::index::SymbolIndex`]，位置换算走 [`crate::text`]。这样加一个能力不会
//! 让「同一个判据」出现第二份实现。

pub mod actions;
pub mod completion;
pub mod hover;
pub mod nav;
pub mod semantic;

use crate::lang::index::SymbolIndex;
use crate::lang::lex::FileAnalysis;
use crate::lang::LangHost;
use crate::doc::Document;

/// 一次请求的只读上下文。
pub struct Ctx<'a> {
    pub host: &'a LangHost,
    pub index: &'a SymbolIndex,
    pub doc: &'a Document,
    pub analysis: &'a FileAnalysis,
}

impl<'a> Ctx<'a> {
    pub fn new(
        host: &'a LangHost,
        index: &'a SymbolIndex,
        doc: &'a Document,
        analysis: &'a FileAnalysis,
    ) -> Self {
        Self { host, index, doc, analysis }
    }

    /// 光标处的行文本与行内字节偏移。
    pub fn line_and_byte(&self, line: u32, character: u32) -> Option<(&'a str, usize)> {
        let text = self.doc.line(line)?;
        // SAFETY 级的借用问题：`doc.line` 借的是 `&'a Document`，这里再取一次即可。
        let byte = crate::text::utf16_to_byte(text, character) as usize;
        Some((text, byte))
    }

    /// 光标所在的词（大小写原样）。
    pub fn word_at(&self, line: u32, character: u32) -> Option<String> {
        let text = self.doc.line(line)?;
        crate::text::word_at(text, character).map(|s| s.to_string())
    }

    /// 光标处词的前一个 token（处理 `@NAME` / `FAMILY:KEYWORD` / `#DIM` 之类前缀语境）。
    pub fn token_before(&self, line: u32, character: u32) -> Option<String> {
        let text = self.doc.line(line)?;
        let (s, _) = crate::text::word_span(text, character)?;
        let head = &text[..s];
        let trimmed = head.trim_end();
        if trimmed.is_empty() {
            return None;
        }
        let last = trimmed.chars().next_back()?;
        Some(last.to_string())
    }
}
