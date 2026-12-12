//! 单文件分相耗时探针：定位「大文件为什么慢」。
//!
//! 用法：cargo run --release --example profile -- <单个 ERB 路径> [游戏根]
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Instant;

use erbcc_lang::logical::{split_lines, LogicalLineReader};
use emuera_lsp::lang::lex::tokenize;
use emuera_lsp::lang::LangHost;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = PathBuf::from(&args[0]);
    let root = PathBuf::from(
        args.get(1).cloned().unwrap_or_else(|| "C:/DSH/eratw-安卓移植计划/eraTW4.981-261116-EAGLOV3".into()),
    );
    let host = LangHost::with_project(&root);
    let bytes = std::fs::read(&file).expect("读文件");
    let text = erbcc_lang::logical::decode_bytes(&bytes);
    println!("文件 {} · {} 行 · {} KB", file.display(), text.lines().count(), bytes.len() / 1024);

    let phys = split_lines(&text);
    let methods: BTreeSet<String> = BTreeSet::new();
    let parser = host.parser(&methods);

    // (a) 只走逻辑行读取器
    let t = Instant::now();
    let mut n_lines = 0usize;
    let mut r = LogicalLineReader::with_config(
        phys.clone(),
        &file.to_string_lossy(),
        host.project.lexer.clone(),
        host.macros().to_vec(),
    );
    let mut collected: Vec<(String, i32)> = Vec::new();
    loop {
        match r.read_logical_line() {
            Ok(Some(l)) => {
                n_lines += 1;
                collected.push((l.content, l.line_no));
            }
            Ok(None) => break,
            Err(_) => {}
        }
    }
    let t_reader = t.elapsed();

    // (b) + 语句解析
    let t = Instant::now();
    let mut stmt_errs = 0usize;
    for (content, line_no) in &collected {
        if parser.parse_code_line(content, *line_no).is_err() {
            stmt_errs += 1;
        }
    }
    let t_stmt = t.elapsed();

    // (c) + 改名表
    let t = Instant::now();
    let mut renamed_chars = 0usize;
    for (content, _) in &collected {
        let r = host.apply_rename(content);
        renamed_chars += r.len();
    }
    let t_rename = t.elapsed();

    // (d) + 调用点分词
    let t = Instant::now();
    let mut toks = 0usize;
    for (content, _) in &collected {
        toks += tokenize(content).len();
    }
    let t_tok = t.elapsed();

    println!("逻辑行 {n_lines} 条（语句错误 {stmt_errs}）");
    println!("  (a) 读取器        {:>8.1} ms", t_reader.as_secs_f64() * 1000.0);
    println!("  (b) 语句解析      {:>8.1} ms", t_stmt.as_secs_f64() * 1000.0);
    println!("  (c) 改名表        {:>8.1} ms（{} 字符）", t_rename.as_secs_f64() * 1000.0, renamed_chars);
    println!("  (d) 分词          {:>8.1} ms（{toks} token）", t_tok.as_secs_f64() * 1000.0);

    // 端到端 analyze（内存热文本，3 次取最小）—— 这才是编辑器按键时的真实成本
    let mut best = u128::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        let a = emuera_lsp::lang::lex::analyze(&host, &methods, &file.to_string_lossy(), &text);
        let us = t.elapsed().as_micros();
        if us < best {
            best = us;
        }
        let _ = a;
    }
    println!("  端到端 analyze    {:>8.1} ms（热文本，{} 行）", best as f64 / 1000.0, text.lines().count());
}
