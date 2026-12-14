//! 按文件的分析缓存 —— 键 = 文档版本 + **语义代际**。
//!
//! 为什么要缓存：一次 completion / hover / semanticTokens 都想要同一份 FileAnalysis。
//! 没有缓存时每个请求都重跑一遍逻辑行读取 + 语句解析。
//!
//! 为什么键里必须带「语义代际」而不是「用户方法表规模」：`#FUNCTION` 名集合是项目级的，
//! 别的文件一改，本文件的语句解析口径就可能变。旧实现用 `user_methods().len()` 当键 —— 改名
//! （`{MYFUNC}` → `{OTHERQ}`）元素个数不变，于是**别的文件永远拿旧分析**：诊断与着色停在
//! 改名之前，直到该文件自己被动过一次。代际由 `SymbolIndex::epoch()`（方法表内容变化才 +1）与
//! `LangHost::generation`（配置/宏表重载 +1）合成，是内容级判据，不是规模级。

use std::sync::Arc;

use lsp_types::Url;
use rustc_hash::FxHashMap;

use crate::doc::Document;
use crate::lang::index::SymbolIndex;
use crate::lang::lex::{self, FileAnalysis};
use crate::lang::LangHost;

struct Entry {
    version: i32,
    epoch: u64,
    /// 内容指纹：已关闭文档版本恒为 0，重开也可能复用版本号；只认版本号会回放旧分析。
    fingerprint: u64,
    analysis: Arc<FileAnalysis>,
}

#[derive(Default)]
pub struct AnalysisCache {
    entries: FxHashMap<Url, Entry>,
}

impl AnalysisCache {
    /// 语义代际：索引方法表 + 项目上下文，两者任一变化都必须让全部文件失效。
    fn epoch_of(host: &LangHost, index: &SymbolIndex) -> u64 {
        index.epoch().wrapping_mul(1_000_003).wrapping_add(host.generation)
    }

    /// 取（必要时算）某文档的分析。
    pub fn get_or_analyze(
        &mut self,
        host: &LangHost,
        index: &SymbolIndex,
        doc: &Document,
    ) -> Arc<FileAnalysis> {
        let epoch = Self::epoch_of(host, index);
        let key = crate::lang::index::canon(&doc.uri);
        if let Some(e) = self.entries.get(&key) {
            if e.version == doc.version && e.epoch == epoch && e.fingerprint == doc.fingerprint {
                return e.analysis.clone();
            }
        }
        let analysis = Arc::new(lex::analyze(
            host,
            index.user_methods(),
            &doc.uri.path(),
            &doc.text,
        ));
        self.entries.insert(
            key,
            Entry {
                version: doc.version,
                epoch,
                fingerprint: doc.fingerprint,
                analysis: analysis.clone(),
            },
        );
        analysis
    }

    pub fn invalidate(&mut self, uri: &Url) {
        self.entries.remove(&crate::lang::index::canon(uri));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_hits_on_same_version_and_misses_on_bump() {
        let host = LangHost::without_project();
        let index = SymbolIndex::empty();
        let mut cache = AnalysisCache::default();
        let mut doc = Document::new(
            Url::parse("file:///a.erb").unwrap(),
            1,
            "erb".into(),
            "@FOO\nRETURN\n".to_string(),
        );
        let a1 = cache.get_or_analyze(&host, &index, &doc);
        let a2 = cache.get_or_analyze(&host, &index, &doc);
        assert!(Arc::ptr_eq(&a1, &a2), "同版本必须命中缓存");

        doc.apply(
            2,
            &[lsp_types::TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "@BAR\nRETURN\n".into(),
            }],
        );
        let a3 = cache.get_or_analyze(&host, &index, &doc);
        assert!(!Arc::ptr_eq(&a1, &a3));
        assert!(a3.functions().any(|d| d.name == "BAR"));
    }

    #[test]
    fn cache_misses_when_same_version_content_changes() {
        // 已关闭文件版本恒为 0；同一版本号下内容变了也必须重算，不能回放旧分析。
        let host = LangHost::without_project();
        let index = SymbolIndex::empty();
        let mut cache = AnalysisCache::default();
        let mut doc = Document::new(
            Url::parse("file:///a.erb").unwrap(),
            0,
            "erb".into(),
            "@OLD\nRETURN\n".to_string(),
        );
        let first = cache.get_or_analyze(&host, &index, &doc);
        assert!(first.functions().any(|d| d.name == "OLD"));
        doc.apply(
            0,
            &[lsp_types::TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "@NEW\nRETURN\n".into(),
            }],
        );
        let second = cache.get_or_analyze(&host, &index, &doc);
        assert!(!Arc::ptr_eq(&first, &second));
        assert!(second.functions().any(|d| d.name == "NEW"));
        assert!(!second.functions().any(|d| d.name == "OLD"));
    }

    #[test]
    fn cache_misses_when_method_table_changes_but_size_does_not() {
        // 回归：改名（集合变了、个数没变）必须让缓存失效。
        use std::collections::BTreeSet;
        let host = LangHost::without_project();
        let mut index = SymbolIndex::empty();
        let doc = Document::new(
            Url::parse("file:///a.erb").unwrap(),
            1,
            "erb".into(),
            "MYFUNC 1\n".to_string(),
        );
        // 方法表只由 `#FUNCTION*` 声明构成：普通 `@标签` 不再进表（上游 3fcd36e00）。
        let other = crate::lang::lex::analyze(
            &host,
            &BTreeSet::new(),
            "b.erb",
            "#FUNCTION MYFUNC\n@MYFUNC\nRETURN\n",
        );
        index.upsert(Url::parse("file:///b.erb").unwrap(), &other);

        let mut cache = AnalysisCache::default();
        let a1 = cache.get_or_analyze(&host, &index, &doc);
        assert!(a1.diags.is_empty(), "{:?}", a1.diags);

        // b.erb 改名：方法表个数不变，内容变了
        let renamed = crate::lang::lex::analyze(
            &host,
            &BTreeSet::new(),
            "b.erb",
            "#FUNCTION OTHERQ\n@OTHERQ\nRETURN\n",
        );
        index.upsert(Url::parse("file:///b.erb").unwrap(), &renamed);
        let a2 = cache.get_or_analyze(&host, &index, &doc);
        assert!(!a2.diags.is_empty(), "改名后 MYFUNC 不再是方法，必须重算并报错");
    }
}
