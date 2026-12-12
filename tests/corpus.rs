//! 语料回归闸 —— 拿真实语料当「必须零诊断」的黄金基准。
//!
//! 上一版最致命的问题（90% 误报）能活着发出去，就是因为**没有任何一条测试跑过真实语料**。
//! 这里把它钉死：抽样语料文件，逐个走与生产同一条 [`emuera_lsp::lang::lex::analyze`]，
//! 任何一条诊断都算红。
//!
//! 语料闸是环境变量门控的（`ERATW_GAMEDIR` 指向游戏根，例如
//! `C:/DSH/eratw-安卓移植计划/eraTW4.981-261116-EAGLOV3`）。没设变量时本测试**直接返回**，
//! 因此它不会在无业料的机器上假绿 —— README 里写明了要跑它就得显式给变量并看输出行。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use emuera_lsp::lang::index::collect_sources;
use emuera_lsp::lang::lex::analyze;
use emuera_lsp::lang::LangHost;

fn game_root() -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var("ERATW_GAMEDIR").ok()?);
    (root.join("ERB").is_dir() && root.join("CSV").is_dir()).then_some(root)
}

fn scan_function_names(files: &[PathBuf]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for p in files {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        for line in text.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix("#FUNCTION") {
                let name = rest.trim().split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or("");
                if !name.is_empty() {
                    out.insert(name.to_ascii_uppercase());
                }
            }
        }
    }
    out
}

/// 等距抽样（与 `examples/parity.rs` 同口径，保证两处读数可比）。
fn sample(files: &[PathBuf], limit: usize) -> Vec<&PathBuf> {
    let step = (files.len() / limit.max(1)).max(1);
    files.iter().step_by(step).take(limit).collect()
}

#[test]
fn corpus_sample_has_zero_diagnostics() {
    let Some(root) = game_root() else {
        eprintln!("跳过：未设置 ERATW_GAMEDIR（语料回归闸需要真实游戏根）");
        return;
    };
    let host = LangHost::with_project(&root);
    let files = collect_sources(&root.join("ERB"));
    assert!(files.len() > 1000, "语料文件数异常：{}", files.len());
    let methods = scan_function_names(&files);

    let mut bad: Vec<String> = Vec::new();
    let picks = sample(&files, 300);
    for p in &picks {
        let bytes = std::fs::read(p).expect("读语料文件");
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        let a = analyze(&host, &methods, &p.to_string_lossy(), &text);
        if !a.diags.is_empty() {
            let first = &a.diags[0];
            bad.push(format!(
                "{} L{}: {}",
                p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                first.line + 1,
                first.message
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "语料抽样里出现 {} 个「有诊断」的文件（应当是 0）：\n{}",
        bad.len(),
        bad.iter().take(10).cloned().collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn rename_dictionary_is_applied_before_parsing() {
    let Some(root) = game_root() else { return };
    let host = LangHost::with_project(&root);
    // 语料真实形态：`CFLAG:[[夢子]]`（17,600 处 `[[`）。装载改名表后必须与数字下标同效。
    let src = "@T\nCFLAG:[[夢子]] = 1\nRETURN\n";
    let a = analyze(&host, &BTreeSet::new(), "t.erb", src);
    assert!(a.diags.is_empty(), "{:?}", a.diags);
    // 同一个文件在没有项目上下文时会被词法器拒（`[[` 非法）—— 这条对比证明改名表是真在起作用。
    let bare = LangHost::without_project();
    let b = analyze(&bare, &BTreeSet::new(), "t.erb", src);
    assert!(!b.diags.is_empty(), "无项目上下文时 `[[` 应报错，实得 {:?}", b.diags);
}

#[test]
fn project_keyword_index_matches_corpus_size() {
    let Some(root) = game_root() else { return };
    let host = LangHost::with_project(&root);
    assert!(host.keywords.total() > 3000, "关键字表过小：{}", host.keywords.total());
    assert!(host.project.rename.len() > 1000);
    // ERD 用户变量关键字表（`SEMEN_MATRIX@2.ERD` 这类）必须装上，否则 `MY_TABLE:关键字` 补不出。
    assert!(host.keywords.erd_len() > 0, "语料里有 .erd，ERD 表不该为空");
    let erd_var = host
        .keywords
        .erd_dims_iter()
        .find(|((_, _), rows)| !rows.is_empty())
        .map(|((name, _), _)| name.clone())
        .expect("至少一张非空 ERD 表");
    let entries = host.keywords.entries(&erd_var).expect("ERD 补全视图");
    assert!(!entries.is_empty(), "ERD 表 {erd_var} 的补全视图为空");
}

/// 兜底：`collect_sources` 只认 `.erb/.erh`（大小写不敏感）。
#[test]
fn collect_sources_filters_extensions() {
    let dir = std::env::temp_dir().join(format!("emuera-lsp-src-{}", std::process::id()));
    let _ = std::fs::create_dir_all(dir.join("sub"));
    let mk = |p: &Path| std::fs::write(p, "PRINT 1\n").unwrap();
    mk(&dir.join("a.ERB"));
    mk(&dir.join("b.erb"));
    mk(&dir.join("sub/c.ERH"));
    mk(&dir.join("d.txt"));
    let files = collect_sources(&dir);
    let names: Vec<String> = files
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(names.iter().all(|n| !n.ends_with(".txt")));
    let _ = std::fs::remove_dir_all(&dir);
}
