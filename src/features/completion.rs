//! 补全与签名帮助。
//!
//! 位置门（照抄上一版做对的那部分，并补齐它没做的）：
//! - 字符串字面量内 → 不补；
//! - 行首（光标前只有空白）→ 语句位：指令 + 用户函数 + 变量族头 + 局部变量；
//! - 表达式位 → 局部变量 + 用户函数 + 内建函数 + 变量族头；
//! - `#` 之后 → `#` 指令；
//! - `@` 之后 → 只有用户函数；
//! - `FAMILY:` 之后 → 该项目 CSV 里该族的关键字（项目上下文真值，不猜）。
//!
//! 与服务端量的关系：候选**在服务端就按已输入前缀过滤**（不是把 669 条全塞给客户端），
//! 因此每条都能带 detail 而不炸包体；`sort_text` 给类别序，`filter_text` 保名字匹配。

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionList, CompletionResponse, Position,
    SignatureHelp, SignatureInformation, ParameterInformation, Documentation, MarkupContent,
    MarkupKind,
};

use crate::features::Ctx;
use crate::lang::lex::DefKind;
use crate::lang::tables;

/// `#` 指令全集（ERB 头部/函数头声明）。顺序即补全顺序。
const SHARP_DIRECTIVES: &[(&str, &str)] = &[
    ("#DIM", "整数变量声明"),
    ("#DIMS", "字符串变量声明"),
    ("#DIMR", "整数系列变量（自动成长）"),
    ("#DIMSR", "字符串系列变量（自动成长）"),
    ("#FUNCTION", "函数原型（带形参名）"),
    ("#FUNCTIONS", "字符串返回函数原型"),
    ("#FUNCTIONR", "系列返回值函数原型"),
    ("#FUNCTIONSR", "字符串系列返回函数原型"),
    ("#DEFINE", "编译期宏"),
    ("#GLOBAL", "全局变量声明"),
    ("#GLOBALS", "全局字符串变量声明"),
    ("#SAVEDATA", "存档变量声明"),
    ("#SAVEDATAS", "存档字符串变量声明"),
    ("#LOCALSIZE", "局部变量容量"),
    ("#LOCALSSIZE", "局部字符串变量容量"),
    ("#SINGLE", "单精度浮点"),
    ("#LATER", "延后解析"),
    ("#PRIOR", "提前解析"),
    ("#ONLY", "仅本函数"),
];

/// 变量族头（与项目无关，任何 ERB 都成立）。
const FAMILY_HEADS: &[(&str, &str)] = &[
    ("FLAG", "整数标记"),
    ("TFLAG", "临时标记"),
    ("CFLAG", "角色标记（可用 CSV 关键字）"),
    ("CSTR", "角色字符串（可用 CSV 关键字）"),
    ("TALENT", "才能（可用 CSV 关键字）"),
    ("ABL", "能力（可用 CSV 关键字）"),
    ("EXP", "经验（可用 CSV 关键字）"),
    ("MARK", "刻印（可用 CSV 关键字）"),
    ("PALAM", "调教参数（可用 CSV 关键字）"),
    ("BASE", "基础值（可用 CSV 关键字）"),
    ("MAXBASE", "基础值上限"),
    ("ITEM", "所持物品（可用 CSV 关键字）"),
    ("SOURCE", "源（可用 CSV 关键字）"),
    ("EX", "经验值（可用 CSV 关键字）"),
    ("EQUIP", "装备栏"),
    ("TEQUIP", "临时装备栏"),
    ("TCVAR", "临时角色变量"),
    ("STAIN", "污渍（可用 CSV 关键字）"),
    ("SAVESTR", "存档字符串"),
    ("GLOBAL", "全局变量"),
    ("GLOBALS", "全局字符串"),
    ("LOCAL", "局部整数"),
    ("LOCALS", "局部字符串"),
    ("RESULT", "返回值"),
    ("RESULTS", "字符串返回值"),
    ("ARG", "实参"),
    ("ARGS", "字符串实参"),
    ("DAY", "日"),
    ("TIME", "时间"),
    ("MONEY", "所持金"),
];

pub fn completion(ctx: &Ctx, pos: Position) -> CompletionResponse {
    let items = collect(ctx, pos);
    CompletionResponse::List(CompletionList { is_incomplete: false, items })
}

fn collect(ctx: &Ctx, pos: Position) -> Vec<CompletionItem> {
    let Some(line) = ctx.doc.line(pos.line) else { return Vec::new() };
    let cursor = crate::text::utf16_to_byte(line, pos.character) as usize;
    if in_string(line, cursor) {
        return Vec::new();
    }

    // 已输入的词前缀（没有词就是空串）
    let span = crate::text::word_span(line, pos.character);
    let (prefix_start, prefix) = match span {
        Some((s, e)) if e >= cursor && s <= cursor => (&line[s..cursor], &line[s..cursor]),
        _ => ("", ""),
    };
    let _ = prefix_start;
    let prefix_upper = prefix.to_ascii_uppercase();

    let before = line[..prefix_start_offset(line, cursor, prefix)].trim_end();
    let prev_char = before.chars().next_back();

    let mut out: Vec<CompletionItem> = Vec::new();
    let matches = |name: &str| -> bool {
        prefix.is_empty() || name.to_ascii_uppercase().starts_with(&prefix_upper)
    };

    // 1) `#` 指令
    if prev_char == Some('#') {
        for (d, doc) in SHARP_DIRECTIVES {
            // `matches` 比的是补全标签（含 `#`），前缀里没有 `#`，先剥掉再比。
            if matches(d.trim_start_matches('#')) {
                out.push(item(d, CompletionItemKind::KEYWORD, (*doc).to_string(), "0", None));
            }
        }
        return finish(out);
    }

    // 2) `FAMILY:` 之后 → 项目关键字
    if prev_char == Some(':') {
        let family = before[..before.len().saturating_sub(1)].trim_end();
        let family = crate::text::word_at(family, family.chars().count() as u32).unwrap_or("");
        if let Some(entries) = ctx.host.keywords.entries(family) {
            for (name, idx) in entries {
                if matches(name) {
                    out.push(item(
                        name,
                        CompletionItemKind::VALUE,
                        format!("{family} 关键字 · 下标 {idx}"),
                        "0",
                        None,
                    ));
                }
            }
            return finish(out);
        }
        // 项目没装那张表：不猜，直接给空 —— 与「未注入 = 零候选」同一条纪律。
        return finish(out);
    }

    // 3) `@` 之后 → 只有用户函数
    if prev_char == Some('@') {
        push_user_functions(ctx, &mut out, &matches, "0");
        return finish(out);
    }

    let at_line_start = before.is_empty();
    let mut rank = 0u32;
    let mut next_rank = |n: &mut u32| -> String {
        let s = format!("{n}");
        *n += 1;
        s
    };

    if at_line_start {
        let r = next_rank(&mut rank);
        for a in tables::opcodes().aliases() {
            if matches(&a.name) {
                out.push(item(
                    &a.name,
                    CompletionItemKind::KEYWORD,
                    format!(
                        "指令 · opcode {} · variant {}（规范名 {}）",
                        a.opcode, a.variant, a.canonical
                    ),
                    &r,
                    None,
                ));
            }
        }
        let r = next_rank(&mut rank);
        push_user_functions(ctx, &mut out, &matches, &r);
        let r = next_rank(&mut rank);
        for (name, desc) in FAMILY_HEADS {
            if matches(name) {
                out.push(item(name, CompletionItemKind::VARIABLE, (*desc).to_string(), &r, None));
            }
        }
        let r = next_rank(&mut rank);
        push_local_vars(ctx, &mut out, &matches, &r);
        let r = next_rank(&mut rank);
        push_global_vars(ctx, &mut out, &matches, &r);
        // 行首也允许 `#` 开头的声明行
        if prefix.is_empty() {
            for (d, doc) in SHARP_DIRECTIVES {
                out.push(item(d, CompletionItemKind::KEYWORD, (*doc).to_string(), "9", None));
            }
        }
        return finish(out);
    }

    // 4) 表达式位
    let r = next_rank(&mut rank);
    push_local_vars(ctx, &mut out, &matches, &r);
    let r = next_rank(&mut rank);
    push_global_vars(ctx, &mut out, &matches, &r);
    let r = next_rank(&mut rank);
    push_user_functions(ctx, &mut out, &matches, &r);
    let r = next_rank(&mut rank);
    for row in tables::builtins().rows() {
        if row.placeholder || !matches(&row.name) {
            continue;
        }
        out.push(item(
            &row.name,
            CompletionItemKind::FUNCTION,
            format!(
                "内建函数 · → {} · {} 参{}",
                row.ret_type,
                tables::arity_text(row.min_args, row.max_args),
                if row.needs_expr_args { " · 需未求值实参" } else { "" }
            ),
            &r,
            None,
        ));
    }
    let r = next_rank(&mut rank);
    for (name, desc) in FAMILY_HEADS {
        if matches(name) {
            out.push(item(name, CompletionItemKind::VARIABLE, (*desc).to_string(), &r, None));
        }
    }
    finish(out)
}

/// `prefix` 之前的字节位置（用于判断语境）。
fn prefix_start_offset(line: &str, cursor: usize, prefix: &str) -> usize {
    cursor.saturating_sub(prefix.len()).min(line.len())
}

/// 项目级 `#DIM`（文件级声明 = 全局变量）：跨文件可见，是 ERB 里最容易记错名字的一类。
fn push_global_vars(ctx: &Ctx, out: &mut Vec<CompletionItem>, matches: &impl Fn(&str) -> bool, rank: &str) {
    for name in ctx.index.global_names() {
        if !matches(name) {
            continue;
        }
        let detail = ctx
            .index
            .globals(&name.to_ascii_uppercase())
            .first()
            .map(|(u, d)| format!("全局变量 · #DIM 于 {}:{}", short_path(u), d.decl_line + 1))
            .unwrap_or_else(|| "全局变量".to_string());
        out.push(item(name, CompletionItemKind::VARIABLE, detail, rank, None));
    }
}

fn push_local_vars(ctx: &Ctx, out: &mut Vec<CompletionItem>, matches: &impl Fn(&str) -> bool, rank: &str) {
    for d in ctx.analysis.variables() {
        if matches(&d.name) {
            out.push(item(
                &d.name,
                CompletionItemKind::VARIABLE,
                format!("#DIM 声明 · 第 {} 行", d.decl_line + 1),
                rank,
                None,
            ));
        }
    }
}

fn push_user_functions(ctx: &Ctx, out: &mut Vec<CompletionItem>, matches: &impl Fn(&str) -> bool, rank: &str) {
    // 当前文件优先（含形参名），再补项目里其它文件的定义。
    let mut seen: rustc_hash::FxHashSet<String> = Default::default();
    for d in ctx.analysis.defs.iter() {
        if !matches(&d.name) || !seen.insert(d.name.to_ascii_uppercase()) {
            continue;
        }
        match d.kind {
            DefKind::Function | DefKind::FunctionProto => out.push(item(
                &d.name,
                CompletionItemKind::FUNCTION,
                prototype_text(d),
                rank,
                None,
            )),
            _ => {}
        }
    }
    let mut names: Vec<&str> = ctx
        .index
        .user_methods()
        .iter()
        .map(|s| s.as_str())
        .filter(|n| matches(n.clone()) && seen.insert((*n).to_string()))
        .collect();
    names.sort_unstable();
    for n in names {
        let detail = ctx
            .index
            .definitions(n)
            .first()
            .map(|(u, d)| format!("{} · {}", prototype_text(d), short_path(u)))
            .unwrap_or_else(|| "#FUNCTION".to_string());
        out.push(item(n, CompletionItemKind::FUNCTION, detail, rank, None));
    }
}

fn prototype_text(d: &crate::lang::lex::Definition) -> String {
    if d.params.is_empty() {
        format!("@{} · 无原型形参", d.name)
    } else {
        format!("@{}({})", d.name, d.params.join(", "))
    }
}

fn short_path(u: &lsp_types::Url) -> String {
    let p = u.path();
    p.rsplit('/').take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("/")
}

fn item(
    label: &str,
    kind: CompletionItemKind,
    detail: String,
    rank: &str,
    insert: Option<String>,
) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail: Some(detail),
        sort_text: Some(format!("{rank}{label}")),
        filter_text: Some(label.to_string()),
        insert_text: insert,
        ..Default::default()
    }
}

/// 前缀已经过滤过了，`is_incomplete` 恒 false；这里只做去重与类别内排序。
fn finish(mut items: Vec<CompletionItem>) -> Vec<CompletionItem> {
    items.sort_by(|a, b| {
        a.sort_text
            .as_deref()
            .unwrap_or("")
            .cmp(b.sort_text.as_deref().unwrap_or(""))
    });
    items.dedup_by(|a, b| a.label == b.label);
    items
}

/// 光标是否在字符串字面量内（近似：数未闭合的 `"`，跳过 `;` 注释）。
fn in_string(line: &str, cursor: usize) -> bool {
    let mut open = false;
    let mut it = line[..cursor.min(line.len())].chars().peekable();
    while let Some(c) = it.next() {
        match c {
            ';' => return open, // 注释里不影响
            '"' => open = !open,
            '\\' => {
                it.next();
            }
            _ => {}
        }
    }
    open
}

// ---------------------------------------------------------------------------
// 签名帮助
// ---------------------------------------------------------------------------

pub fn signature_help(ctx: &Ctx, pos: Position) -> Option<SignatureHelp> {
    let line = ctx.doc.line(pos.line)?;
    let cursor = crate::text::utf16_to_byte(line, pos.character) as usize;
    let head = &line[..cursor.min(line.len())];

    // 找最内层未闭合的 '('，并取它前面的标识符
    let mut depth = 0i32;
    let mut open_at = None;
    for (i, c) in head.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => {
                if depth == 0 {
                    open_at = Some(i);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let open = open_at?;
    let name_end = open;
    let name: String = {
        let prefix = &head[..name_end];
        let trimmed = prefix.trim_end();
        let start = trimmed
            .char_indices()
            .rev()
            .take_while(|(_, c)| !erbcc_lang::lexer::is_identifier_terminator(*c))
            .last()
            .map(|(i, _)| i)
            .unwrap_or(trimmed.len());
        trimmed[start..].to_string()
    };
    if name.is_empty() {
        return None;
    }
    let active = active_parameter(&head[open + 1..]);

    let params: Vec<String> = if let Some(d) = ctx
        .analysis
        .defs
        .iter()
        .find(|d| d.name.eq_ignore_ascii_case(&name) && !d.params.is_empty())
    {
        d.params.clone()
    } else if let Some((_, d)) = ctx
        .index
        .definitions(&name.to_ascii_uppercase())
        .first()
        .map(|(u, d)| (u, d))
        .filter(|(_, d)| !d.params.is_empty())
    {
        d.params.clone()
    } else if let Some(row) = tables::builtins().get(&name.to_ascii_uppercase()) {
        let n = if row.max_args >= 0 { row.max_args } else { row.min_args.max(1) };
        (1..=n).map(|i| format!("arg{i}")).collect()
    } else {
        return None;
    };

    let label = format!("{name}({})", params.join(", "));
    let parameters: Vec<ParameterInformation> = params
        .iter()
        .map(|p| ParameterInformation { label: lsp_types::ParameterLabel::Simple(p.clone()), documentation: None })
        .collect();
    let signature = SignatureInformation {
        label,
        documentation: Some(Documentation::MarkupContent(MarkupContent {
            kind: MarkupKind::Markdown,
            value: format!("`{name}` · {} 个形参", params.len()),
        })),
        parameters: Some(parameters),
        active_parameter: Some(active),
    };
    Some(SignatureHelp {
        signatures: vec![signature],
        active_signature: Some(0),
        active_parameter: Some(active),
    })
}

fn active_parameter(after_open: &str) -> u32 {
    let mut depth = 0i32;
    let mut n = 0u32;
    let mut in_str = false;
    let mut prev = '\0';
    for c in after_open.chars() {
        if in_str {
            if c == '"' && prev != '\\' {
                in_str = false;
            }
            prev = c;
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => n += 1,
            _ => {}
        }
        prev = c;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Document;
    use crate::features::Ctx;
    use crate::lang::index::SymbolIndex;
    use crate::lang::lex::analyze;
    use crate::lang::LangHost;
    use lsp_types::Url;

    fn ctx_of(text: &str) -> (LangHost, SymbolIndex, Document, crate::lang::lex::FileAnalysis) {
        let host = LangHost::without_project();
        let index = SymbolIndex::empty();
        let doc = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), text.to_string());
        let a = analyze(&host, index.user_methods(), "t.erb", text);
        (host, index, doc, a)
    }

    fn labels(resp: CompletionResponse) -> Vec<String> {
        match resp {
            CompletionResponse::List(l) => l.items.into_iter().map(|i| i.label).collect(),
            CompletionResponse::Array(v) => v.into_iter().map(|i| i.label).collect(),
        }
    }

    #[test]
    fn line_start_offers_instructions_and_functions() {
        let (h, i, d, a) = ctx_of("@MY_FUNC\nRETURN\nPR");
        let c = Ctx::new(&h, &i, &d, &a);
        let got = labels(completion(&c, Position { line: 2, character: 2 }));
        assert!(got.contains(&"PRINT".to_string()), "{:?}", &got[..got.len().min(10)]);
        assert!(got.iter().all(|l| l.to_ascii_uppercase().starts_with("PR")));
    }

    #[test]
    fn expression_position_offers_builtins_only() {
        let (h, i, d, a) = ctx_of("X = AB");
        let c = Ctx::new(&h, &i, &d, &a);
        let got = labels(completion(&c, Position { line: 0, character: 6 }));
        assert!(got.contains(&"ABS".to_string()));
        assert!(!got.contains(&"PRINT".to_string()), "表达式位不该给指令");
    }

    #[test]
    fn sharp_context_offers_directives() {
        let (h, i, d, a) = ctx_of("#DI");
        let c = Ctx::new(&h, &i, &d, &a);
        let got = labels(completion(&c, Position { line: 0, character: 3 }));
        assert!(got.contains(&"#DIM".to_string()));
        assert_eq!(got.len(), 4, "{got:?}"); // #DIM / #DIMR / #DIMS / #DIMSR
    }

    #[test]
    fn inside_string_yields_nothing() {
        let (h, i, d, a) = ctx_of("PRINTL \"AB");
        let c = Ctx::new(&h, &i, &d, &a);
        assert!(labels(completion(&c, Position { line: 0, character: 9 })).is_empty());
    }

    #[test]
    fn local_dim_variables_are_offered() {
        let (h, i, d, a) = ctx_of("#DIM MY_COUNTER\nMY");
        let c = Ctx::new(&h, &i, &d, &a);
        let got = labels(completion(&c, Position { line: 1, character: 2 }));
        assert!(got.contains(&"MY_COUNTER".to_string()), "{got:?}");
    }

    #[test]
    fn user_functions_from_index_are_offered() {
        let host = LangHost::without_project();
        let mut index = SymbolIndex::empty();
        let other = analyze(&host, index.user_methods(), "o.erb", "@M_KOJO_REIMU\nRETURN\n");
        index.upsert(Url::parse("file:///o.erb").unwrap(), &other);
        let doc = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), "M_".to_string());
        let a = analyze(&host, index.user_methods(), "t.erb", "M_");
        let c = Ctx::new(&host, &index, &doc, &a);
        let got = labels(completion(&c, Position { line: 0, character: 2 }));
        assert!(got.contains(&"M_KOJO_REIMU".to_string()), "{got:?}");
    }

    #[test]
    fn signature_help_tracks_active_parameter() {
        let (h, i, d, a) = ctx_of("@ADD(a, b)\nRETURN a\nADD(1, ");
        let c = Ctx::new(&h, &i, &d, &a);
        let sh = signature_help(&c, Position { line: 2, character: 7 }).expect("sig");
        assert_eq!(sh.active_parameter, Some(1));
        assert_eq!(sh.signatures[0].label, "ADD(a, b)");
    }
}
