//! 位置与文本工具 —— 全仓唯一的位置换算入口。
//!
//! LSP 的 `Position.character` 是 **UTF-16 code unit**；Rust 的 `str` 是 UTF-8 字节。
//! 混用三种单位（UTF-16 / char / byte）是上一版最阴的一类 bug（定义跳转 range 越过标签 3 倍
//! 长度、emoji 行后面全体偏移），所以这里把换算收成一处，别处不许自己数列。
//!
//! 行索引 `LineIndex` 只存每行起始字节偏移：`Vec<u32>` 对 1 MB 文档是 4 KB 级内存，重建一次
//! 是全篇 `memchr` 扫（本机 ≈0.2 ms），比维护「按行哈希 + 补丁」的状态机更稳、更难写错。

use lsp_types::Position;
use memchr::memchr_iter;

/// 每行起始的字节偏移。`starts[0] == 0`，长度 = 行数（末行无 `\n` 也算一行）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineIndex {
    starts: Vec<u32>,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut starts = Vec::with_capacity(bytes.len() / 32 + 1);
        starts.push(0u32);
        for i in memchr_iter(b'\n', bytes) {
            starts.push(i as u32 + 1);
        }
        Self { starts }
    }

    /// 行数（至少 1：空文档算一行）。
    pub fn line_count(&self) -> u32 {
        self.starts.len() as u32
    }

    pub fn line_start(&self, line: u32) -> Option<u32> {
        self.starts.get(line as usize).copied()
    }

    /// 该行内容的结束偏移（不含 `\n`，含行尾 `\r`）。
    pub fn line_end(&self, text: &str, line: u32) -> Option<u32> {
        let start = self.line_start(line)?;
        let _ = start;
        Some(match self.starts.get(line as usize + 1) {
            Some(next) => next - 1,
            None => text.len() as u32,
        })
    }

    /// 行内容（剥掉行尾 `\r`）。
    pub fn line_text<'a>(&self, text: &'a str, line: u32) -> Option<&'a str> {
        let s = self.line_start(line)? as usize;
        let e = self.line_end(text, line)? as usize;
        let raw = text.get(s..e)?;
        Some(raw.strip_suffix('\r').unwrap_or(raw))
    }

    /// LSP 位置 → 文档字节偏移（列超出本行长度时 clamp 到行尾，符合客户端行为）。
    pub fn offset(&self, text: &str, pos: Position) -> Option<u32> {
        let start = self.line_start(pos.line)? as usize;
        let end = self.line_end(text, pos.line)? as usize;
        let line = text.get(start..end)?;
        Some(start as u32 + utf16_to_byte(line, pos.character))
    }

    /// 文档字节偏移 → LSP 位置。
    pub fn position(&self, text: &str, byte: u32) -> Position {
        let byte = byte.min(text.len() as u32);
        let line = self.line_of(byte);
        let start = self.line_start(line).unwrap_or(0) as usize;
        // 字节偏移可能落在多字节字符中间（逻辑行合并/外部调用）；先向下夹到字符边界，
        // 与 byte_to_utf16_col / clamp_boundary 同口径，不能靠 get().unwrap_or("") 静默归零。
        let end = clamp_boundary(text, byte as usize);
        let head = text.get(start..end).unwrap_or("");
        Position { line, character: utf16_len(head) }
    }

    /// 单行内编辑后平移后续行起点（快速路径，调用方保证行数不变）。
    ///
    /// `from_line` 之前的行起点不动；之后的整体 ± delta。delta 为负时不许把缓存的偏移压到
    /// 比「上一行起点」更小（clamp），避免极端编辑把索引搞成非单调。
    pub fn shift_from(&mut self, from_line: u32, delta: i64) {
        if delta == 0 {
            return;
        }
        let from = from_line as usize;
        if from >= self.starts.len() {
            return;
        }
        let floor = self.starts[from.saturating_sub(1)];
        for v in &mut self.starts[from..] {
            let next = (*v as i64 + delta).max(floor as i64);
            *v = next as u32;
        }
    }

    /// 字节偏移所在行（二分）。
    pub fn line_of(&self, byte: u32) -> u32 {
        match self.starts.binary_search(&byte) {
            Ok(i) => i as u32,
            Err(i) => i.saturating_sub(1) as u32,
        }
    }
}

/// 字符串的 UTF-16 长度（LSP 列宽）。
pub fn utf16_len(s: &str) -> u32 {
    if s.is_ascii() {
        return s.len() as u32;
    }
    s.chars().map(|c| c.len_utf16() as u32).sum()
}

/// 行内 UTF-16 列 → 行内字节偏移（clamp 到行尾）。
pub fn utf16_to_byte(line: &str, character: u32) -> u32 {
    if line.is_ascii() {
        return (character as usize).min(line.len()) as u32;
    }
    let mut units = 0u32;
    for (byte, ch) in line.char_indices() {
        if units >= character {
            return byte as u32;
        }
        units += ch.len_utf16() as u32;
    }
    line.len() as u32
}

/// 把任意字节偏移**夹到字符边界**（向下取整，越界取行尾）。
///
/// 为什么必须夹：定义/调用点的偏移量是在「逻辑行内容」上算的，而 LSP 要的是「物理行」里的列。
/// ERB 的 `{}` 连续块会把多行拼成一条逻辑行，偏移量因此可能落在物理首行之外、甚至落在某个
/// 多字节字符中间 —— 直接 `&line[..byte]` 会 panic（实测：code lens 在带全角缩进的语料文件上
/// 直接 panic，`end byte index 17 is not a char boundary`）。
pub fn clamp_boundary(line: &str, byte: usize) -> usize {
    if byte >= line.len() {
        return line.len();
    }
    let mut at = byte;
    while at > 0 && !line.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// 行内字节偏移 → 行内 UTF-16 列（偏移不合法时先夹到字符边界，绝不 panic）。
pub fn byte_to_utf16_col(line: &str, byte: u32) -> u32 {
    utf16_len(&line[..clamp_boundary(line, byte as usize)])
}

/// 字节偏移前一个字符的起点（`at == 0` 时 `None`）。
fn prev_char_start(line: &str, at: usize) -> Option<usize> {
    let at = at.min(line.len());
    if at == 0 {
        return None;
    }
    line[..at].char_indices().next_back().map(|(i, _)| i)
}

fn is_word_char(c: char) -> bool {
    !erbcc_lang::lexer::is_identifier_terminator(c)
}

/// 光标处标识符词的字节区间 `(start, end)`。
///
/// 词边界用 `erbcc` 的 `is_identifier_terminator`（唯一权威）：`CFLAG:夢子` 里 `CFLAG` 与
/// `夢子` 是两个词，`A_B1` 是一个词。光标落在词尾（`CALL FOO|`）、词首、或紧随终止符时都能取到
/// 同一个词 —— 真机编辑器的三种落点都出现过。
pub fn word_span(line: &str, character: u32) -> Option<(usize, usize)> {
    if line.is_empty() {
        return None;
    }
    let at = (utf16_to_byte(line, character) as usize).min(line.len());
    // 先试光标左边的字符（词尾光标最常见的落点），再试光标处。
    let mut seed = None;
    if let Some(p) = prev_char_start(line, at) {
        let c = line[p..].chars().next()?;
        if is_word_char(c) {
            seed = Some(p);
        }
    }
    if seed.is_none() && at < line.len() {
        let c = line[at..].chars().next()?;
        if is_word_char(c) {
            seed = Some(at);
        }
    }
    let seed = seed?;

    let mut start = seed;
    while let Some(p) = prev_char_start(line, start) {
        let c = line[p..].chars().next()?;
        if !is_word_char(c) {
            break;
        }
        start = p;
    }
    let mut end = seed;
    while end < line.len() {
        let c = line[end..].chars().next()?;
        if !is_word_char(c) {
            break;
        }
        end += c.len_utf8();
    }
    Some((start, end))
}

/// `(line, col)` 处的词（同一 `word_span`，取文本）。
pub fn word_at(line: &str, character: u32) -> Option<&str> {
    let (s, e) = word_span(line, character)?;
    line.get(s..e)
}

/// 同 [`word_at`]，但剥掉 `@` / `$` 前缀 —— 编辑器的词边界会把标签前缀带进词里，
/// 而实体名（函数名/跳转标签名）本身不含前缀。
pub fn word_at_bare(line: &str, character: u32) -> Option<&str> {
    let w = word_at(line, character)?;
    let bare = w.trim_start_matches(['@', '$']);
    (!bare.is_empty()).then_some(bare)
}

/// 行内字节区间 → LSP `Range`。
pub fn range_in_line(line_text: &str, line_no: u32, start: usize, end: usize) -> lsp_types::Range {
    let s = byte_to_utf16_col(line_text, start as u32);
    // 起点已夹过边界；终点若被夹到起点之前（同一多字节字符内部），就用起点，保证 range 非反序。
    let e = byte_to_utf16_col(line_text, end as u32).max(s);
    lsp_types::Range {
        start: Position { line: line_no, character: s },
        end: Position { line: line_no, character: e },
    }
}

/// 整段文本里字节偏移 → `Range`（跨行安全）。
pub fn range_at(index: &LineIndex, text: &str, start_byte: u32, end_byte: u32) -> lsp_types::Range {
    lsp_types::Range {
        start: index.position(text, start_byte),
        end: index.position(text, end_byte),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_index_basic() {
        let t = "abc\ndef\r\nghi";
        let idx = LineIndex::new(t);
        assert_eq!(idx.line_count(), 3);
        assert_eq!(idx.line_text(t, 0), Some("abc"));
        assert_eq!(idx.line_text(t, 1), Some("def"));
        assert_eq!(idx.line_text(t, 2), Some("ghi"));
    }

    #[test]
    fn trailing_newline_yields_empty_last_line() {
        let t = "a\n";
        let idx = LineIndex::new(t);
        assert_eq!(idx.line_count(), 2);
        assert_eq!(idx.line_text(t, 1), Some(""));
    }

    #[test]
    fn out_of_boundary_offsets_never_panic() {
        // 语料里这两类都很常见：全角缩进 + 逻辑行合并（`{}` 块）导致偏移量超出物理首行。
        let line = "　　　PRINTFORML 写点东西";
        for byte in 0..(line.len() + 4) {
            let col = byte_to_utf16_col(line, byte as u32);
            assert!(col <= utf16_len(line), "byte {byte} → {col}");
        }
        // 落在多字节字符内部：夹到字符起点，且 range 不外翻
        let inside = clamp_boundary(line, 15);
        assert!(line.is_char_boundary(inside));
        let r = range_in_line(line, 3, 17, 15);
        assert!(r.start.character <= r.end.character, "{r:?}");
        // 越界：夹到行尾
        assert_eq!(byte_to_utf16_col(line, 9999), utf16_len(line));
    }

    #[test]
    fn position_inside_multibyte_character_clamps_to_boundary() {
        let t = "a\u{3000}b";
        let idx = LineIndex::new(t);
        assert_eq!(idx.position(t, 0), Position { line: 0, character: 0 });
        assert_eq!(idx.position(t, 1), Position { line: 0, character: 1 });
        for b in 2..=3 {
            assert_eq!(
                idx.position(t, b),
                Position { line: 0, character: 1 },
                "字节偏移 {b} 落在全角空格中间，应向下夹到字符边界（列 1）而非静默归零"
            );
        }
        assert_eq!(idx.position(t, 4), Position { line: 0, character: 2 });
    }

    #[test]
    fn utf16_columns_count_surrogates_as_two() {
        let line = "PRINT \"\u{1F600}\"";
        let before = line.find('\u{1F600}').unwrap();
        assert_eq!(byte_to_utf16_col(line, before as u32), 7);
        let after = before + 4;
        assert_eq!(byte_to_utf16_col(line, after as u32), 9);
        assert_eq!(utf16_to_byte(line, 9), after as u32);
    }

    #[test]
    fn full_width_labels_keep_short_utf16_spans() {
        // 上一版的 bug：`@留琴动画样例` 的 length 用了字节长度（18）当 UTF-16 列。
        let label = "@留琴动画样例";
        assert_eq!(label.len(), 1 + 6 * 3);
        assert_eq!(utf16_len(label), 7);
        let (s, e) = word_span(label, 3).expect("word");
        assert_eq!(&label[s..e], "留琴动画样例");
    }

    #[test]
    fn word_span_at_line_end_takes_previous_word() {
        let line = "CALL FOO";
        let (s, e) = word_span(line, line.len() as u32).unwrap();
        assert_eq!(&line[s..e], "FOO");
    }

    #[test]
    fn word_span_on_terminator_takes_previous_word() {
        let line = "CALL FOO(1)";
        let (s, e) = word_span(line, 8).unwrap(); // 光标在 '(' 上
        assert_eq!(&line[s..e], "FOO");
    }

    #[test]
    fn word_span_word_start() {
        let line = "CALL FOO(1)";
        let (s, e) = word_span(line, 8).unwrap();
        assert_eq!(&line[s..e], "FOO");
    }

    #[test]
    fn offset_roundtrip_over_crlf() {
        let t = "ab\r\ncd";
        let idx = LineIndex::new(t);
        let p = Position { line: 1, character: 0 };
        let off = idx.offset(t, p).unwrap();
        assert_eq!(&t[off as usize..off as usize + 1], "c");
        assert_eq!(idx.position(t, off), p);
    }

    #[test]
    fn colon_separates_words() {
        let line = "CFLAG:夢子 = 1";
        let (s, e) = word_span(line, 0).unwrap();
        assert_eq!(&line[s..e], "CFLAG");
        let (s2, e2) = word_span(line, 7).unwrap();
        assert_eq!(&line[s2..e2], "夢子");
    }
}
