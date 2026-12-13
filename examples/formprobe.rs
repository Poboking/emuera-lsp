//! 判据验证探针 3：两项候选诊断在真语料上到底误报多少。
//!
//! 候选 A：**FORM 串校验** —— 对 `PRINTFORM` 族语句的实参跑编译器的
//!         `analyse_formatted_string(FormEnd::EoL, false)`（上游 `args.rs:505` 同口径），
//!         能抓住「FORM 串里引号/花括号没闭合」这类最常见的手误。
//! 候选 B：**重复 `@` 定义** —— 全语料按大小写不敏感统计同名函数标签。
//!
//! 判据：语料本身是可编译程序，所以任何一条命中都必须逐条核实是「语料真错」还是「我们误报」。
//! 只有能证明零误报的候选才许接进 `analyze`。
//!
//! 用法：cargo run --release --example formprobe -- <游戏根> [抽样文件数]
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use erbcc_lang::lexer::{CharStream, ErbLexer, FormEnd, LineKind};
use erbcc_lang::logical::{split_lines, LogicalLineReader};
use erbcc_lang::stmt::{FunctionTables, StmtParser};

fn walk(root: &std::path::Path, out: &mut Vec<PathBuf>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if matches!(
                p.extension().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
                Some("erb") | Some("erh")
            ) {
                out.push(p);
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = PathBuf::from(args.first().cloned().unwrap_or_else(|| ".".into()));
    let limit: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(400);

    let tables = erbcc_lang::embedded::functables();
    let (flags, _) = erbcc_lang::config::SystemLexerFlags::from_game_root(&root);
    let mut cfg = erbcc_lang::lexer::LexerConfig::from_system(flags);
    let _ = erbcc_lang::config::attach_erh_macros(&mut cfg, &root.join("ERB"));
    let macros: Vec<String> = cfg.macros.keys().cloned().collect();
    let mut rename = erbcc_lang::scan::rename_dict(
        &root.join("CSV").join("_Rename.csv").to_string_lossy(),
    )
    .unwrap_or_default();
    rename.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut files = Vec::new();
    walk(&root.join("ERB"), &mut files);
    files.sort();

    // 全项目 #FUNCTION / @ 名（语句解析器的用户方法表）
    let mut user_methods = std::collections::BTreeSet::new();
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        for line in text.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix("#FUNCTION") {
                let name = rest.trim().split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or("");
                if !name.is_empty() {
                    user_methods.insert(name.to_ascii_uppercase());
                }
            }
        }
    }

    let lexer = ErbLexer::new(cfg.clone());
    let parser = StmtParser::new(tables)
        .with_user_methods(&user_methods)
        .with_lexer_config(cfg.clone());

    let step = (files.len() / limit.max(1)).max(1);
    let sample: Vec<&PathBuf> = files.iter().step_by(step).take(limit).collect();

    // ---- 候选 A：FORM 串校验 ----
    let mut form_lines = 0usize;
    let mut form_errs = 0usize;
    let mut form_samples: Vec<String> = Vec::new();
    // ---- 候选 B：重复 @ 定义（只统计抽样内，另算全量）----
    let mut def_count: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut all_def_count: BTreeMap<String, Vec<String>> = BTreeMap::new();

    let t0 = Instant::now();
    for (idx, p) in sample.iter().enumerate() {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        let mut r = LogicalLineReader::with_config(
            split_lines(&text),
            &p.to_string_lossy(),
            cfg.clone(),
            macros.clone(),
        );
        while let Ok(Some(line)) = r.read_logical_line() {
            let content = {
                let mut s = line.content.clone();
                for (k, v) in &rename {
                    if s.contains(k.as_str()) {
                        s = s.replace(k.as_str(), v.as_str());
                    }
                }
                s
            };
            if line.kind == LineKind::FunctionLabel {
                let name: String = content
                    .trim_start_matches('@')
                    .chars()
                    .take_while(|c| !erbcc_lang::lexer::is_identifier_terminator(*c))
                    .collect();
                if !name.is_empty() {
                    def_count
                        .entry(name.to_ascii_uppercase())
                        .or_default()
                        .push(format!("{}:{}", file_name(p), line.line_no + 1));
                }
            }
            if line.kind != LineKind::Code {
                continue;
            }
            let Ok(rec) = parser.parse_code_line(&content, line.line_no) else { continue };
            let Some(row) = tables.code_of(&rec.code) else { continue };
            // 与 lex.rs 的闸同口径：`FORM_STR_NULLABLE` = 实参是 FORM 字面量。
            let is_form = row
                .print_spec
                .as_ref()
                .map(|s| s.arg_type == "FORM_STR_NULLABLE")
                .unwrap_or(false)
                || row.arg_type == "FORM_STR_NULLABLE";
            if !is_form || rec.arg_text.is_empty() {
                continue;
            }
            form_lines += 1;
            let mut st = CharStream::new(&rec.arg_text);
            if let Err(e) = lexer.analyse_formatted_string(&mut st, FormEnd::EoL, false, line.line_no) {
                form_errs += 1;
                if form_samples.len() < 12 {
                    form_samples.push(format!(
                        "{}:{} [{}] {} · {}",
                        file_name(p),
                        e.line_no + 1,
                        rec.code,
                        e.message.chars().take(50).collect::<String>(),
                        rec.arg_text.chars().take(50).collect::<String>()
                    ));
                }
            }
            let _ = idx;
        }
    }
    let dt = t0.elapsed();

    // 全量重复定义统计（只扫 @ 行，便宜）
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        for (i, line) in text.lines().enumerate() {
            let t = line.trim_start();
            let Some(rest) = t.strip_prefix('@') else { continue };
            let name: String = rest
                .chars()
                .take_while(|c| !erbcc_lang::lexer::is_identifier_terminator(*c))
                .collect();
            if name.is_empty() {
                continue;
            }
            all_def_count
                .entry(name.to_ascii_uppercase())
                .or_default()
                .push(format!("{}:{}", file_name(p), i + 1));
        }
    }

    let dup_sample = def_count.iter().filter(|(_, v)| v.len() > 1).count();
    let dup_all = all_def_count.iter().filter(|(_, v)| v.len() > 1).count();
    let dup_examples: Vec<String> = all_def_count
        .iter()
        .filter(|(_, v)| v.len() > 1)
        .take(5)
        .map(|(k, v)| format!("{k} × {} → {}", v.len(), v.iter().take(3).cloned().collect::<Vec<_>>().join(", ")))
        .collect();

    println!(
        "抽样 {} / 全量 {} 文件\n\
         [A] FORM 族语句 {} 条，FORM 串校验报错 {} 条（{:.1} ms）\n\
         [B] 抽样内重复 @ 名 {} 个；全量重复 @ 名 {} 个",
        sample.len(),
        files.len(),
        form_lines,
        form_errs,
        dt.as_secs_f64() * 1000.0,
        dup_sample,
        dup_all
    );
    if !form_samples.is_empty() {
        println!("\n[A] 报错样例：");
        for s in form_samples {
            println!("  {s}");
        }
    }
    if !dup_examples.is_empty() {
        println!("\n[B] 重复定义样例：");
        for s in dup_examples {
            println!("  {s}");
        }
    }
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}
