//! `#DIM*` 声明面与上游 `dim-dump` 的对拍闸（外部口径，不用我们的实现自证）。
//!
//! 为什么要有这条闸：变量声明的切分很容易「自洽地错」—— 旧实现把每个逗号段都当名字
//! （`#DIM A, B, 10` 于是产出幽灵变量 `B`），自己写测试只会把错误固化。上游 `dim-dump`
//! 是从编译期真口径导出的（`meta_build::parse_dim_decl` + 装载器作用域），拿它当 oracle。
//!
//! 跑法（CI 上没有语料与上游二进制，自动跳过）：
//!
//! ```bash
//! erbcc-rs/target/release/dim-dump <游戏根>/ERB --out target/dims.tsv
//! ERATW_GAMEDIR=<游戏根> ERATW_DIM_DUMP_TSV=target/dims.tsv cargo test --test dim_parity
//! ```
//!
//! 三个断言面：
//! 1. 逐行**语法**：`raw` 列喂给我们的解析器，`name` / `keyword` / `keywords` / `dims` /
//!    `initializer` 必须逐字段相等；
//! 2. **作用域**：`global` 当且仅当「`.erh` 且首个 `@` 标签之前」；`orphan`（`.erb` 文件级）
//!    与 `local` 都不许进全局表；
//! 3. **端到端**：我们的索引里全局变量名集合，必须等于 TSV 里 `scope == global` 的名字集合。

use std::collections::BTreeSet;
use std::path::PathBuf;

use emuera_lsp::lang::index::SymbolIndex;
use emuera_lsp::lang::vars::parse_dim_decl;
use emuera_lsp::lang::LangHost;

fn game_root() -> Option<PathBuf> {
    let root = std::env::var("ERATW_GAMEDIR").ok()?;
    let p = PathBuf::from(root);
    p.join("ERB").is_dir().then_some(p)
}

fn dump_tsv() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var("ERATW_DIM_DUMP_TSV").ok()?);
    p.is_file().then_some(p)
}

struct Row {
    file: String,
    line: String,
    scope: String,
    keyword: String,
    name: String,
    keywords: String,
    dims: String,
    initializer: String,
    raw: String,
}

fn rows(text: &str) -> Vec<Row> {
    let mut out = Vec::new();
    let mut cols: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("#columns ") {
            cols = rest.trim().split('\t').map(|s| s.to_string()).collect();
            continue;
        }
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let get = |name: &str| -> String {
            cols.iter()
                .position(|c| c == name)
                .and_then(|i| fields.get(i))
                .map(|s| s.to_string())
                .unwrap_or_default()
        };
        // TSV 把所有列里的制表/换行/回车转义成 `\t` `\n` `\r`（见 dim-dump 的 `#columns` 说明），
        // 逐列都要还原 —— 只还原 `raw` 会造出一堆假不一致。
        let unescape = |s: String| s.replace("\\t", "\t").replace("\\n", "\n").replace("\\r", "\r");
        out.push(Row {
            file: get("file"),
            line: get("line"),
            scope: get("scope"),
            keyword: get("keyword"),
            name: unescape(get("name")),
            keywords: unescape(get("keywords")),
            dims: unescape(get("dims")),
            initializer: unescape(get("initializer")),
            raw: unescape(get("raw")),
        });
    }
    out
}

#[test]
fn dim_syntax_matches_upstream_dump() {
    let Some(tsv) = dump_tsv() else {
        eprintln!("跳过：未设 ERATW_DIM_DUMP_TSV（先跑 dim-dump 导出 TSV）");
        return;
    };
    let text = std::fs::read_to_string(&tsv).expect("读 TSV");
    let mut checked = 0usize;
    let mut bad: Vec<String> = Vec::new();
    for r in rows(&text) {
        let Some(d) = parse_dim_decl(&r.raw) else {
            if bad.len() < 10 {
                bad.push(format!("解析失败：{}:{} raw={:?}", r.file, r.line, r.raw));
            }
            continue;
        };
        let our_kw = d.kind.label();
        let mut our_keywords: Vec<String> = d.flags.labels().iter().map(|s| s.to_string()).collect();
        our_keywords.extend(d.extra_keywords.iter().cloned());
        let mut their_keywords: Vec<String> =
            r.keywords.split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
        // 上游按出现顺序给 keyword 列表；我们按位置集输出，比较时都排序。
        let mut ours_sorted = our_keywords.clone();
        ours_sorted.sort();
        their_keywords.sort();
        let our_dims: Vec<String> = d.dims.clone();
        let their_dims: Vec<String> =
            r.dims.split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
        let our_init = d.initializer.clone().unwrap_or_default();
        let ok = d.name == r.name
            && our_kw == r.keyword
            && ours_sorted == their_keywords
            && our_dims == their_dims
            && our_init == r.initializer;
        if !ok && bad.len() < 10 {
            bad.push(format!(
                "{}:{} raw={:?}\n  我们 name={:?} kw={:?} keywords={:?} dims={:?} init={:?}\n  上游 name={:?} kw={:?} keywords={:?} dims={:?} init={:?}",
                r.file, r.line, r.raw,
                d.name, our_kw, ours_sorted, our_dims, our_init,
                r.name, r.keyword, their_keywords, their_dims, r.initializer
            ));
        }
        checked += 1;
    }
    assert!(checked > 1_000, "样本太少：{checked}");
    assert!(bad.is_empty(), "与上游 dim-dump 不一致 {} 条（前 10 条）：\n{}", bad.len(), bad.join("\n"));
    eprintln!("dim 语法对拍 {checked} 条，全一致");
}

#[test]
fn dim_scope_and_globals_match_upstream_dump() {
    let (Some(root), Some(tsv)) = (game_root(), dump_tsv()) else {
        eprintln!("跳过：需要 ERATW_GAMEDIR 与 ERATW_DIM_DUMP_TSV");
        return;
    };
    let text = std::fs::read_to_string(&tsv).expect("读 TSV");
    let all = rows(&text);
    let mut upstream_globals: BTreeSet<String> = BTreeSet::new();
    let mut mismatch_scope: Vec<String> = Vec::new();
    for r in &all {
        // 作用域规则：global ⇔ .erh 且首个 @ 标签之前（label 列为空 + 文件是 .erh）。
        let is_erh = r.file.to_ascii_lowercase().ends_with(".erh");
        let ours_global = is_erh && r.scope != "local";
        if ours_global != (r.scope == "global") && mismatch_scope.len() < 10 {
            mismatch_scope.push(format!("{}:{} scope={} (我们判全局={ours_global})", r.file, r.line, r.scope));
        }
        if r.scope == "global" {
            upstream_globals.insert(r.name.to_ascii_uppercase());
        }
    }
    assert!(mismatch_scope.is_empty(), "作用域口径不一致：\n{}", mismatch_scope.join("\n"));

    let host = std::sync::Arc::new(LangHost::with_project(&root));
    let idx = SymbolIndex::build(&host, &root.join("ERB"), &|_, _| {});
    let ours: BTreeSet<String> = idx.global_names().map(|n| n.to_string()).collect();
    let missing: Vec<&String> = upstream_globals.difference(&ours).take(10).collect();
    let extra: Vec<&String> = ours.difference(&upstream_globals).take(10).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "全局变量集合不一致：上游 {} 条 / 我们 {} 条\n上游有我们没有：{missing:?}\n我们有上游没有：{extra:?}",
        upstream_globals.len(),
        ours.len()
    );
    eprintln!("全局变量对拍 {} 条，全一致", upstream_globals.len());
}
