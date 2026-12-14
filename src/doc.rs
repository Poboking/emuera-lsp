//! 文档状态 —— 客户端推来的文本与版本。
//!
//! 同步方式：`TextDocumentSyncKind::INCREMENTAL`（增量）。
//!
//! 行索引重建策略：单行内编辑（新增文本里没有换行、被替换区间里也没有换行）走快速路径，
//! 只把其后各行起点整体平移；跨行编辑才重建索引。
//!
//! **文档表的键是归一键**（[crate::lang::index::canon]），`Document.uri` 保留客户端拼写：
//! 后者用于 `publishDiagnostics`（客户端按自己的 URI 字符串匹配），前者用于任何查表。
//! 两者混用的话，`file:///c%3A/…` 与 `file:///C:/…` 会被当成两个文档。

use lsp_types::{TextDocumentContentChangeEvent, Url};
use rustc_hash::{FxHashMap, FxHasher};
use std::hash::Hasher;

use crate::text::LineIndex;

/// 内容指纹。版本号只在同一个打开会话里单调；已关闭文件从磁盘读出的文档版本恒为 0，
/// 重新打开也可能复用版本号。缓存与 `resultId` 因此还要看内容本身。
pub fn content_fingerprint(text: &str) -> u64 {
    let mut h = FxHasher::default();
    h.write(text.as_bytes());
    h.finish()
}

/// 一个打开中的文档。
#[derive(Clone, Debug)]
pub struct Document {
    /// 客户端发来的原样 URI（回包用）。
    pub uri: Url,
    pub version: i32,
    pub language_id: String,
    pub text: String,
    pub index: LineIndex,
    /// 内容指纹（不看版本号、不看 URI 拼写）。
    pub fingerprint: u64,
}

/// 一批变更的应用结果（越界 range / 版本回退都要能看见，不再静默吞）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApplyStats {
    pub applied: usize,
    /// 位置越界（客户端与本文档不同步）被丢掉的变更数
    pub dropped: usize,
    /// 版本号没有前进（客户端重发/乱序）
    pub version_backwards: bool,
}

impl Document {
    pub fn new(uri: Url, version: i32, language_id: String, text: String) -> Self {
        let index = LineIndex::new(&text);
        let fingerprint = content_fingerprint(&text);
        Self { uri, version, language_id, text, index, fingerprint }
    }

    pub fn line(&self, line: u32) -> Option<&str> {
        self.index.line_text(&self.text, line)
    }

    pub fn line_count(&self) -> u32 {
        self.index.line_count()
    }

    /// 应用一批变更（FULL 与 INCREMENTAL 都接受：无 range 的变更按全文替换处理）。
    pub fn apply(&mut self, version: i32, changes: &[TextDocumentContentChangeEvent]) -> ApplyStats {
        let mut stats = ApplyStats { version_backwards: version <= self.version, ..Default::default() };
        for ch in changes {
            match ch.range {
                None => {
                    self.text = ch.text.clone();
                    self.index = LineIndex::new(&self.text);
                    stats.applied += 1;
                }
                Some(range) => {
                    if self.apply_one(range, &ch.text) {
                        stats.applied += 1;
                    } else {
                        stats.dropped += 1;
                    }
                }
            }
        }
        // 版本号只前进：回退说明客户端与本文档不同步，保留大者以便缓存键与去抖判断不打架。
        if version > self.version {
            self.version = version;
        }
        if stats.applied > 0 {
            self.fingerprint = content_fingerprint(&self.text);
        }
        stats
    }

    fn apply_one(&mut self, range: lsp_types::Range, new_text: &str) -> bool {
        let Some(start) = self.index.offset(&self.text, range.start) else { return false };
        let Some(end) = self.index.offset(&self.text, range.end) else { return false };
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
            return true;
        }

        self.text.replace_range(start as usize..end as usize, new_text);
        self.index = LineIndex::new(&self.text);
        true
    }
}

/// 打开文档表。主循环独占（没有跨线程共享）；键是归一键。
#[derive(Default)]
pub struct DocStore {
    docs: FxHashMap<Url, Document>,
}

impl DocStore {
    fn key(uri: &Url) -> Url {
        crate::lang::index::canon(uri)
    }

    pub fn open(&mut self, doc: Document) {
        self.docs.insert(Self::key(&doc.uri), doc);
    }

    pub fn get(&self, uri: &Url) -> Option<&Document> {
        self.docs.get(&Self::key(uri))
    }

    pub fn get_mut(&mut self, uri: &Url) -> Option<&mut Document> {
        self.docs.get_mut(&Self::key(uri))
    }

    pub fn close(&mut self, uri: &Url) -> Option<Document> {
        self.docs.remove(&Self::key(uri))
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
        let st = d.apply(2, &[change(1, 1, 1, 2, "XY")]);
        assert_eq!(st, ApplyStats { applied: 1, dropped: 0, version_backwards: false });
        assert_eq!(d.text, "aaa\nbXYb\nccc\n");
        assert_eq!(d.line(1), Some("bXYb"));
        assert_eq!(d.line(2), Some("ccc"));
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
        let mut d =
            Document::new(Url::parse("file:///a.erb").unwrap(), 1, "erb".into(), "old".to_string());
        d.apply(
            2,
            &[TextDocumentContentChangeEvent { range: None, range_length: None, text: "brand\nnew".into() }],
        );
        assert_eq!(d.line(0), Some("brand"));
        assert_eq!(d.line(1), Some("new"));
    }

    #[test]
    fn fingerprint_tracks_content_independently_of_version() {
        let mut d = Document::new(
            Url::parse("file:///a.erb").unwrap(),
            1,
            "erb".into(),
            "@A\n".to_string(),
        );
        let before = d.fingerprint;
        // 版本号回退/相同不代表内容没变：缓存不能只认版本号。
        d.apply(1, &[change(0, 0, 0, 1, "B")]);
        assert_ne!(d.fingerprint, before);
        assert_eq!(d.text, "BA\n");
        let again = content_fingerprint(&d.text);
        assert_eq!(again, d.fingerprint, "同一内容指纹必须稳定");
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

    #[test]
    fn out_of_range_change_is_counted_not_silently_lost() {
        let mut d = Document::new(Url::parse("file:///a.erb").unwrap(), 1, "erb".into(), "a\n".to_string());
        let st = d.apply(2, &[change(99, 0, 99, 0, "X")]);
        assert_eq!(st.dropped, 1);
        assert_eq!(st.applied, 0);
        assert_eq!(d.text, "a\n");
    }

    #[test]
    fn version_never_goes_backwards() {
        let mut d = Document::new(Url::parse("file:///a.erb").unwrap(), 5, "erb".into(), "a".to_string());
        let st = d.apply(3, &[change(0, 0, 0, 1, "b")]);
        assert!(st.version_backwards);
        assert_eq!(d.version, 5);
        assert_eq!(d.text, "b");
    }

    /// 见 `SymbolIndex` 同门控说明：`file:///c%3A/…` 与 `file:///C:/…` 只在 Windows 上是同一文件。
    #[cfg(windows)]
    #[test]
    fn doc_store_keys_are_normalized() {
        let mut s = DocStore::default();
        s.open(Document::new(
            Url::parse("file:///c%3A/x/a.erb").unwrap(),
            1,
            "erb".into(),
            "x".into(),
        ));
        assert_eq!(s.len(), 1);
        #[cfg(windows)]
        {
            assert!(
                s.get(&Url::parse("file:///C:/x/a.erb").unwrap()).is_some(),
                "两种拼写必须命中同一文档"
            );
            assert_eq!(
                s.get(&Url::parse("file:///C:/x/a.erb").unwrap()).unwrap().uri.as_str(),
                "file:///c%3A/x/a.erb"
            );
        }
        #[cfg(not(windows))]
        {
            // 非 Windows：`file:///c%3A/…` 不是可转换路径，两种拼写本就不是同一文档。
            assert!(s.get(&Url::parse("file:///C:/x/a.erb").unwrap()).is_none());
        }
    }
}
