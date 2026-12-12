//! 判据验证探针 2：在语句解析之上叠「表达式解析」能否保持零误报。
//!
//! 三档（同一批语料文件）：
//!   stmt        —— `StmtParser::parse_logical_line`（语句级）
//!   stmt+expr   —— 再加 `expr::parse_arg_text_with`（表达式级，能抓未闭合字符串之类）
//!   old         —— 旧原型口径（逐物理行 `analyse(flag::NONE)`）
//!
//! 用法：cargo run --release --example parity2 -- <游戏根> [抽样文件数]
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Instant;

use erbcc_rs::lexer::{flag, CharStream, ErbLexer, LexEnd};
use erbcc_rs::logical::{split_lines, LogicalLineReader};
use erbcc_rs::stmt::{FunctionTables, StmtParser};

fn tables() -> FunctionTables {
    FunctionTables::from_tsv(include_str!(
        "../../eratw-安卓移植计划/eratw-android/tools/erbcc-rs/tests/data/funcodes.tsv"
    ))
    .expect("funcodes.tsv")
}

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

fn apply_rename(mut s: String, dic: &[(String, String)]) -> String {
    if !s.contains("[[") {
        return s;
    }
    for (k, v) in dic {
        if s.contains(k.as_str()) {
            s = s.replace(k.as_str(), v.as_str());
        }
    }
    s
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let game_root = PathBuf::from(args.first().cloned().unwrap_or_else(|| ".".into()));
    let limit: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(400);

    let tables = tables();
    let (sys_flags, _w) = erbcc_rs::config::SystemLexerFlags::from_game_root(&game_root);
    let mut cfg = erbcc_rs::lexer::LexerConfig::from_system(sys_flags);
    let _erh = erbcc_rs::config::attach_erh_macros(&mut cfg, &game_root.join("ERB")).expect("ERH 宏表");
    let macros: Vec<String> = cfg.macros.keys().cloned().collect();
    let mut rename = erbcc_rs::scan::rename_dict(
        &game_root.join("CSV").join("_Rename.csv").to_string_lossy(),
    )
    .unwrap_or_default();
    rename.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut files = Vec::new();
    walk(&game_root.join("ERB"), &mut files);
    files.sort();
    let step = (files.len() / limit.max(1)).max(1);
    let sample: Vec<_> = files.iter().step_by(step).take(limit).collect();

    let mut user_methods: BTreeSet<String> = BTreeSet::new();
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_rs::logical::decode_bytes(&bytes);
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
    let parser = StmtParser::new(&tables).with_user_methods(&user_methods).with_lexer_config(cfg.clone());
    let loose = erbcc_rs::expr::LooseTables::from_tables(&tables);

    let (mut n_stmt, mut n_expr, mut n_old) = (0usize, 0usize, 0usize);
    let (mut files_stmt, mut files_expr, mut files_old) = (0usize, 0usize, 0usize);
    let mut t_expr = 0u128;
    let mut t_stmt = 0u128;
    let mut samples: Vec<String> = Vec::new();
    let mut kinds: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut lx_kinds: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut lx_total = 0usize;
    let mut lx_unclosed = 0usize;
    let mut lx_samples: Vec<String> = Vec::new();

    for p in &sample {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_rs::logical::decode_bytes(&bytes);

        let mut old = 0usize;
        for (i, raw) in text.lines().enumerate() {
            let l = raw.strip_suffix('\r').unwrap_or(raw);
            let mut st = CharStream::new(l);
            if lexer.analyse(&mut st, LexEnd::EoL, flag::NONE, i as i32 + 1).is_err() {
                old += 1;
            }
        }
        n_old += old;
        if old > 0 {
            files_old += 1;
        }

        let mut r = LogicalLineReader::with_config(
            split_lines(&text),
            &p.to_string_lossy(),
            cfg.clone(),
            macros.clone(),
        );
        let mut stmt_errs = 0usize;
        let mut expr_errs = 0usize;
        loop {
            match r.read_logical_line() {
                Ok(Some(line)) => {
                    let content = apply_rename(line.content.clone(), &rename);
                    let t0 = Instant::now();
                    let rec = match parser.parse_logical_line(&content, line.kind, line.line_no) {
                        Ok(rec) => Some(rec),
                        Err(_) => {
                            stmt_errs += 1;
                            None
                        }
                    };
                    t_stmt += t0.elapsed().as_micros();
                    // 4) 逻辑行原地词法（ASSIGNMENT + 单引号串），只看「字符串未闭合」这一类
                    {
                        let mut st2 = CharStream::new(&content);
                        match lexer.analyse(
                            &mut st2,
                            LexEnd::EoL,
                            flag::ASSIGNMENT | flag::SINGLE_QUOTATION_STR,
                            line.line_no,
                        ) {
                            Ok(_) => {}
                            Err(e) => {
                                lx_total += 1;
                                let k: String = e.message.chars().take(24).collect();
                                *lx_kinds.entry(k.clone()).or_insert(0) += 1;
                                if e.message.contains("閉じられて") {
                                    lx_unclosed += 1;
                                    if lx_samples.len() < 8 {
                                        lx_samples.push(format!(
                                            "  {} L{} {} · {}",
                                            p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                                            e.line_no + 1,
                                            e.message.chars().take(40).collect::<String>(),
                                            content.chars().take(50).collect::<String>()
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    if let Some(rec) = rec {
                        if !rec.arg_text.is_empty() {
                            let t1 = Instant::now();
                            if let Err(e) = erbcc_rs::expr::parse_arg_text_with(
                                &rec.arg_text,
                                line.line_no,
                                &loose,
                                &cfg,
                            ) {
                                expr_errs += 1;
                                let key: String = e.message.chars().take(28).collect();
                                *kinds.entry(key.clone()).or_insert(0) += 1;
                                if samples.len() < 12 {
                                    samples.push(format!(
                                        "  {} L{} [{}] {} · {}",
                                        p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                                        e.line + 1,
                                        rec.class,
                                        e.message.chars().take(60).collect::<String>(),
                                        rec.arg_text.chars().take(40).collect::<String>()
                                    ));
                                }
                            }
                            t_expr += t1.elapsed().as_micros();
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    stmt_errs += 1;
                }
            }
        }
        n_stmt += stmt_errs;
        n_expr += expr_errs;
        if stmt_errs > 0 {
            files_stmt += 1;
        }
        if stmt_errs + expr_errs > 0 {
            files_expr += 1;
        }
    }

    println!(
        "抽样 {} 文件\n\
         [旧口径]        报错={} 文件={}\n\
         [语句级]        报错={} 文件={}  解析耗时={} ms\n\
         [语句+表达式]   报错={} 文件={}  表达式耗时={} ms",
        sample.len(),
        n_old,
        files_old,
        n_stmt,
        files_stmt,
        t_stmt / 1000,
        n_stmt + n_expr,
        files_expr,
        t_expr / 1000
    );
    println!("[逻辑行词法] 报错={}  其中「未闭合字符串」={}", lx_total, lx_unclosed);
    for s in &lx_samples {
        println!("{s}");
    }
    let mut lx_top: Vec<(String, usize)> = lx_kinds.into_iter().collect();
    lx_top.sort_by(|a, b| b.1.cmp(&a.1));
    for (k, v) in lx_top.iter().take(8) {
        println!("  lex {v:>5}  {k}");
    }
    if !kinds.is_empty() {
        println!("\n表达式错误分布（按文案前 28 字）：");
        for (k, v) in kinds.iter() {
            println!("  {v:>5}  {k}");
        }
    }
    if !samples.is_empty() {
        println!("\n样例：");
        for s in samples {
            println!("{s}");
        }
    }
}
