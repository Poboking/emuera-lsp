//! 设计验证探针：编译器同源语句解析器（erbcc `StmtParser`）能不能直接当 LSP 诊断判据。
//!
//! 三档对照（同一批语料文件）：
//!   lexical  —— 旧原型口径（逐物理行 `analyse(flag::NONE)`，已知 89% 误报）
//!   logical  —— 逻辑行读取器 + `analyse(flag::NONE)`（仍缺改名表/宏）
//!   compiler —— 逻辑行读取器 + 改名表 + `[IF]` 宏表 + `StmtParser::parse_logical_line`
//!
//! 用法：cargo run --release --example parity -- <游戏根> [抽样文件数]
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use erbcc_lang::lexer::{flag, CharStream, ErbLexer, LexEnd};
use erbcc_lang::logical::{split_lines, LogicalLineReader};
use erbcc_lang::stmt::{FunctionTables, StmtParser};

fn tables() -> FunctionTables {
    FunctionTables::from_tsv(include_str!(
        "../../eratw-安卓移植计划/eratw-android/tools/erbcc-rs/tests/data/funcodes.tsv"
    ))
    .expect("funcodes.tsv 随 erbcc-rs 仓库，必须可解析")
}

fn walk(root: &Path, out: &mut Vec<PathBuf>) {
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

/// `meta_build.rs::apply_rename` 同口径：键按键长降序，逐键全量替换。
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
    let (sys_flags, _warnings) = erbcc_lang::config::SystemLexerFlags::from_game_root(&game_root);
    let mut cfg = erbcc_lang::lexer::LexerConfig::from_system(sys_flags);
    let erh = erbcc_lang::config::attach_erh_macros(&mut cfg, &game_root.join("ERB")).expect("ERH 宏表");
    // `[IF 宏]` 的可用宏名 = ERH `#DEFINE` 表（装载期已归一）。
    let macros: Vec<String> = cfg.macros.keys().cloned().collect();
    let _ = erh.abort_note();
    let rename = erbcc_lang::scan::rename_dict(&game_root.join("CSV").join("_Rename.csv").to_string_lossy())
        .unwrap_or_default();
    let mut rename = rename;
    rename.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    println!(
        "funcodes: {} 语句码 / {} 变量族；改名表 {} 条；[IF] 宏名 {} 个；LexerConfig(full_space={}, debug={})",
        tables.codes().len(),
        tables.var_rows().len(),
        rename.len(),
        macros.len(),
        cfg.system_allow_full_space,
        cfg.debug_mode
    );

    let mut files = Vec::new();
    walk(&game_root.join("ERB"), &mut files);
    files.sort();
    let step = (files.len() / limit.max(1)).max(1);
    let sample: Vec<_> = files.iter().step_by(step).take(limit).collect();

    // 项目级 #FUNCTION / #DIM 名（编译器口径：用户方法表是项目级的）
    let mut user_methods: BTreeSet<String> = BTreeSet::new();
    for p in &files {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);
        for line in text.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix("#FUNCTION") {
                let name = rest.trim().split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or("");
                if !name.is_empty() {
                    user_methods.insert(name.to_string());
                }
            }
        }
    }
    println!("项目级 #FUNCTION 名: {}", user_methods.len());

    let lexer = ErbLexer::new(cfg.clone());
    let parser = StmtParser::new(&tables)
        .with_user_methods(&user_methods)
        .with_lexer_config(cfg.clone());

    let (mut t_old, mut t_comp) = (0u128, 0u128);
    let (mut n_old, mut n_log, mut n_comp) = (0usize, 0usize, 0usize);
    let (mut files_old, mut files_comp) = (0usize, 0usize);
    let mut worst: (u128, String) = (0, String::new());
    let mut samples: Vec<String> = Vec::new();

    for p in &sample {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let text = erbcc_lang::logical::decode_bytes(&bytes);

        let t0 = Instant::now();
        let mut old = 0usize;
        for (i, raw) in text.lines().enumerate() {
            let l = raw.strip_suffix('\r').unwrap_or(raw);
            let mut st = CharStream::new(l);
            if lexer.analyse(&mut st, LexEnd::EoL, flag::NONE, i as i32 + 1).is_err() {
                old += 1;
            }
        }
        t_old += t0.elapsed().as_micros();
        n_old += old;
        if old > 0 {
            files_old += 1;
        }

        let phys = split_lines(&text);
        let t1 = Instant::now();
        let mut r = LogicalLineReader::with_config(phys, &p.to_string_lossy(), cfg.clone(), macros.clone());
        let mut lex_errs = 0usize;
        let mut comp_errs = 0usize;
        let mut comp_msgs: Vec<String> = Vec::new();
        loop {
            match r.read_logical_line() {
                Ok(Some(line)) => {
                    let mut st = CharStream::new(&line.content);
                    if lexer.analyse(&mut st, LexEnd::EoL, flag::NONE, line.line_no).is_err() {
                        lex_errs += 1;
                    }
                    let content = apply_rename(line.content.clone(), &rename);
                    if let Err(e) = parser.parse_logical_line(&content, line.kind, line.line_no) {
                        comp_errs += 1;
                        if comp_msgs.len() < 2 {
                            comp_msgs.push(format!("L{}: {} [{}]", e.line + 1, e.message, e.name));
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    lex_errs += 1;
                    comp_errs += 1;
                    if comp_msgs.len() < 2 {
                        comp_msgs.push(format!("reader L{}: {}", e.line_no + 1, e.message));
                    }
                }
            }
        }
        let dt = t1.elapsed().as_micros();
        t_comp += dt;
        n_log += lex_errs;
        n_comp += comp_errs;
        if comp_errs > 0 {
            files_comp += 1;
            if samples.len() < 8 && !comp_msgs.is_empty() {
                samples.push(format!(
                    "  {}  旧={} 逻辑词法={} 编译器={}",
                    p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                    old,
                    lex_errs,
                    comp_errs
                ));
                for m in &comp_msgs {
                    samples.push(format!("      {m}"));
                }
            }
        }
        if dt > worst.0 {
            worst = (dt, p.to_string_lossy().to_string());
        }
    }

    println!(
        "\n抽样 {} 文件（语料共 {}）\n\
         [旧口径 物理行词法] 报错={} 有报错文件={}\n\
         [逻辑行词法]         报错={}\n\
         [编译器口径]         报错={} 有报错文件={}\n\
         耗时：旧={} ms / 新={} ms（单文件最慢 {} ms: {}）",
        sample.len(),
        files.len(),
        n_old,
        files_old,
        n_log,
        n_comp,
        files_comp,
        t_old / 1000,
        t_comp / 1000,
        worst.0 / 1000,
        worst.1.rsplit(['\\', '/']).next().unwrap_or("")
    );
    if !samples.is_empty() {
        println!("\n编译器口径报错样例：");
        for s in samples {
            println!("{s}");
        }
    }
}
