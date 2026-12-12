//! 按文件的分析缓存 —— 版本号 + 项目代数双键，命中即零重算。
//!
//! 为什么要缓存：一次 `completion` / `hover` / `semanticTokens` 都想要同一份 `FileAnalysis`。
//! 没有缓存时每个请求都重跑一遍逻辑行读取 + 语句解析（本机 ≈1.8 ms/文件，看着不贵，但按键
//! 时每个请求都要重来一次纯属浪费）。
//!
//! 为什么键里带「项目代数」：`#FUNCTION` 名集合是项目级的，别的文件一改，本文件的语句解析
//! 口径就可能变（用户方法表变了）。代数一变，全表失效。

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
    methods: usize,
    analysis: Arc<FileAnalysis>,
}

#[derive(Default)]
pub struct AnalysisCache {
    entries: FxHashMap<Url, Entry>,
}

impl AnalysisCache {
    /// 取（必要时算）某文档的分析。命中条件：同一版本 + 同一项目代数 + 同一用户方法表规模。
    pub fn get_or_analyze(
        &mut self,
        host: &LangHost,
        index: &SymbolIndex,
        doc: &Document,
    ) -> Arc<FileAnalysis> {
        let epoch = crate::lang::host_epoch(host);
        let methods = index.user_methods().len();
        if let Some(e) = self.entries.get(&doc.uri) {
            if e.version == doc.version && e.epoch == epoch && e.methods == methods {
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
            doc.uri.clone(),
            Entry { version: doc.version, epoch, methods, analysis: analysis.clone() },
        );
        analysis
    }

    pub fn invalidate(&mut self, uri: &Url) {
        self.entries.remove(uri);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn retain_uris(&mut self, keep: &[Url]) {
        self.entries.retain(|u, _| keep.contains(u));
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
}
