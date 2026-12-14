//! 语料回归闸 —— 拿真实语料当「必须零诊断 + 位置模型必须完整」的黄金基准。
//!
//! 上一版最致命的问题（90% 误报）能活着发出去，就是因为**没有任何一条测试跑过真实语料**。
//! 这里钉两条，都走与生产同一条 [`emuera_lsp::lang::lex::analyze`]：
//!
//! 1. 抽样 300 个文件 ⇒ 必须零诊断（诊断判据不能用启发式）；
//! 2. 全量 4,517 个文件 ⇒ [`FileAnalysis::unmapped_lines`] 必须为 0
//!    （位置模型「逻辑行 offset → 物理行列」不允许在真实语料上悄悄降级）。
//!
//! 语料闸是环境变量门控的（`ERATW_GAMEDIR` 指向游戏根）。没设变量时本测试**直接返回**，
//! 因此它不会在无业料的机器上假绿 —— README 里写明了要跑它就得显式给变量并看输出行。

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use emuera_lsp::lang::index::{collect_sources, SymbolIndex};
use emuera_lsp::lang::lex::analyze_with_vars;
use emuera_lsp::lang::LangHost;

fn game_root() -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var("ERATW_GAMEDIR").ok()?);
    (root.join("ERB").is_dir() && root.join("CSV").is_dir()).then_some(root)
}

struct Fixture {
    root: PathBuf,
    host: Arc<LangHost>,
    /// 生产路径建出来的索引（方法表与真机一致）
    index: SymbolIndex,
}

/// 整个测试进程共用一份项目上下文 + 索引（build 一次 ~10 s，别让两条测试各建一遍）。
fn fixture() -> Option<&'static Fixture> {
    static F: OnceLock<Option<Fixture>> = OnceLock::new();
    F.get_or_init(|| {
        let root = game_root()?;
        let host = Arc::new(LangHost::with_project(&root));
        let index = SymbolIndex::build(&host, &root, &|_, _| {});
        Some(Fixture { root, host, index })
    })
    .as_ref()
}

/// 等距抽样（与 examples 里的口径一致，保证两处读数可比）。
fn sample(files: &[PathBuf], limit: usize) -> Vec<&PathBuf> {
    let step = (files.len() / limit.max(1)).max(1);
    files.iter().step_by(step).take(limit).collect()
}

#[test]
fn corpus_sample_has_zero_diagnostics() {
    let Some(f) = fixture() else {
        eprintln!("跳过：未设置 ERATW_GAMEDIR（语料回归闸需要真实游戏根）");
        return;
    };
    let files = collect_sources(&f.root.join("ERB"));
    assert!(files.len() > 1000, "语料文件数异常：{}", files.len());
    let methods = f.index.user_methods();

    let mut bad: Vec<String> = Vec::new();
    for p in sample(&files, 300) {
        let bytes = std::fs::read(p).expect("读语料文件");
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        let a = analyze_with_vars(&f.host, methods, f.index.user_vars(), &p.to_string_lossy(), &text);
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
fn corpus_position_model_never_degrades() {
    let Some(f) = fixture() else {
        eprintln!("跳过：未设置 ERATW_GAMEDIR（语料回归闸需要真实游戏根）");
        return;
    };
    let files = collect_sources(&f.root.join("ERB"));
    let methods = f.index.user_methods();
    let mut unmapped = 0usize;
    let mut merged_hits = 0usize;
    let mut defs = 0usize;
    let mut calls = 0usize;
    let mut worst: Vec<String> = Vec::new();
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        let a = analyze_with_vars(&f.host, methods, f.index.user_vars(), &p.to_string_lossy(), &text);
        unmapped += a.unmapped_lines;
        defs += a.defs.len();
        calls += a.calls.len();
        // 合并块里的符号必须落在「不是右花括号那一行」的物理行上
        for d in &a.defs {
            let lines: Vec<&str> = text.split('\n').collect();
            if let Some(l) = lines.get(d.decl_line as usize) {
                if l.trim() == "}" {
                    merged_hits += 1;
                    if worst.len() < 5 {
                        worst.push(format!(
                            "{}:{} {}",
                            p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                            d.decl_line + 1,
                            d.name
                        ));
                    }
                }
            }
        }
    }
    assert_eq!(unmapped, 0, "有 {unmapped} 条逻辑行的位置映射降级（位置模型失效）");
    assert!(defs > 100_000, "定义数异常：{defs}");
    assert!(calls > 10_000, "调用点数异常：{calls}");
    assert_eq!(
        merged_hits, 0,
        "有 {merged_hits} 个定义仍落在右花括号行上（合并块偏移没修好）：{:?}",
        worst
    );
    eprintln!("语料位置闸：{} 文件 · {} 定义 · {} 调用点 · unmapped=0", files.len(), defs, calls);
}
