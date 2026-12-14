//! 项目级符号索引 —— 跨文件定义 / 引用 / 工作区符号。
//!
//! 为什么值得付出一次全项目扫描：ERB 的函数是**全局平铺**的（@FOO 可以在任何文件），跨文件
//! 跳转和「这函数谁在调用」是编辑器最常用的两个动作。
//!
//! # 三条不变量（本轮重构后的根约定）
//!
//! 1. **索引键唯一**：所有 map 的键都是 [canon] 归一过的 URI。客户端（VS Code）发的是
//!    file:///c%3A/…、Url::from_file_path 产出 file:///C:/…，不归一就会出现「同一文件两份、
//!    旧符号永不删除、user_methods 引用计数只增不减」。回给客户端的 URI 走 [SymbolIndex::display]。
//! 2. **符号表自洽**：[user_methods] 与 [method_refs] 只由 upsert/remove 维护，
//!    全量构建末尾用 [rebuild_method_tables] 从文件表重算一次 —— 不允许「裸文本扫出来但没人计数」的幽灵。
//! 3. **代际可观测**：[epoch] 在 user_methods 集合真正变化时自增。所有依赖「方法表」的缓存
//!    （AnalysisCache / 语义高亮）都用它做键 —— 不再拿 len() 冒充内容，也不再用路径长度当哈希。
//!
//! 调用点用**倒排表**（calls_by_name）索引：codeLens 会对一个文件里的每个函数查一次引用，
//! 线性扫全项目是 O(函数数 × 调用点总数)（实测 132 函数 / 2.4 MB 文件 1.48 s）。

use std::collections::BTreeSet;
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
    /// 本文件声明的用户方法名（`#FUNCTION*`，含无名形式→所属函数；大写）
    pub method_protos: BTreeSet<String>,
    pub diag_count: usize,
}

/// 全项目符号索引。
#[derive(Default)]
pub struct SymbolIndex {
    files: FxHashMap<Url, FileSymbols>,
    /// 大写名 → 定义所在文件
    defs: FxHashMap<String, Vec<(Url, Definition)>>,
    /// 文件级 #DIM（全局变量）→ 定义所在文件。
    ///
    /// 与 defs（函数/宏）分开存：全局变量在补全/悬停/跳转里的语义是「变量」，
    /// 混进 defs 会让语义高亮把它们当函数。
    globals: FxHashMap<String, Vec<(Url, Definition)>>,
    /// 大写名 → 全部调用点（倒排；references/codeLens 的 O(1) 入口）
    calls_by_name: FxHashMap<String, Vec<(Url, CallSite)>>,
    /// **语句解析器的用户方法表**：只收 `#FUNCTION*` 声明名（大写）。
    ///
    /// 不要往里塞普通 `@标签`：Emuera 的语句解析器把「用户方法」排在赋值两段式之前，
    /// 名字一旦命中就会把 `S = 0` 这类赋值抢成方法调用（上游 `3fcd36e00` 修的正是这条抢占）。
    /// 导航/补全要看的是 [`Self::labels`]，两者刻意分开。
    user_methods: BTreeSet<String>,
    /// 名字 → 定义它的文件数（user_methods 的引用计数；删文件时不必重扫全项目）
    method_refs: FxHashMap<String, usize>,
    /// 全部 `@标签` + `#FUNCTION*` 声明名（大写）—— 补全/跳转/typo 修复的候选面。
    labels: BTreeSet<String>,
    /// 名字 → 定义它的文件数（labels 的引用计数）
    label_refs: FxHashMap<String, usize>,

    /// 归一键 → 客户端拼写（回包用；同一文件被客户端以另一种拼写打开过时以客户端为准）
    display: FxHashMap<Url, Url>,
    /// 方法表代际：user_methods 集合每变一次 +1（缓存键的唯一合法来源）
    epoch: u64,
    pub root: Option<PathBuf>,
    pub file_count: usize,
}

/// URI 归一：file: 一律折成「小写盘符 + 标准分隔」的 Url::from_file_path 形态。
///
/// 只折盘符大小写与百分号编码（%3A ↔ :）：路径其余部分保留原样，既不会把 ERB/erb
/// 混成一个键，也能让 Url::to_file_path 在两种拼写下都成功。
pub fn canon(uri: &Url) -> Url {
    if uri.scheme() != "file" {
        return uri.clone();
    }
    let Ok(path) = uri.to_file_path() else { return uri.clone() };
    Url::from_file_path(canon_path(&path)).unwrap_or_else(|_| uri.clone())
}

/// 路径归一：Windows 盘符统一小写（其余保持原样）。
pub fn canon_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        let b = s.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_uppercase() {
            let mut out = String::with_capacity(s.len());
            out.push(b[0].to_ascii_lowercase() as char);
            out.push_str(&s[1..]);
            return PathBuf::from(out);
        }
        path.to_path_buf()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

impl SymbolIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn user_methods(&self) -> &BTreeSet<String> {
        &self.user_methods
    }


    /// 方法表代际（缓存键）。
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// 归一键 → 客户端拼写（没有记录时原样返回）。
    pub fn display(&self, uri: &Url) -> Url {
        self.display.get(uri).cloned().unwrap_or_else(|| uri.clone())
    }

    /// 全部标签名（`@` + `#FUNCTION*`，大写）。补全、typo 修复用。
    pub fn labels(&self) -> &BTreeSet<String> {
        &self.labels
    }

    /// 名字前缀区间（BTreeSet::range，O(log n + 命中数)）。
    pub fn labels_with_prefix<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a String> + 'a {
        let set = &self.labels;
        let upper = prefix.to_string();
        set.range(upper.clone()..).take_while(move |n| n.starts_with(&upper))
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn known_name(&self, name_upper: &str) -> bool {
        self.defs.contains_key(name_upper) || self.labels.contains(name_upper)
    }

    /// 名字的定义点（可能有多个：重复定义是语料里真实存在的脏东西；
    /// #FUNCTION 原型与 @ 实现也算两处）。
    pub fn definitions(&self, name_upper: &str) -> &[(Url, Definition)] {
        self.defs.get(name_upper).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// 跳转/悬停只该给「一处」时用：优先 @ 实现，其次 #FUNCTION 原型。
    pub fn primary_definition(&self, name_upper: &str) -> Option<&(Url, Definition)> {
        let list = self.definitions(name_upper);
        list.iter()
            .find(|(_, d)| d.kind == lex::DefKind::Function)
            .or_else(|| list.first())
    }

    /// 文件级 #DIM（全局变量）的定义点。
    /// 索引里**有诊断**的已关闭文件（工作区级 pull 诊断的候选集）。
    ///
    /// 打开中的文档走缓冲区，不在这里（避免同一文件两套口径）。语料干净时这个集合是空的，
    /// 所以常规请求不会因此读盘。
    pub fn files_with_diagnostics(&self) -> Vec<Url> {
        let mut out: Vec<Url> = self
            .files
            .iter()
            .filter(|(_, f)| f.diag_count > 0)
            .map(|(k, _)| k.clone())
            .collect();
        out.sort();
        out
    }

    pub fn globals(&self, name_upper: &str) -> &[(Url, Definition)] {
        self.globals.get(name_upper).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// 全部全局变量名（补全用；按名字排序保证稳定）。
    pub fn global_names(&self) -> impl Iterator<Item = &String> + '_ {
        let mut names: Vec<&String> = self.globals.keys().collect();
        names.sort();
        names.into_iter()
    }

    /// 名字的所有引用点（含定义文件内）—— 倒排表直读。
    pub fn references(&self, name_upper: &str) -> Vec<(Url, CallSite)> {
        self.calls_by_name.get(name_upper).cloned().unwrap_or_default()
    }

    /// 工作区符号（workspace/symbol）：按名字子串匹配，**先排序再截断**。
    ///
    /// 旧实现在遍历哈希表时就 return（out.len() >= limit），末尾的 sort_by 永远跑不到：
    /// 结果是「任意 200 条」，与查询窄化无关、跨进程不稳定。
    pub fn search(&self, query: &str, limit: usize) -> Vec<(Url, Definition)> {
        let q = query.to_ascii_uppercase();
        let mut hits: Vec<(&String, &Vec<(Url, Definition)>)> = self
            .defs
            .iter()
            .filter(|(name, _)| q.is_empty() || name.contains(&q))
            .collect();
        hits.sort_by(|a, b| a.0.cmp(b.0));
        let mut out: Vec<(Url, Definition)> = Vec::new();
        for (_, defs) in hits {
            // 同名同文件的原型 + 实现只出一次（优先 @ 实现）
            let mut seen: FxHashSet<Url> = FxHashSet::default();
            for (uri, d) in defs.iter().filter(|(_, d)| d.kind == lex::DefKind::Function) {
                if seen.insert(uri.clone()) {
                    out.push((uri.clone(), d.clone()));
                }
            }
            for (uri, d) in defs.iter() {
                if d.kind != lex::DefKind::Function && seen.insert(uri.clone()) {
                    out.push((uri.clone(), d.clone()));
                }
            }
            if out.len() >= limit {
                out.truncate(limit);
                return out;
            }
        }
        out
    }

    /// 插入/替换一个文件。
    ///
    /// 用户方法表用**引用计数**维护（method_refs）：全项目 12 万个 @ 标签，每次 upsert
    /// 都重扫全表求并集是 O(文件数²)。
    pub fn upsert(&mut self, uri: Url, analysis: &FileAnalysis) {
        let key = canon(&uri);
        self.display.insert(key.clone(), uri);
        self.forget(&key);

        let file = FileSymbols {
            defs: analysis.defs.clone(),
            calls: analysis.calls.clone(),
            method_protos: analysis.method_protos.clone(),
            diag_count: analysis.diags.len(),
        };

        // 两套口径，别混：
        //  - `labels`：所有 `@标签` + `#FUNCTION*` 声明 ⇒ 补全/跳转/typo 候选面；
        //  - `user_methods`：只收 `#FUNCTION*` 声明（含无名形式→所属函数）⇒ 语句解析器的输入。
        //    收宽了会把 `S = 0` 这类赋值抢成方法调用（上游 `3fcd36e00` 修的正是这条）。
        let methods_here: FxHashSet<String> = file.method_protos.iter().cloned().collect();
        let mut labels_here: FxHashSet<String> = FxHashSet::default();
        for d in &file.defs {
            let up = d.name.to_ascii_uppercase();
            if matches!(d.kind, lex::DefKind::Function | lex::DefKind::FunctionProto) {
                labels_here.insert(up.clone());
            }
            match d.kind {
                // 文件级 #DIM = 全局变量：跨文件可见，但走单独的表。
                lex::DefKind::Variable if d.scope == lex::VarScope::Global => {
                    self.globals.entry(up).or_default().push((key.clone(), d.clone()));
                    continue;
                }
                // $ 跳转标签与函数体内 #DIM 是文件级的：跨文件同名不构成同一实体。
                lex::DefKind::GotoLabel | lex::DefKind::Variable => continue,
                _ => {}
            }
            self.defs.entry(up).or_default().push((key.clone(), d.clone()));
        }
        for c in &file.calls {
            self.calls_by_name
                .entry(c.name.to_ascii_uppercase())
                .or_default()
                .push((key.clone(), c.clone()));
        }
        let mut changed = false;
        for name in methods_here {
            let e = self.method_refs.entry(name.clone()).or_insert(0);
            *e += 1;
            if *e == 1 && self.user_methods.insert(name) {
                changed = true;
            }
        }
        for name in labels_here {
            let e = self.label_refs.entry(name.clone()).or_insert(0);
            *e += 1;
            if *e == 1 {
                self.labels.insert(name);
            }
        }

        if changed {
            self.epoch += 1;
        }
        self.files.insert(key, file);
        self.file_count = self.files.len();
    }

    pub fn remove(&mut self, uri: &Url) {
        let key = canon(uri);
        self.forget(&key);
    }

    /// 真正移除（键已归一）。
    fn forget(&mut self, key: &Url) {
        let Some(old) = self.files.remove(key) else { return };
        for d in &old.defs {
            let up = d.name.to_ascii_uppercase();
            let map = if d.kind == lex::DefKind::Variable && d.scope == lex::VarScope::Global {
                &mut self.globals
            } else {
                &mut self.defs
            };
            if let Some(v) = map.get_mut(&up) {
                v.retain(|(u, _)| u != key);
                if v.is_empty() {
                    map.remove(&up);
                }
            }
        }
        for c in &old.calls {
            let up = c.name.to_ascii_uppercase();
            if let Some(v) = self.calls_by_name.get_mut(&up) {
                v.retain(|(u, _)| u != key);
                if v.is_empty() {
                    self.calls_by_name.remove(&up);
                }
            }
        }
        let methods_here: FxHashSet<String> = old.method_protos.iter().cloned().collect();
        let mut labels_here: FxHashSet<String> = FxHashSet::default();
        for d in &old.defs {
            if matches!(d.kind, lex::DefKind::Function | lex::DefKind::FunctionProto) {
                labels_here.insert(d.name.to_ascii_uppercase());
            }
        }
        for name in labels_here {
            if let Some(c) = self.label_refs.get_mut(&name) {
                *c = c.saturating_sub(1);
                if *c == 0 {
                    self.label_refs.remove(&name);
                    self.labels.remove(&name);
                }
            }
        }
        let mut changed = false;
        for name in methods_here {
            if let Some(c) = self.method_refs.get_mut(&name) {
                *c = c.saturating_sub(1);
                if *c == 0 {
                    self.method_refs.remove(&name);
                    if self.user_methods.remove(&name) {
                        changed = true;
                    }
                }
            }
        }

        if changed {
            self.epoch += 1;
        }
        self.file_count = self.files.len();
    }

    /// 从文件表重算 user_methods / method_refs。
    ///
    /// 全量构建的收尾步骤：无论扫描阶段怎么估算方法表，最终状态必须与「文件表里真实存在的
    /// @ / #FUNCTION 定义」逐条对齐 —— 这是「幽灵方法」不可能存活的地方。
    fn rebuild_method_tables(&mut self) {
        self.user_methods.clear();
        self.method_refs.clear();
        self.labels.clear();
        self.label_refs.clear();
        for f in self.files.values() {
            // 与 upsert 同口径：方法表 = 文件声明的 `#FUNCTION*`（含无名形式）。
            let methods: FxHashSet<String> = f.method_protos.iter().cloned().collect();
            let mut labels: FxHashSet<String> = FxHashSet::default();
            for d in &f.defs {
                if matches!(d.kind, lex::DefKind::Function | lex::DefKind::FunctionProto) {
                    labels.insert(d.name.to_ascii_uppercase());
                }
            }
            for name in methods {
                *self.method_refs.entry(name.clone()).or_insert(0) += 1;
                self.user_methods.insert(name);
            }
            for name in labels {
                *self.label_refs.entry(name.clone()).or_insert(0) += 1;
                self.labels.insert(name);
            }
        }
        self.epoch += 1;
    }

    /// 文件级符号（documentSymbol 用；索引里没有时由 handler 现场分析）。
    pub fn file(&self, uri: &Url) -> Option<&FileSymbols> {
        self.files.get(&canon(uri))
    }

}

/// 游戏根 → 实际要索引的目录（ERB/ 存在就用它）。
pub fn erb_dir(root: &Path) -> PathBuf {
    let erb = root.join("ERB");
    if erb.is_dir() {
        erb
    } else {
        root.to_path_buf()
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

/// 全量构建。progress(done, total) 会被并行调用（实现方需自己聚合/节流）。
impl SymbolIndex {
    pub fn build(host: &Arc<LangHost>, root: &Path, progress: &(impl Fn(usize, usize) + Sync)) -> Self {
        // 只扫 ERB/：Emuera 装载器只读这一层。游戏根下的 readme/教程/历史补丁副本
        // （语料实测 570 份、8,487 个函数名与真语料撞名）不该进符号表。
        let paths = collect_sources(&erb_dir(root));
        let total = paths.len();
        // 第一趟：只找 #FUNCTION 名 —— 走**逻辑行读取器**，与编译器同口径。
        // 旧实现用裸文本 strip_prefix("#FUNCTION")，会把 [SKIPSTART] / 条件分支里的声明算进
        // 用户方法表，而它们没有对应定义 ⇒ 语句位调用不报错、跳转却又找不到定义。
        let user_methods: BTreeSet<String> = paths
            .par_iter()
            .map(|p| scan_declarations(host, p))
            .reduce(BTreeSet::new, |mut a, b| {
                a.extend(b);
                a
            });

        let mut index = SymbolIndex {
            root: Some(root.to_path_buf()),
            ..Default::default()
        };
        index.user_methods = user_methods.clone();

        let done = std::sync::atomic::AtomicUsize::new(0);
        let results: Vec<(Url, FileAnalysis)> = paths
            .par_iter()
            .filter_map(|p| {
                let bytes = std::fs::read(p).ok()?;
                let text = erbcc_lang::logical::decode_bytes(&bytes);
                let uri = Url::from_file_path(canon_path(p)).ok()?;
                let a =
                    lex::analyze(host, &user_methods, &p.to_string_lossy(), &text);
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
        index.rebuild_method_tables();
        index
    }
}

/// 单文件的声明预扫 → `#FUNCTION*` 声明的方法名集（大写）。
///
/// 走**逻辑行读取器**（与编译器同口径）：`[SKIPSTART]` / 预处理分支里的声明会被正确排除。
/// 旧实现是裸文本 `strip_prefix("#FUNCTION")`，会把禁用区里的声明算进用户方法表 ——
/// 于是「语句位调用一个并不存在的函数」不报错、跳转却又找不到定义。
fn scan_declarations(host: &Arc<LangHost>, path: &Path) -> BTreeSet<String> {
    let mut methods = BTreeSet::new();
    let Ok(bytes) = std::fs::read(path) else { return methods };
    let text = erbcc_lang::logical::decode_bytes(&bytes);
    let mut reader = erbcc_lang::logical::LogicalLineReader::with_config(
        erbcc_lang::logical::split_lines(&text),
        &path.to_string_lossy(),
        host.project.lexer.clone(),
        host.macros().to_vec(),
    );
    // 当前所在的 `@` 函数名：无名 `#FUNCTION` 声明的是它（语料 5,174 处全是这种写法）。
    let mut current_fn: Option<String> = None;
    while let Ok(Some(line)) = reader.read_logical_line() {
        if line.kind == erbcc_lang::lexer::LineKind::FunctionLabel {
            let body = line.content.trim_start().trim_start_matches('@');
            let stop = body
                .find(|c: char| erbcc_lang::lexer::is_identifier_terminator(c))
                .unwrap_or(body.len());
            current_fn = (stop != 0).then(|| body[..stop].to_ascii_uppercase());
            continue;
        }
        if line.kind != erbcc_lang::lexer::LineKind::Sharp {
            continue;
        }
        let body = line.content.trim_start();
        let Some(rest) = body.strip_prefix("#FUNCTION") else { continue };
        // #FUNCTION_ / #FUNCTIONS / #FUNCTIONF 同族形态：跳过指令名余下的字母/下划线
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '_');
        let name = rest
            .trim()
            .split(|c: char| c == '(' || c == ',' || c.is_whitespace())
            .next()
            .unwrap_or("");
        if !name.is_empty() {
            methods.insert(name.to_ascii_uppercase());
        } else if let Some(f) = &current_fn {
            methods.insert(f.clone());
        }
    }
    methods
}

/// 索引统计（window/logMessage 与测试读数）。
#[derive(Clone, Debug, Default)]
pub struct IndexStats {
    pub files: usize,
    pub definitions: usize,
    pub user_methods: usize,
    /// 调用点总数（codeLens/references 的规模指标）
    pub calls: usize,
}

impl SymbolIndex {
    pub fn stats(&self) -> IndexStats {
        IndexStats {
            files: self.files.len(),
            definitions: self.defs.values().map(|v| v.len()).sum(),
            user_methods: self.user_methods.len(),
            calls: self.calls_by_name.values().map(|v| v.len()).sum(),
        }
    }

    /// 名字 → 文件数（诊断「重复定义」时用）。
    pub fn definition_files(&self, name_upper: &str) -> Vec<Url> {
        let mut v: Vec<Url> = self.definitions(name_upper).iter().map(|(u, _)| u.clone()).collect();
        v.dedup();
        v
    }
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
        let a1 = analyze(&host(), &BTreeSet::new(), "a.erb", "@FOO(a)\nRETURN a\n");
        let a2 = analyze(&host(), &BTreeSet::new(), "b.erb", "CALL FOO\n");
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &a1);
        idx.upsert(Url::parse("file:///b.erb").unwrap(), &a2);

        assert!(idx.known_name("FOO"));
        assert_eq!(idx.definitions("FOO").len(), 1);
        assert_eq!(idx.definitions("FOO")[0].1.argc, 1);
        let refs = idx.references("FOO");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].1.argc, 0, "CALL FOO 没有实参");
    }

    #[test]
    fn function_prototype_enables_expression_style_calls() {
        let mut idx = SymbolIndex::empty();
        let proto = analyze(
            &host(),
            &BTreeSet::new(),
            "a.erb",
            "#FUNCTION MY_ADD(a, b)\n@MY_ADD(a, b)\nRETURN a + b\n",
        );
        let mut methods = BTreeSet::new();
        methods.insert("MY_ADD".to_string());
        let call = analyze(&host(), &methods, "b.erb", "MY_ADD 1, 2\n");
        assert!(call.diags.is_empty(), "{:?}", call.diags);
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &proto);
        idx.upsert(Url::parse("file:///b.erb").unwrap(), &call);
        let refs = idx.references("MY_ADD");
        assert_eq!(refs.len(), 1, "{:?}", refs);
        assert_eq!(refs[0].1.argc, 2);
        assert_eq!(idx.definitions("MY_ADD").len(), 2, "原型 + 实现两处定义");
        assert_eq!(
            idx.primary_definition("MY_ADD").unwrap().1.kind,
            crate::lang::lex::DefKind::Function
        );
    }

    #[test]
    fn removing_file_drops_its_definitions_and_calls() {
        let mut idx = SymbolIndex::empty();
        let a = analyze(&host(), &BTreeSet::new(), "a.erb", "@FOO\nRETURN\nCALL FOO\n");
        let uri = Url::parse("file:///a.erb").unwrap();
        idx.upsert(uri.clone(), &a);
        assert!(idx.known_name("FOO"));
        assert_eq!(idx.references("FOO").len(), 1);
        idx.remove(&uri);
        assert!(!idx.known_name("FOO"));
        assert!(idx.references("FOO").is_empty());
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
        // 全局 = `.ERH` 里首个 `@` 标签之前的 `#DIM`（Emuera 装载器口径，同上游 `dim-dump`）。
        let g = analyze(&host(), &BTreeSet::new(), "g.erh", "#DIM GOLD\n");
        idx.upsert(Url::parse("file:///g.erh").unwrap(), &g);
        let l = analyze(&host(), &BTreeSet::new(), "l.erb", "@G\n#DIM TMP\nRETURN\n");
        idx.upsert(Url::parse("file:///l.erb").unwrap(), &l);
        // `.ERB` 文件级 `#DIM` 属于原版装载会报错的那类（上游叫 orphan）：文件私有，不算全局。
        let o = analyze(&host(), &BTreeSet::new(), "o.erb", "#DIM GHOST\n@F\nRETURN\n");
        idx.upsert(Url::parse("file:///o.erb").unwrap(), &o);

        assert_eq!(idx.globals("GOLD").len(), 1, ".ERH 文件级 #DIM 应进全局表");
        assert!(idx.globals("TMP").is_empty(), "函数体内 #DIM 不该进全局表");
        assert!(idx.globals("GHOST").is_empty(), ".ERB 文件级 #DIM 是 orphan，不算全局");
        assert!(!idx.known_name("GOLD"), "全局变量不该被当成函数名");
        assert!(idx.global_names().any(|n| n == "GOLD"));
    }

    #[test]
    fn removing_file_drops_globals_too() {
        let mut idx = SymbolIndex::empty();
        let uri = Url::parse("file:///g.erh").unwrap();
        let g = analyze(&host(), &BTreeSet::new(), "g.erh", "#DIM GOLD\n");
        idx.upsert(uri.clone(), &g);
        assert_eq!(idx.globals("GOLD").len(), 1);
        idx.remove(&uri);
        assert!(idx.globals("GOLD").is_empty());
    }

    /// 盘符折叠与 `file:///c%3A/…` ↔ `file:///C:/…` 的合并**只在 Windows 上成立**：
    /// 非 Windows 上 `file:///c%3A/…` 是一个普通的 `/c:/…` 路径，两种拼写本就是两个文件。
    /// Linux CI 上这两条断言无意义，故整条测试按平台门控；平台无关的部分见下一条。
    #[cfg(windows)]
    #[test]
    fn uri_spellings_share_one_entry() {
        // 回归：客户端 file:///c%3A/… 与 from_file_path 的 file:///C:/… 必须命中同一条索引记录，
        // 否则同一文件两份、旧符号永不删除、user_methods 引用计数泄漏。
        let mut idx = SymbolIndex::empty();
        let a1 = analyze(&host(), &BTreeSet::new(), "a.erb", "@MYFUNC\n@X\n@Y\n@Z\nRETURN\n");
        idx.upsert(Url::parse("file:///C:/x/a.erb").unwrap(), &a1);
        assert!(idx.known_name("MYFUNC"));
        let a2 = analyze(&host(), &BTreeSet::new(), "a.erb", "@OTHER\n@X\n@Y\n@Z\nRETURN\n");
        idx.upsert(Url::parse("file:///c%3A/x/a.erb").unwrap(), &a2);
        assert!(!idx.known_name("MYFUNC"), "改名后旧名必须消失");
        assert!(idx.known_name("OTHER"));
        assert_eq!(idx.stats().files, 1, "同一文件只能有一条记录");
        let c = canon(&Url::parse("file:///c%3A/x/a.erb").unwrap());
        assert_eq!(idx.display(&c).as_str(), "file:///c%3A/x/a.erb", "回包用客户端拼写");
    }

    #[test]
    fn canon_path_is_platform_appropriate() {
        // 平台无关地钉住 canon_path 的两种行为：Windows 折盘符大小写，其它平台原样返回。
        // （上一条 URI 合并测试只能在 Windows 跑，这条保证 Linux CI 也有覆盖。）
        let p = Path::new("X:/erb/a.erb");
        let got = canon_path(p);
        #[cfg(windows)]
        assert_eq!(got, Path::new("x:/erb/a.erb"), "Windows 盘符统一小写");
        #[cfg(not(windows))]
        assert_eq!(got, Path::new("X:/erb/a.erb"), "非 Windows 不改路径");
    }


    #[test]
    fn bare_sharp_function_declares_enclosing_label_as_method() {
        // 语料实况：`@FOO(args)` 体内写一行**无名** `#FUNCTION`，声明的是当前函数。
        // 这 5,174 处是 `with_user_methods` 的唯一来源（普通 `@标签` 不再进表）。
        let mut idx = SymbolIndex::empty();
        let a = analyze(
            &host(),
            &BTreeSet::new(),
            "a.erb",
            "@FOO(a)\n#FUNCTION\nRETURN a\n@BAR\nRETURN\n",
        );
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &a);
        assert!(idx.user_methods().contains("FOO"), "无名 #FUNCTION 应声明 FOO");
        assert!(!idx.user_methods().contains("BAR"), "普通 @标签 不该进方法表");
        assert!(idx.labels().contains("BAR"), "但要在补全/跳转候选面里");
    }

    #[test]
    fn assignment_is_not_stolen_by_over_wide_method_table() {
        // 上游 3fcd36e00 的抢占现场：`S` 若是用户方法，`S = 0` 会被当方法调用。
        // 现在两重保证：① 方法表只收 #FUNCTION*；② 上游把方法分支改成赋值兜底。
        let mut idx = SymbolIndex::empty();
        let decl = analyze(
            &host(),
            &BTreeSet::new(),
            "a.erb",
            "@S\n#FUNCTION\nRETURN\n",
        );
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &decl);
        let body = analyze(&host(), idx.user_methods(), "b.erb", "S = 0\n");
        assert!(body.diags.is_empty(), "赋值不该被判成方法调用：{:?}", body.diags);
        assert!(
            body.calls.iter().all(|c| c.name != "S"),
            "更不该产出名为 S 的调用点：{:?}",
            body.calls
        );
    }
    #[test]
    fn epoch_tracks_method_table_content_not_size() {
        // 回归：改名保持 user_methods 元素个数不变，缓存也必须失效。
        let mut idx = SymbolIndex::empty();
        // 方法表只收 `#FUNCTION*` 声明（普通 `@标签` 不再进表）。
        let a = analyze(&host(), &BTreeSet::new(), "a.erb", "#FUNCTION MYFUNC\n@MYFUNC\nRETURN\n");
        let uri = Url::parse("file:///a.erb").unwrap();
        idx.upsert(uri.clone(), &a);
        let e0 = idx.epoch();
        assert_eq!(idx.user_methods().len(), 1);
        let a2 = analyze(&host(), &BTreeSet::new(), "a.erb", "#FUNCTION OTHERQ\n@OTHERQ\nRETURN\n");
        idx.upsert(uri, &a2);
        assert_eq!(idx.user_methods().len(), 1, "个数不变");
        assert!(idx.epoch() > e0, "内容变了，代际必须前进");
    }

    #[test]
    fn workspace_symbol_search_is_sorted_and_deduped() {
        let mut idx = SymbolIndex::empty();
        let a = analyze(
            &host(),
            &BTreeSet::new(),
            "a.erb",
            "#FUNCTION DUP(a)\n@DUP(a)\nRETURN a\n@ZZZ\nRETURN\n@AAA\nRETURN\n",
        );
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &a);
        let hits = idx.search("", 10);
        let names: Vec<&str> = hits.iter().map(|(_, d)| d.name.as_str()).collect();
        assert_eq!(names, vec!["AAA", "DUP", "ZZZ"], "升序 + 原型/实现合并：{names:?}");
        let hits = idx.search("DU", 10);
        assert_eq!(hits.len(), 1, "原型与实现合并成一条");
    }

    #[test]
    fn search_truncates_after_sorting() {
        let mut idx = SymbolIndex::empty();
        let mut src = String::new();
        for i in 0..30 {
            src.push_str(&format!("@N{i:02}\nRETURN\n"));
        }
        let a = analyze(&host(), &BTreeSet::new(), "a.erb", &src);
        idx.upsert(Url::parse("file:///a.erb").unwrap(), &a);
        let hits = idx.search("", 5);
        let names: Vec<&str> = hits.iter().map(|(_, d)| d.name.as_str()).collect();
        assert_eq!(names, vec!["N00", "N01", "N02", "N03", "N04"], "截断必须发生在排序之后");
    }
}
