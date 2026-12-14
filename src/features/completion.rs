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
// 候选表的**内容**全在 `lang::tables`（预构建 + 按名字排序，配 `prefix_slice` 二分定位）。
// 本模块只决定「光标在这个位置该给哪几类、按什么次序」。

// 类别序（`sort_text` 前缀）：数字小的先出。
const R_STATEMENT: &str = "0";
const R_LOCAL_VAR: &str = "1";
const R_GLOBAL_VAR: &str = "2";
const R_USER_FUNC: &str = "3";
const R_BUILTIN: &str = "4";
const R_KEYWORD: &str = "6";
const R_SHARP: &str = "9";

/// 空前缀时**不倾倒**用户函数：全项目 12 万 `@` 函数，一次回 12 万条会让客户端卡死
/// （实测 52k 行文件上补全从 0.07 s 涨到 1.16 s、响应 126,836 条）。
/// 用户只要输入一个字符，就会走 `BTreeSet::range` 的二分区间。
const MAX_UNPREFIXED_FUNCS: usize = 0;
/// 有前缀时的上限：即使命中面很宽（如 `M_` 命中数万条），也只给前若干条。
const MAX_PREFIXED_FUNCS: usize = 400;
/// 全局变量/关键字表的兜底上限（数量级远小于函数，但同样是客户端侧负担）。
const MAX_VARS: usize = 200;
const MAX_KEYWORDS: usize = 500;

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

    // 已输入的词前缀（光标不在词上 ⇒ 空前缀）
    let (prefix_start, prefix) = match crate::text::word_span(line, pos.character) {
        Some((s, e)) if e >= cursor && s <= cursor => (s, &line[s..cursor]),
        _ => (cursor, ""),
    };
    let prefix_upper = prefix.to_ascii_uppercase();
    let before = line[..prefix_start].trim_end();
    let prev_char = before.chars().next_back();
    let mut out: Vec<CompletionItem> = Vec::new();

    // 1) `#` 之后：只给 `#` 指令（标签带 `#`，所以前缀也要带上）
    if prev_char == Some('#') {
        let want = format!("#{prefix_upper}");
        for (name, doc) in tables::prefix_pairs(tables::sharp_directives(), &want) {
            out.push(item(name, CompletionItemKind::KEYWORD, (*doc).to_string(), R_STATEMENT, None));
        }
        return finish(out);
    }

    // 2) `FAMILY:` 之后：该项目 CSV/ERD 里该族的关键字（没有表就空着，不猜）
    if prev_char == Some(':') {
        let family_head = &before[..before.len().saturating_sub(1)].trim_end();
        let family = crate::text::word_at(family_head, crate::text::utf16_len(family_head)).unwrap_or("");
        if let Some(entries) = ctx.host.keywords.entries(family) {
            for (name, idx) in entries.iter().take(MAX_KEYWORDS) {
                if prefix_upper.is_empty() || name.to_ascii_uppercase().starts_with(&prefix_upper) {
                    out.push(item(
                        name,
                        CompletionItemKind::VALUE,
                        format!("{family} 关键字 · 下标 {idx}"),
                        R_KEYWORD,
                        None,
                    ));
                }
            }
        }
        return finish(out);
    }

    // 3) `@` 之后：只给用户函数
    if prev_char == Some('@') {
        push_user_functions(ctx, &mut out, &prefix_upper, R_STATEMENT);
        return finish(out);
    }

    // 4) 行首（光标前只有空白）= 语句位；否则 = 表达式位
    if before.is_empty() {
        for (name, detail) in tables::prefix_slice(tables::alias_items(), &prefix_upper) {
            out.push(item(name, CompletionItemKind::KEYWORD, detail.clone(), R_STATEMENT, None));
        }
        push_user_functions(ctx, &mut out, &prefix_upper, R_LOCAL_VAR);
        for (name, desc) in tables::prefix_pairs(tables::family_items(), &prefix_upper) {
            out.push(item(name, CompletionItemKind::VARIABLE, (*desc).to_string(), R_GLOBAL_VAR, None));
        }
        push_local_vars(ctx, &mut out, &prefix_upper, R_USER_FUNC);
        push_global_vars(ctx, &mut out, &prefix_upper, R_BUILTIN);
        if prefix_upper.is_empty() {
            for (name, doc) in tables::sharp_directives() {
                out.push(item(name, CompletionItemKind::KEYWORD, (*doc).to_string(), R_SHARP, None));
            }
        }
        return finish(out);
    }

    // 表达式位：局部变量 → 全局变量 → 用户函数 → 内建函数 → 变量族头
    push_local_vars(ctx, &mut out, &prefix_upper, R_STATEMENT);
    push_global_vars(ctx, &mut out, &prefix_upper, R_LOCAL_VAR);
    push_user_functions(ctx, &mut out, &prefix_upper, R_GLOBAL_VAR);
    for (name, detail) in tables::prefix_slice(tables::builtin_items(), &prefix_upper) {
        out.push(item(name, CompletionItemKind::FUNCTION, detail.clone(), R_USER_FUNC, None));
    }
    for (name, desc) in tables::prefix_pairs(tables::family_items(), &prefix_upper) {
        out.push(item(name, CompletionItemKind::VARIABLE, (*desc).to_string(), R_BUILTIN, None));
    }
    finish(out)
}

/// 项目级 `#DIM`（文件级声明 = 全局变量）：数量远小于函数，线性过即可。
fn push_global_vars(ctx: &Ctx, out: &mut Vec<CompletionItem>, prefix_upper: &str, rank: &str) {
    // 先按前缀过滤再计上限：旧实现先 take(200) 再过滤，名字排在 200 之后的全局变量
    // 永远补不出来（前缀越靠后越明显）。
    for name in ctx.index.global_names().filter(|n| n.starts_with(prefix_upper)).take(MAX_VARS) {
        let detail = ctx
            .index
            .globals(&name.to_ascii_uppercase())
            .first()
            .map(|(u, d)| {
                format!(
                    "{} · 全局 · {}:{}",
                    crate::lang::vars::headline(d.dim, d.flags, &d.name, &[]),
                    short_path(u),
                    d.decl_line + 1
                )
            })
            .unwrap_or_else(|| "全局变量".to_string());
        out.push(item(name, CompletionItemKind::VARIABLE, detail, rank, None));
    }
}

/// 本函数内的 `#DIM` 局部变量。
fn push_local_vars(ctx: &Ctx, out: &mut Vec<CompletionItem>, prefix_upper: &str, rank: &str) {
    for d in ctx.analysis.variables() {
        if !d.name.to_ascii_uppercase().starts_with(prefix_upper) {
            continue;
        }
        out.push(item(
            &d.name,
            CompletionItemKind::VARIABLE,
            format!(
                "{} · 局部 · 第 {} 行",
                crate::lang::vars::headline(d.dim, d.flags, &d.name, &[]),
                d.decl_line + 1
            ),
            rank,
            None,
        ));
    }
}

/// 用户函数：本文件优先（带形参名），再取项目索引里的前缀区间（`BTreeSet::range`）。
fn push_user_functions(ctx: &Ctx, out: &mut Vec<CompletionItem>, prefix_upper: &str, rank: &str) {
    let mut seen: rustc_hash::FxHashSet<String> = Default::default();
    for d in ctx.analysis.defs.iter() {
        let up = d.name.to_ascii_uppercase();
        if !up.starts_with(prefix_upper) || !seen.insert(up) {
            continue;
        }
        if matches!(d.kind, DefKind::Function | DefKind::FunctionProto) {
            out.push(item(&d.name, CompletionItemKind::FUNCTION, prototype_text(d), rank, None));
        }
    }
    let budget = if prefix_upper.is_empty() { MAX_UNPREFIXED_FUNCS } else { MAX_PREFIXED_FUNCS };
    for name in ctx.index.labels_with_prefix(prefix_upper).take(budget) {
        if !seen.insert(name.clone()) {
            continue;
        }
        let detail = ctx
            .index
            .definitions(name)
            .first()
            .map(|(u, d)| format!("{} · {}", prototype_text(d), short_path(u)))
            .unwrap_or_else(|| "#FUNCTION".to_string());
        out.push(item(name, CompletionItemKind::FUNCTION, detail, rank, None));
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
