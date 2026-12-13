//! 判据验证探针 4：**未定义调用**在真语料上到底有多少。
//!
//! 候选：调用点（`CALL FOO` / `FOO(...)`）在「项目函数集 ∪ 内建函数/方法 ∪ 指令」里找不到 ⇒ 拼写错误。
//! 这是编辑器里最值钱的一类诊断（ERB 有 12 万个函数，名字打错编译器只在装载期才炸）。
//!
//! 判据：语料是可编译程序，所以任何一条命中要么是「语料真错（被其它机制兜住）」，要么是我们误报。
//! 只有零命中（或命中全是真错）才许接进 `analyze`。
//!
//! 用法：cargo run --release --example undefprobe -- <游戏根> [抽样文件数]
use std::collections::BTreeSet;
use std::path::PathBuf;

use emuera_lsp::lang::index::{collect_sources, SymbolIndex};
use emuera_lsp::lang::lex::{analyze, DefKind};
use emuera_lsp::lang::tables;
use emuera_lsp::lang::LangHost;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = PathBuf::from(args.first().cloned().unwrap_or_else(|| ".".into()));
    let limit: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(400);

    let host = LangHost::with_project(&root);
    let files = collect_sources(&root.join("ERB"));

    // 全项目：函数名 + 指令 + 内建函数/方法
    let mut funcs: BTreeSet<String> = BTreeSet::new();
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        for line in text.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix('@') {
                let name: String = rest
                    .chars()
                    .take_while(|c| !erbcc_lang::lexer::is_identifier_terminator(*c))
                    .collect();
                if !name.is_empty() {
                    funcs.insert(name.to_ascii_uppercase());
                }
            }
        }
    }
    let mut known: BTreeSet<String> = funcs.clone();
    for row in tables::builtins().rows() {
        known.insert(row.name.to_ascii_uppercase());
    }
    for m in tables::functables().method_names() {
        known.insert(m.to_ascii_uppercase());
    }
    for a in tables::opcodes().aliases() {
        known.insert(a.name.to_ascii_uppercase());
    }
    // 引擎/项目保留名：并非 ERB 里定义，但调用是合法的
    for extra in ["CALLNAME", "CSTR", "MASTERNAME", "NAME", "BASE", "RESULT"] {
        known.insert(extra.to_string());
    }

    let idx = SymbolIndex::build(&std::sync::Arc::new(LangHost::with_project(&root)), &root.join("ERB"), &|_, _| {});
    let methods = idx.user_methods().clone();

    let step = (files.len() / limit.max(1)).max(1);
    let sample: Vec<&PathBuf> = files.iter().step_by(step).take(limit).collect();

    let mut checked = 0usize;
    let mut missed = 0usize;
    let mut samples: Vec<String> = Vec::new();
    for p in &sample {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        let a = analyze(&host, &methods, &p.to_string_lossy(), &text);
        // 本文件里定义的 `$` 标签（跳转目标）
        let labels: BTreeSet<String> = a
            .defs
            .iter()
            .filter(|d| d.kind == DefKind::GotoLabel)
            .map(|d| d.name.to_ascii_uppercase())
            .collect();
        for c in &a.calls {
            checked += 1;
            let up = c.name.to_ascii_uppercase();
            let ok = if c.label_target {
                known.contains(&up) || labels.contains(&up)
            } else {
                known.contains(&up)
            };
            if !ok {
                missed += 1;
                if samples.len() < 25 {
                    samples.push(format!(
                        "{}:{} {}（{}）",
                        p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                        c.line + 1,
                        c.name,
                        if c.label_target { "跳转目标" } else { "调用" }
                    ));
                }
            }
        }
    }

    println!(
        "抽样 {} / 全量 {} 文件 · 函数集 {} 个\n检查调用点 {} 处 · 未定义 {} 处",
        sample.len(),
        files.len(),
        funcs.len(),
        checked,
        missed
    );
    for s in samples {
        println!("  {s}");
    }
}
