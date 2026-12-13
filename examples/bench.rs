//! 性能读数 —— 把「性能至上」落成可复现的数字，而不是形容词。
//!
//! 用法：
//!   cargo run --release --example bench -- <游戏根> [抽样文件数]
//!
//! 输出四组读数：
//! 1. 单文件分析（诊断 + 符号 + 调用点）的 p50/p95/max；
//! 2. 语义高亮整篇编码耗时（最慢文件）；
//! 3. 补全 / 悬停单次调用耗时；
//! 4. 全项目索引构建耗时（冷启动一次性成本）。
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use emuera_lsp::doc::Document;
use emuera_lsp::features::{completion, hover, semantic, Ctx};
use emuera_lsp::lang::index::collect_sources;
use emuera_lsp::lang::lex::analyze;
use emuera_lsp::lang::LangHost;
use lsp_types::{Position, Url};

fn pct(v: &[u128], p: f64) -> u128 {
    if v.is_empty() {
        return 0;
    }
    let idx = ((v.len() as f64 - 1.0) * p).round() as usize;
    v[idx]
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = PathBuf::from(args.first().cloned().unwrap_or_else(|| ".".into()));
    let sample_n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(300);

    let t0 = Instant::now();
    let host = Arc::new(LangHost::with_project(&root));
    let host_ms = t0.elapsed().as_millis();
    println!("[装载] 项目上下文（config/宏表/改名表/关键字表）: {host_ms} ms");
    println!("       {}", host.lexer_note());
    println!("       关键字 {} 条", host.keywords.total());

    let files = collect_sources(&root.join("ERB"));
    println!("[语料] {} 个 .erb/.erh", files.len());
    let methods: BTreeSet<String> = files
        .iter()
        .filter_map(|p| std::fs::read(p).ok())
        .flat_map(|b| {
            let t = erbcc_lang::logical::decode_bytes(&b);
            t.lines()
                .filter_map(|l| {
                    let t = l.trim_start();
                    t.strip_prefix("#FUNCTION").map(|r| {
                        r.trim().split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or("").to_string()
                    })
                })
                .collect::<Vec<_>>()
        })
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_uppercase())
        .collect();

    let step = (files.len() / sample_n.max(1)).max(1);
    let picks: Vec<&PathBuf> = files.iter().step_by(step).take(sample_n).collect();

    // 1) 单文件分析
    let mut times: Vec<u128> = Vec::with_capacity(picks.len());
    let mut worst: (u128, String, usize) = (0, String::new(), 0);
    for p in &picks {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        let lines = text.lines().count();
        let t = Instant::now();
        let _ = analyze(&host, &methods, &p.to_string_lossy(), &text);
        let us = t.elapsed().as_micros();
        if us > worst.0 {
            worst = (us, p.to_string_lossy().to_string(), lines);
        }
        times.push(us);
    }
    times.sort_unstable();
    let total: u128 = times.iter().sum();
    println!(
        "[分析] {} 文件 · 合计 {} ms · p50 {} µs · p95 {} µs · max {} µs（{} 行）",
        times.len(),
        total / 1000,
        pct(&times, 0.5),
        pct(&times, 0.95),
        worst.0,
        worst.2
    );
    println!("       最慢文件：{}", worst.1.rsplit(['\\', '/']).next().unwrap_or(""));

    // 2) 语义高亮（最慢文件整篇编码）
    let worst_path = PathBuf::from(&worst.1);
    if let Ok(bytes) = std::fs::read(&worst_path) {
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        let doc = Document::new(
            Url::from_file_path(&worst_path).unwrap_or_else(|_| Url::parse("file:///w.erb").unwrap()),
            1,
            "erb".into(),
            text.clone(),
        );
        let a = analyze(&host, &methods, &worst.1, &text);
        let index = emuera_lsp::lang::index::SymbolIndex::empty();
        let ctx = Ctx::new(&host, &index, &doc, &a);
        let t = Instant::now();
        let tokens = semantic::full(&ctx);
        println!(
            "[高亮] 最慢文件 {} 行 → {} 个 token，{} µs",
            doc.line_count(),
            tokens.data.len(),
            t.elapsed().as_micros()
        );

        // 3) 补全 / 悬停
        let mid = doc.line_count() / 2;
        let t = Instant::now();
        for _ in 0..20 {
            let _ = completion::completion(&ctx, Position { line: mid, character: 0 });
        }
        println!("[补全] 行首一次 {} µs（20 次均值）", t.elapsed().as_micros() / 20);
        let t = Instant::now();
        for _ in 0..20 {
            let _ = hover::hover(&ctx, Position { line: mid, character: 3 });
        }
        println!("[悬停] 一次 {} µs（20 次均值）", t.elapsed().as_micros() / 20);
    }

    // 4) 并行读盘（索引的物理下限：磁盘/杀软 per-file open 就是成本）
    {
        use rayon::prelude::*;
        let t = Instant::now();
        let bytes: usize = files
            .par_iter()
            .map(|p| std::fs::read(p).map(|b| b.len()).unwrap_or(0))
            .sum();
        println!(
            "[读盘] {} 文件 / {} MB · {} ms（rayon 线程 {}）",
            files.len(),
            bytes / 1_048_576,
            t.elapsed().as_millis(),
            rayon::current_num_threads()
        );
    }

    // 5) 全项目索引
    if std::env::var("BENCH_SKIP_INDEX").is_ok() {
        println!("[索引] 跳过（BENCH_SKIP_INDEX）");
        return;
    }
    let t = Instant::now();
    let idx = emuera_lsp::lang::index::SymbolIndex::build(&host, &root.join("ERB"), &|_, _| {});
    let stats = idx.stats();
    println!(
        "[索引] {} 文件 / {} 条定义 / {} 个用户函数 / {} 个全局变量 · {} ms",
        stats.files,
        stats.definitions,
        stats.user_methods,
        idx.global_names().count(),
        t.elapsed().as_millis()
    );
}
