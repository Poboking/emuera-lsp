//! 项目级符号索引 —— 跨文件定义 / 引用 / 工作区符号。
//!
//! 为什么值得付出一次全项目扫描：ERB 的函数是**全局平铺**的（`@FOO` 可以在任何文件），跨文件
//! 跳转和「这函数谁在调用」是编辑器最常用的两个动作。索引把「每次请求重新 grep 全项目」换成
//! 「建一次、增量更新」，这是 zed 那一档编辑器的基本盘。
//!
//! 并行：rayon 把文件分给所有核；单文件分析走 [`crate::lang::lex::analyze`]（编译器同源判据）。
//! 本机 4,517 文件全量索引 ≈ 数秒（受 per-file open 支配，语料语义分析本身只占小头）。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lsp_types::Url;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::lang::lex::{self, CallSite, Definition, FileAnalysis};
use crate::lang::LangHost;

/// 单个文件在索引里的投影（不存全文，只存符号与调用点）。
#[derive(Clone, Debug, Default)]
pub struct FileSymbols {
    pub defs: Vec<Definition>,
    pub calls: Vec<CallSite>,
    pub diag_count: usize,
}

/// 全项目符号索引。
#[derive(Default)]
pub struct SymbolIndex {
    files: FxHashMap<Url, FileSymbols>,
    /// 大写名 → 定义所在文件
    defs: FxHashMap<String, Vec<(Url, Definition)>>,
    /// 文件级 `#DIM`（全局变量）→ 定义所在文件。
    ///
    /// 与 `defs`（函数/宏）分开存：全局变量在补全/悬停/跳转里的语义是「变量」，
    /// 混进 `defs` 会让语义高亮把它们当函数（`known_name` 只认 `defs`）。
    globals: FxHashMap<String, Vec<(Url, Definition)>>,
    /// 所有 `#FUNCTION` / `@` 函数名（大写）—— 语句解析器的用户方法表
    user_methods: BTreeSet<String>,
    /// 名字 → 定义它的文件数（`user_methods` 的引用计数；删文件时不必重扫全项目）
    method_refs: FxHashMap<String, usize>,
    /// 已索引文件的源路径（用于 `workspace/symbol` 排序与重扫）
    pub root: Option<PathBuf>,
    pub file_count: usize,
}

impl SymbolIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn user_methods(&self) -> &BTreeSet<String> {
        &self.user_methods
    }

    /// 名字前缀区间（`BTreeSet::range`，O(log n + 命中数)）。
    ///
    /// 全项目 12 万用户函数 —— 补全若线性挑前缀，每次按键都要 `to_uppercase` 12 万次。
    /// 这里靠 `user_methods` 的有序性直接切区间；`prefix` 需已大写，空 = 全量。
    pub fn methods_with_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> impl Iterator<Item = &'a String> + 'a {
        let set = &self.user_methods;
        let upper = prefix.to_string();
        set.range(upper.clone()..)
            .take_while(move |n| n.starts_with(&upper))
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn known_name(&self, name_upper: &str) -> bool {
        self.defs.contains_key(name_upper) || self.user_methods.contains(name_upper)
    }

    /// 名字的定义点（可能有多个：重复定义是语料里真实存在的脏东西）。
    pub fn definitions(&self, name_upper: &str) -> &[(Url, Definition)] {
        self.defs.get(name_upper).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// 文件级 `#DIM`（全局变量）的定义点。
    pub fn globals(&self, name_upper: &str) -> &[(Url, Definition)] {
        self.globals.get(name_upper).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// 全部全局变量名（补全用；按名字排序保证稳定）。
    pub fn global_names(&self) -> impl Iterator<Item = &String> + '_ {
        let mut names: Vec<&String> = self.globals.keys().collect();
        names.sort();
        names.into_iter()
    }

    /// 名字的所有引用点（含定义文件内）。
    pub fn references(&self, name_upper: &str) -> Vec<(Url, CallSite)> {
        let mut out = Vec::new();
        for (uri, f) in &self.files {
            for c in &f.calls {
                if c.name.to_ascii_uppercase() == name_upper {
                    out.push((uri.clone(), c.clone()));
                }
            }
        }
        out
    }

    /// 工作区符号（`workspace/symbol`）：按名字前缀/子串匹配。
    pub fn search(&self, query: &str, limit: usize) -> Vec<(Url, Definition)> {
        let q = query.to_ascii_uppercase();
        let mut out = Vec::new();
        for (name, defs) in &self.defs {
            if q.is_empty() || name.contains(&q) {
                for (uri, d) in defs {
                    out.push((uri.clone(), d.clone()));
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
        out.sort_by(|a, b| a.1.name.cmp(&b.1.name));
        out
    }

    /// 插入/替换一个文件。
    ///
    /// 用户方法表用**引用计数**维护（`method_refs`）：全项目 12 万个 `@` 标签，每次 upsert
    /// 都重扫全表求并集是 O(文件数²)（实测把 4,517 文件的索引从秒级拖到 96 秒）。
    pub fn upsert(&mut self, uri: Url, analysis: &FileAnalysis) {
        self.remove(&uri);
        let mut file = FileSymbols {
            defs: analysis.defs.clone(),
            calls: analysis.calls.clone(),
            diag_count: analysis.diags.len(),
        };
        file.defs.shrink_to_fit();

        let mut methods_here: FxHashSet<String> = FxHashSet::default();
        for d in &file.defs {
            let up = d.name.to_ascii_uppercase();
            if matches!(d.kind, lex::DefKind::Function | lex::DefKind::FunctionProto) {
                methods_here.insert(up.clone());
            }
            match d.kind {
                // 文件级 `#DIM` = 全局变量：跨文件可见，但走单独的表。
                lex::DefKind::Variable if d.scope == lex::VarScope::Global => {
                    self.globals.entry(up).or_default().push((uri.clone(), d.clone()));
                    continue;
                }
                // `$` 跳转标签与函数体内 `#DIM` 是文件级的：跨文件同名不构成同一实体。
                lex::DefKind::GotoLabel | lex::DefKind::Variable => continue,
                _ => {}
            }
            self.defs.entry(up).or_default().push((uri.clone(), d.clone()));
        }
        for name in methods_here {
            *self.method_refs.entry(name.clone()).or_insert(0) += 1;
            self.user_methods.insert(name);
        }
        self.file_count = self.file_count.max(self.files.len() + 1);
        self.files.insert(uri, file);
    }

    pub fn remove(&mut self, uri: &Url) {
        let Some(old) = self.files.remove(uri) else { return };
        for d in &old.defs {
            let up = d.name.to_ascii_uppercase();
            let map = if d.kind == lex::DefKind::Variable && d.scope == lex::VarScope::Global {
                &mut self.globals
            } else {
                &mut self.defs
            };
            if let Some(v) = map.get_mut(&up) {
                v.retain(|(u, _)| u != uri);
                if v.is_empty() {
                    map.remove(&up);
                }
            }
        }
        let mut methods_here: FxHashSet<String> = FxHashSet::default();
        for d in &old.defs {
            if matches!(d.kind, lex::DefKind::Function | lex::DefKind::FunctionProto) {
                methods_here.insert(d.name.to_ascii_uppercase());
            }
        }
        for name in methods_here {
            if let Some(c) = self.method_refs.get_mut(&name) {
                *c -= 1;
                if *c == 0 {
                    self.method_refs.remove(&name);
                    self.user_methods.remove(&name);
                }
            }
        }
    }

    /// 文件级符号（`documentSymbol` 用；索引里没有时由 handler 现场分析）。
    pub fn file(&self, uri: &Url) -> Option<&FileSymbols> {
        self.files.get(uri)
    }

    /// 全量构建。`progress(done, total)` 会被并行调用（实现方需自己聚合/节流）。
    pub fn build(host: &Arc<LangHost>, root: &Path, progress: &(impl Fn(usize, usize) + Sync)) -> Self {
        let paths = collect_sources(root);
        let total = paths.len();
        // 第一趟：只找 `#FUNCTION` 名（几百 KB 级扫描），第二趟才能按编译器口径解析语句。
        let user_methods: BTreeSet<String> = paths
            .par_iter()
            .map(|p| scan_function_names(p))
            .reduce(BTreeSet::new, |mut a, b| {
                a.extend(b);
                a
            });

        let mut index = SymbolIndex { root: Some(root.to_path_buf()), ..Default::default() };
        index.user_methods = user_methods.clone();

        let done = std::sync::atomic::AtomicUsize::new(0);
        let results: Vec<(Url, FileAnalysis)> = paths
            .par_iter()
            .filter_map(|p| {
                let bytes = std::fs::read(p).ok()?;
                let text = erbcc_lang::logical::decode_bytes(&bytes);
                let uri = Url::from_file_path(p).ok()?;
                let a = lex::analyze(host, &user_methods, &p.to_string_lossy(), &text);
                let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if n % 64 == 0 || n == total {
                    progress(n, total);
                }
                Some((uri, a))
            })
            .collect();

        for (uri, a) in results {
            index.upsert(uri, &a);
        }
        index.file_count = total;
        index
    }
}

/// 递归收集 ERB/ERH 文件（大小写不敏感后缀）。
pub fn collect_sources(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut acked: FxHashSet<PathBuf> = FxHashSet::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if !acked.insert(dir.clone()) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            match std::fs::metadata(&p) {
                Ok(m) if m.is_dir() => stack.push(p),
                Ok(_) => {
                    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                    if ext.eq_ignore_ascii_case("erb") || ext.eq_ignore_ascii_case("erh") {
                        out.push(p);
                    }
                }
                Err(_) => {}
            }
        }
    }
    out.sort();
    out
}

/// 单文件里所有 `#FUNCTION` 名（大写）。用字节扫而不是整行解析：这一步只服务「先有方法表」。
fn scan_function_names(path: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(bytes) = std::fs::read(path) else { return out };
    let text = erbcc_lang::logical::decode_bytes(&bytes);
    for line in text.lines() {
        let t = line.trim_start();
        let rest = if let Some(r) = t.strip_prefix("#FUNCTION") {
            r
        } else if let Some(r) = t.strip_prefix("#function") {
            r
        } else {
            continue;
        };
        let name = rest
            .trim()
            .split(|c: char| c == '(' || c.is_whitespace())
            .next()
            .unwrap_or("");
        if !name.is_empty() {
            out.insert(name.to_ascii_uppercase());
        }
    }
    out
}

/// 索引统计（`window/logMessage` 与测试读数）。
#[derive(Clone, Debug, Default)]
pub struct IndexStats {
    pub files: usize,
    pub definitions: usize,
    pub user_methods: usize,
}

impl SymbolIndex {
    pub fn stats(&self) -> IndexStats {
        IndexStats {
            files: self.files.len(),
            definitions: self.defs.values().map(|v| v.len()).sum(),
            user_methods: self.user_methods.len(),
        }
    }

    /// 名字 → 文件数（诊断「重复定义」时用）。
    pub fn definition_files(&self, name_upper: &str) -> Vec<Url> {
        let mut v: Vec<Url> = self.definitions(name_upper).iter().map(|(u, _)| u.clone()).collect();
        v.dedup();
        v
    }
}

/// 供 handler 用的便捷别名。
pub type IndexHandle = Arc<std::sync::RwLock<SymbolIndex>>;

/// `HashMap` → 稳定的名字检索（避免每次请求分配）。
pub fn name_lookup<'a>(
    map: &'a HashMap<String, Vec<(Url, Definition)>>,
    name_upper: &str,
) -> Option<&'a Vec<(Url, Definition)>> {
    map.get(name_upper)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::lex::analyze;

    fn host() -> Arc<LangHost> {
        Arc::new(LangHost::without_project())
    }

    #[test]
    fn upsert_and_lookup_across_files() {
        let mut idx = SymbolIndex::empty();
        // 无原型时的真实写法是 `CALL FOO`；`FOO(1)` 需要 `#FUNCTION` 原型（见下面那条用例）。
        let a1 = analyze(&host(), &BTreeSet::new(), "a.erb", "@FOO(a)\nRETURN a\n");
        let a2 = analyze(&host(), &BTreeSet::new(), "b.erb", "CALL FOO\n");
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &a1);
        idx.upsert(Url::parse("file:///b.erb").unwrap(), &a2);

        assert!(idx.known_name("FOO"));
        let defs = idx.definitions("FOO");
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].1.argc, 1);
        let refs = idx.references("FOO");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].1.argc, 0, "`CALL FOO` 没有实参");
    }

    #[test]
    fn function_prototype_enables_expression_style_calls() {
        let mut idx = SymbolIndex::empty();
        let proto = analyze(&host(), &BTreeSet::new(), "a.erb", "#FUNCTION MY_ADD(a, b)\n@MY_ADD(a, b)\nRETURN a + b\n");
        // 只有带 `#FUNCTION` 原型时，`MY_ADD 1, 2` 才会被解析成方法调用（否则是语法错误）。
        let mut methods = BTreeSet::new();
        methods.insert("MY_ADD".to_string());
        // Emuera 的**语句级**用户函数调用是 `NAME 实参`（带括号那种只在表达式位合法）。
        let call = analyze(&host(), &methods, "b.erb", "MY_ADD 1, 2\n");
        assert!(call.diags.is_empty(), "{:?}", call.diags);
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &proto);
        idx.upsert(Url::parse("file:///b.erb").unwrap(), &call);
        let refs = idx.references("MY_ADD");
        assert_eq!(refs.len(), 1, "{:?}", refs);
        assert_eq!(refs[0].1.argc, 2);
    }

    #[test]
    fn removing_file_drops_its_definitions() {
        let mut idx = SymbolIndex::empty();
        let a = analyze(&host(), &BTreeSet::new(), "a.erb", "@FOO\nRETURN\n");
        let uri = Url::parse("file:///a.erb").unwrap();
        idx.upsert(uri.clone(), &a);
        assert!(idx.known_name("FOO"));
        idx.remove(&uri);
        assert!(!idx.known_name("FOO"));
    }

    #[test]
    fn goto_labels_stay_file_local() {
        let mut idx = SymbolIndex::empty();
        let a = analyze(&host(), &BTreeSet::new(), "a.erb", "$LOOP\nJUMP $LOOP\n");
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &a);
        assert!(!idx.known_name("LOOP"), "$ 标签不进全局表");
    }

    #[test]
    fn file_scope_dim_becomes_global_and_local_dim_does_not() {
        let mut idx = SymbolIndex::empty();
        let g = analyze(&host(), &BTreeSet::new(), "g.erb", "#DIM GOLD\n@F\nRETURN\n");
        idx.upsert(Url::parse("file:///g.erb").unwrap(), &g);
        let l = analyze(&host(), &BTreeSet::new(), "l.erb", "@G\n#DIM TMP\nRETURN\n");
        idx.upsert(Url::parse("file:///l.erb").unwrap(), &l);

        assert_eq!(idx.globals("GOLD").len(), 1, "文件级 #DIM 应进全局表");
        assert!(idx.globals("TMP").is_empty(), "函数体内 #DIM 不该进全局表");
        assert!(!idx.known_name("GOLD"), "全局变量不该被当成函数名");
        assert!(idx.global_names().any(|n| n == "GOLD"));
    }

    #[test]
    fn removing_file_drops_globals_too() {
        let mut idx = SymbolIndex::empty();
        let uri = Url::parse("file:///g.erb").unwrap();
        let g = analyze(&host(), &BTreeSet::new(), "g.erb", "#DIM GOLD\n@F\nRETURN\n");
        idx.upsert(uri.clone(), &g);
        assert_eq!(idx.globals("GOLD").len(), 1);
        idx.remove(&uri);
        assert!(idx.globals("GOLD").is_empty());
    }

    #[test]
    fn workspace_symbol_search_prefix() {
        let mut idx = SymbolIndex::empty();
        let a = analyze(&host(), &BTreeSet::new(), "a.erb", "@M_KOJO_A\nRETURN\n@OTHER\nRETURN\n");
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &a);
        let hits = idx.search("KOJO", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].1.name, "M_KOJO_A");
    }
}
