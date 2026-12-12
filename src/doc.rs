//! 文档状态 —— 客户端推来的文本与版本。
//!
//! 同步方式：`TextDocumentSyncKind::INCREMENTAL`（增量）。上一版用 FULL，等于每次按键把整篇
//! 文档重新发一遍；在 2 万行的口上文件上这是纯带宽与分配浪费。
//!
//! 行索引重建策略：单行内编辑（新增文本里没有 `\n`、被替换区间里也没有 `\n`）走快速路径，
//! 只把其后各行起点整体平移；跨行编辑才重建索引。

use lsp_types::{TextDocumentContentChangeEvent, Url};
use rustc_hash::FxHashMap;

use crate::text::LineIndex;

/// 一个打开中的文档。
#[derive(Clone, Debug)]
pub struct Document {
    pub uri: Url,
    pub version: i32,
    pub language_id: String,
    pub text: String,
    pub index: LineIndex,
}

impl Document {
    pub fn new(uri: Url, version: i32, language_id: String, text: String) -> Self {
        let index = LineIndex::new(&text);
        Self { uri, version, language_id, text, index }
    }

    pub fn line(&self, line: u32) -> Option<&str> {
        self.index.line_text(&self.text, line)
    }

    pub fn line_count(&self) -> u32 {
        self.index.line_count()
    }

    /// 应用一批变更（FULL 与 INCREMENTAL 都接受：无 range 的变更按全文替换处理）。
    pub fn apply(&mut self, version: i32, changes: &[TextDocumentContentChangeEvent]) {
        for ch in changes {
            match ch.range {
                None => {
                    self.text = ch.text.clone();
                    self.index = LineIndex::new(&self.text);
                }
                Some(range) => self.apply_one(range, &ch.text),
            }
        }
        self.version = version;
    }

    fn apply_one(&mut self, range: lsp_types::Range, new_text: &str) {
        let Some(start) = self.index.offset(&self.text, range.start) else { return };
        let Some(end) = self.index.offset(&self.text, range.end) else { return };
        let (start, end) = if end < start { (end, start) } else { (start, end) };
        let removed = self.text[start as usize..end as usize].to_string();

        // 快速路径：不涉及换行 ⇒ 行数不变，只需平移后续行起点。
        if !removed.contains('\n') && !new_text.contains('\n') {
            let delta = new_text.len() as i64 - removed.len() as i64;
            let line = self.index.line_of(start);
            self.text.replace_range(start as usize..end as usize, new_text);
            if delta != 0 {
                self.index.shift_from(line + 1, delta);
            }
            return;
        }

        self.text.replace_range(start as usize..end as usize, new_text);
        self.index = LineIndex::new(&self.text);
    }
}

/// 打开文档表。主循环独占（没有跨线程共享）。
#[derive(Default)]
pub struct DocStore {
    docs: FxHashMap<Url, Document>,
}

impl DocStore {
    pub fn open(&mut self, doc: Document) {
        self.docs.insert(doc.uri.clone(), doc);
    }

    pub fn get(&self, uri: &Url) -> Option<&Document> {
        self.docs.get(uri)
    }

    pub fn get_mut(&mut self, uri: &Url) -> Option<&mut Document> {
        self.docs.get_mut(uri)
    }

    pub fn close(&mut self, uri: &Url) -> Option<Document> {
        self.docs.remove(uri)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Document> {
        self.docs.values()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Position;

    fn change(line0: u32, c0: u32, line1: u32, c1: u32, text: &str) -> TextDocumentContentChangeEvent {
        TextDocumentContentChangeEvent {
            range: Some(lsp_types::Range {
                start: Position { line: line0, character: c0 },
                end: Position { line: line1, character: c1 },
            }),
            range_length: None,
            text: text.to_string(),
        }
    }

    #[test]
    fn incremental_single_line_edit_keeps_line_index_consistent() {
        let mut d = Document::new(
            Url::parse("file:///a.erb").unwrap(),
            1,
            "erb".into(),
            "aaa\nbbb\nccc\n".to_string(),
        );
        d.apply(2, &[change(1, 1, 1, 2, "XY")]);
        assert_eq!(d.text, "aaa\nbXYb\nccc\n");
        assert_eq!(d.line(1), Some("bXYb"));
        assert_eq!(d.line(2), Some("ccc"));
        // 末行以换行结尾 ⇒ LineIndex 保留末尾空行（LSP 视野里那行真实存在）
        assert_eq!(d.line_count(), 4);
    }

    #[test]
    fn incremental_multiline_edit_rebuilds_index() {
        let mut d = Document::new(
            Url::parse("file:///a.erb").unwrap(),
            1,
            "erb".into(),
            "one\ntwo\nthree".to_string(),
        );
        d.apply(2, &[change(0, 3, 1, 3, "\nNEW\n")]);
        assert_eq!(d.text, "one\nNEW\n\nthree");
        assert_eq!(d.line_count(), 4);
        assert_eq!(d.line(1), Some("NEW"));
    }

    #[test]
    fn full_sync_without_range_replaces_document() {
        let mut d = Document::new(Url::parse("file:///a.erb").unwrap(), 1, "erb".into(), "old".to_string());
        d.apply(
            2,
            &[TextDocumentContentChangeEvent { range: None, range_length: None, text: "brand\nnew".into() }],
        );
        assert_eq!(d.line(0), Some("brand"));
        assert_eq!(d.line(1), Some("new"));
    }

    #[test]
    fn shrinking_single_line_edit_keeps_offsets_monotonic() {
        let mut d = Document::new(
            Url::parse("file:///a.erb").unwrap(),
            1,
            "erb".into(),
            "aaaa\nbbbb\ncccc".to_string(),
        );
        d.apply(2, &[change(0, 0, 0, 4, "")]);
        assert_eq!(d.line(0), Some(""));
        assert_eq!(d.line(1), Some("bbbb"));
        assert_eq!(d.line(2), Some("cccc"));
    }
}
