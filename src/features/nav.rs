//! 导航与结构：定义、引用、重命名、文档符号、工作区符号、折叠、选择范围、高亮。
//!
//! 位置一律来自分析层折好的 (物理行, UTF-16 列) —— 本文件**不再**用行号去别的文件里找文本，
//! 因此不存在「索引行号 + 缓冲区文本」两套来源混算（那会让未保存编辑后的 rename 写坏文件）。
//!
//! 一个文件的位置只有一个权威来源：
//! - 当前文档 ⇒ ctx.analysis（缓冲区）；
//! - 其它文件 ⇒ 项目索引（该文件最近一次分析的结果）。
//! 索引在 didOpen/didSave 与每次去抖诊断后都会从缓冲区刷新，所以两者最多差一个去抖周期。

use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, CodeLens, DocumentHighlight,
    DocumentHighlightKind, DocumentSymbol, FoldingRange, FoldingRangeKind,
    GotoDefinitionResponse, Location, LocationLink, Position, PrepareRenameResponse, Range,
    SelectionRange, SymbolInformation, SymbolKind, TextEdit, Url, WorkspaceEdit,
};

use crate::features::Ctx;
use crate::lang::lex::{CallSite, DefKind, Definition};
use crate::text::word_at_bare;

/// 位置元组 → Range。
fn rng(line: u32, col: u32, end_col: u32) -> Range {
    Range {
        start: Position { line, character: col },
        end: Position { line, character: end_col.max(col) },
    }
}

fn def_range(d: &Definition) -> Range {
    rng(d.decl_line, d.col, d.end_col)
}

fn call_range(c: &CallSite) -> Range {
    rng(c.line, c.col, c.end_col)
}

/// 输出用 URI：索引里记了客户端拼写就用它（否则回包 URI 与客户端请求不一致，
/// 客户端可能为同一个文件再开一个编辑器）。
fn out_uri(ctx: &Ctx, uri: &Url) -> Url {
    ctx.index.display(&crate::lang::index::canon(uri))
}

/// 光标处实体的规整名（大写）与原文。
fn entity(ctx: &Ctx, pos: Position) -> Option<(String, String, (usize, usize))> {
    let line = ctx.doc.line(pos.line)?;
    let word = word_at_bare(line, pos.character)?;
    if word.is_empty() {
        return None;
    }
    let span = crate::text::word_span(line, pos.character)?;
    Some((word.to_ascii_uppercase(), word.to_string(), span))
}

/// 本文件里的定义（按名字，大小写不敏感）。
fn local_defs<'a>(ctx: &'a Ctx, name_upper: &str) -> Vec<&'a Definition> {
    ctx.analysis.defs.iter().filter(|d| d.name.to_ascii_uppercase() == name_upper).collect()
}

/// 本文件里的跳转标签 / 变量定义。
fn local_kind<'a>(ctx: &'a Ctx, up: &str, kinds: &[DefKind]) -> Option<&'a Definition> {
    ctx.analysis
        .defs
        .iter()
        .find(|d| kinds.contains(&d.kind) && d.name.to_ascii_uppercase() == up)
}

pub fn definition(ctx: &Ctx, pos: Position) -> Option<GotoDefinitionResponse> {
    let line = ctx.doc.line(pos.line)?;
    let (up, word, span) = entity(ctx, pos)?;
    let origin = crate::text::range_in_line(line, pos.line, span.0, span.1);

    // 1) $ 跳转标签：只在本文件
    if line[..span.0].trim_end().ends_with('$') {
        if let Some(d) = local_kind(ctx, &up, &[DefKind::GotoLabel]) {
            return Some(GotoDefinitionResponse::Scalar(Location {
                uri: ctx.doc.uri.clone(),
                range: def_range(d),
            }));
        }
    }

    // 2) 本文件 #DIM 变量
    if let Some(d) = ctx.analysis.variables().find(|d| d.name.eq_ignore_ascii_case(&word)) {
        return Some(GotoDefinitionResponse::Scalar(Location {
            uri: ctx.doc.uri.clone(),
            range: def_range(d),
        }));
    }

    // 2b) 项目级 #DIM（全局变量）
    if let Some((uri, d)) = ctx.index.globals(&up).first() {
        return Some(GotoDefinitionResponse::Scalar(Location {
            uri: out_uri(ctx, uri),
            range: def_range(d),
        }));
    }

    // 3) 全局函数：每个文件只给一处（优先 @ 实现，避免「原型 + 实现」两个目标）。
    //    当前文档的定义一律取缓冲区位置 —— 索引里的行号是上次保存时的，未保存编辑后会错行。
    let cur_key = crate::lang::index::canon(&ctx.doc.uri);
    let defs: Vec<(Url, Definition)> = {
        let mut v: Vec<(Url, Definition)> =
            ctx.index.definitions(&up).iter().cloned().filter(|(u, _)| crate::lang::index::canon(u) != cur_key).collect();
        for d in local_defs(ctx, &up) {
            if matches!(d.kind, DefKind::Function | DefKind::FunctionProto) {
                v.push((ctx.doc.uri.clone(), d.clone()));
            }
        }
        v
    };
    if !defs.is_empty() {
        let mut seen: Vec<Url> = Vec::new();
        let mut links: Vec<LocationLink> = Vec::new();
        for want_function in [true, false] {
            for (uri, d) in defs.iter() {
                let is_fn = d.kind == DefKind::Function;
                if is_fn != want_function {
                    continue;
                }
                let c = crate::lang::index::canon(uri);
                if seen.contains(&c) {
                    continue;
                }
                seen.push(c);
                links.push(LocationLink {
                    origin_selection_range: Some(origin),
                    target_uri: out_uri(ctx, uri),
                    target_range: def_range(d),
                    target_selection_range: def_range(d),
                });
            }
        }
        if !links.is_empty() {
            return Some(GotoDefinitionResponse::Link(links));
        }
    }

    None
}

/// 一个文件里的全部定义与调用点（当前文档走缓冲区，其余走索引）。
fn defs_of_file(ctx: &Ctx, uri: &Url) -> Vec<Definition> {
    if uri == &ctx.doc.uri {
        return ctx.analysis.defs.clone();
    }
    ctx.index.file(uri).map(|f| f.defs.clone()).unwrap_or_default()
}

fn calls_of_file(ctx: &Ctx, uri: &Url) -> Vec<CallSite> {
    if uri == &ctx.doc.uri {
        return ctx.analysis.calls.clone();
    }
    ctx.index.file(uri).map(|f| f.calls.clone()).unwrap_or_default()
}

pub fn references(ctx: &Ctx, pos: Position, include_declaration: bool) -> Vec<Location> {
    let Some((up, _, _)) = entity(ctx, pos) else { return Vec::new() };
    let mut out: Vec<Location> = Vec::new();
    let push = |uri: Url, range: Range, out: &mut Vec<Location>| {
        if !out.iter().any(|l| l.uri == uri && l.range == range) {
            out.push(Location { uri, range });
        }
    };

    if include_declaration {
        let cur_key = crate::lang::index::canon(&ctx.doc.uri);
        for (uri, d) in ctx.index.definitions(&up) {
            if crate::lang::index::canon(uri) == cur_key {
                continue;
            }
            push(out_uri(ctx, uri), def_range(d), &mut out);
        }
        for d in local_defs(ctx, &up) {
            if matches!(d.kind, DefKind::Function | DefKind::FunctionProto) {
                push(ctx.doc.uri.clone(), def_range(d), &mut out);
            }
        }
    }

    let cur_key = crate::lang::index::canon(&ctx.doc.uri);
    for (uri, c) in ctx.index.references(&up) {
        // 当前文档以缓冲区为准：索引可能还没被去抖刷新，留着旧行号/已删除的调用。
        if crate::lang::index::canon(&uri) == cur_key {
            continue;
        }
        push(out_uri(ctx, &uri), call_range(&c), &mut out);
    }
    // 当前文档里的引用（刚打开 / 刚改过）—— 与索引位置去重
    for c in calls_of_file(ctx, &ctx.doc.uri.clone()) {
        if c.name.to_ascii_uppercase() == up {
            push(ctx.doc.uri.clone(), call_range(&c), &mut out);
        }
    }
    out
}

pub fn document_highlight(ctx: &Ctx, pos: Position) -> Vec<DocumentHighlight> {
    let Some((up, _, _)) = entity(ctx, pos) else { return Vec::new() };
    let mut out = Vec::new();
    for c in calls_of_file(ctx, &ctx.doc.uri.clone()) {
        if c.name.to_ascii_uppercase() == up {
            out.push(DocumentHighlight { range: call_range(&c), kind: Some(DocumentHighlightKind::TEXT) });
        }
    }
    for d in local_defs(ctx, &up) {
        out.push(DocumentHighlight { range: def_range(d), kind: Some(DocumentHighlightKind::WRITE) });
    }
    out
}

/// 这个光标位置能不能改名 —— 与 rename 的实现**同一条件**，
/// 否则会「允许输入新名 → 回车 → 什么都不发生」（旧行为）。
fn renamable(ctx: &Ctx, up: &str) -> bool {
    if !ctx.index.definitions(up).is_empty() {
        return true;
    }
    local_defs(ctx, up)
        .into_iter()
        .any(|d| matches!(d.kind, DefKind::Function | DefKind::GotoLabel | DefKind::Variable))
}

pub fn prepare_rename(ctx: &Ctx, pos: Position) -> Option<PrepareRenameResponse> {
    let line = ctx.doc.line(pos.line)?;
    let (up, _, span) = entity(ctx, pos)?;
    if !renamable(ctx, &up) {
        return None;
    }
    Some(PrepareRenameResponse::Range(crate::text::range_in_line(line, pos.line, span.0, span.1)))
}

/// 重命名：改全局函数（索引）× 全项目调用点；#DIM 变量 / $ 标签只改本文件。
///
/// 拒绝两类：名字不合法、新名与已有实体重名（ERB 里重名是**静默语义劫持**，不该无声发生）。
pub fn rename(ctx: &Ctx, pos: Position, new_name: &str) -> Result<WorkspaceEdit, String> {
    if new_name.is_empty() || new_name.chars().any(|c| erbcc_lang::lexer::is_identifier_terminator(c)) {
        return Err(format!("{new_name} 不是合法标识符"));
    }
    let (up, word, _) = entity(ctx, pos).ok_or_else(|| "光标处没有可改名的实体".to_string())?;
    if !renamable(ctx, &up) {
        return Err(format!("{word} 不是本项目的函数/变量，无法改名"));
    }
    let new_up = new_name.to_ascii_uppercase();
    if new_up != up {
        let clash = ctx.index.known_name(&new_up)
            || !ctx.index.globals(&new_up).is_empty()
            || ctx.analysis.defs.iter().any(|d| d.name.to_ascii_uppercase() == new_up);
        if clash {
            return Err(format!("{new_name} 已被定义，改名会制造重名"));
        }
    }

    let mut changes: std::collections::HashMap<Url, Vec<TextEdit>> = Default::default();

    // 归一键：当前文档的所有位置必须来自缓冲区，索引里的行号一律不参与。
    let cur_key = crate::lang::index::canon(&ctx.doc.uri);
    let is_global = !ctx.index.definitions(&up).is_empty();
    if is_global {
        // 定义点多于一处（#FUNCTION 原型 + @ 实现）：两处都要改
        for (uri, d) in ctx.index.definitions(&up) {
            if crate::lang::index::canon(uri) == cur_key {
                continue;
            }
            changes
                .entry(out_uri(ctx, uri))
                .or_default()
                .push(TextEdit { range: def_range(d), new_text: new_name.to_string() });
        }
        // 调用点：每个文件只取一次来源（当前文档=缓冲区，其余=索引）
        let mut files: Vec<Url> = ctx.index.references(&up).into_iter().map(|(u, _)| u).collect();
        files.sort_by_key(|u| u.as_str().to_string());
        files.dedup();
        for uri in files {
            if crate::lang::index::canon(&uri) == cur_key {
                continue;
            }
            for c in calls_of_file(ctx, &uri) {
                if c.name.to_ascii_uppercase() == up {
                    changes
                        .entry(out_uri(ctx, &uri))
                        .or_default()
                        .push(TextEdit { range: call_range(&c), new_text: new_name.to_string() });
                }
            }
        }
    }

    // 当前文档：定义 + 调用点（$ 标签、#DIM 变量、索引未建时的函数都靠这条）
    for d in local_defs(ctx, &up) {
        if is_global && !matches!(d.kind, DefKind::Function | DefKind::FunctionProto) {
            continue;
        }
        changes
            .entry(ctx.doc.uri.clone())
            .or_default()
            .push(TextEdit { range: def_range(d), new_text: new_name.to_string() });
    }
    for c in calls_of_file(ctx, &ctx.doc.uri.clone()) {
        if c.name.to_ascii_uppercase() == up {
            changes
                .entry(ctx.doc.uri.clone())
                .or_default()
                .push(TextEdit { range: call_range(&c), new_text: new_name.to_string() });
        }
    }

    if changes.is_empty() {
        return Err(format!("{word} 没有可改的位置"));
    }
    for edits in changes.values_mut() {
        edits.sort_by_key(|e| (e.range.start.line, e.range.start.character));
        edits.dedup_by(|a, b| a.range == b.range);
    }
    Ok(WorkspaceEdit { changes: Some(changes), ..Default::default() })
}

/// 文档符号：@函数 为父，其后的 #DIM/#DEFINE 为子（ERB 的声明总是紧跟在函数头之后）。
pub fn document_symbols(ctx: &Ctx) -> Vec<DocumentSymbol> {
    let mut out: Vec<DocumentSymbol> = Vec::new();
    let mut children: Vec<DocumentSymbol> = Vec::new();
    let mut current: Option<usize> = None;

    let sym = |d: &Definition| {
        let (kind, detail) = match d.kind {
            DefKind::Function => (SymbolKind::FUNCTION, prototype(d)),
            DefKind::GotoLabel => (SymbolKind::KEY, format!("{}{}", "$", d.name)),
            DefKind::FunctionProto => (SymbolKind::INTERFACE, prototype(d)),
            DefKind::Variable => (SymbolKind::VARIABLE, format!("#DIM {}", d.name)),
            DefKind::Macro => (SymbolKind::CONSTANT, format!("#DEFINE {}", d.name)),
        };
        DocumentSymbol {
            name: d.name.clone(),
            detail: Some(detail),
            kind,
            tags: None,
            #[allow(deprecated)]
            deprecated: None,
            range: def_range(d),
            selection_range: def_range(d),
            children: None,
        }
    };

    for d in &ctx.analysis.defs {
        let s = sym(d);
        match d.kind {
            DefKind::Function => {
                if let Some(i) = current.take() {
                    out[i].children = Some(std::mem::take(&mut children));
                }
                out.push(s);
                current = Some(out.len() - 1);
            }
            DefKind::FunctionProto => {
                // 原型是同级声明，不承接后续 #DIM（否则 #DIM 会挂到原型下）
                if let Some(i) = current.take() {
                    out[i].children = Some(std::mem::take(&mut children));
                }
                out.push(s);
            }
            _ => {
                if current.is_some() {
                    children.push(s);
                } else {
                    out.push(s);
                }
            }
        }
    }
    if let Some(i) = current {
        out[i].children = Some(children);
    }
    out
}

fn prototype(d: &Definition) -> String {
    if d.params.is_empty() {
        format!("@{}", d.name)
    } else {
        format!("@{}({})", d.name, d.params.join(", "))
    }
}

fn symbol_kind(k: DefKind) -> SymbolKind {
    match k {
        DefKind::Function => SymbolKind::FUNCTION,
        DefKind::FunctionProto => SymbolKind::INTERFACE,
        DefKind::GotoLabel => SymbolKind::KEY,
        DefKind::Variable => SymbolKind::VARIABLE,
        DefKind::Macro => SymbolKind::CONSTANT,
    }
}

pub fn workspace_symbols(ctx: &Ctx, query: &str) -> Vec<SymbolInformation> {
    workspace_symbols_with_limit(ctx, query, 200)
}

/// 同 workspace_symbols，但让调用方定上限。
pub fn workspace_symbols_with_limit(ctx: &Ctx, query: &str, limit: usize) -> Vec<SymbolInformation> {
    let mut out = Vec::new();
    for (uri, d) in ctx.index.search(query, limit) {
        out.push(SymbolInformation {
            name: d.name.clone(),
            kind: symbol_kind(d.kind),
            tags: None,
            #[allow(deprecated)]
            deprecated: None,
            location: Location { uri: out_uri(ctx, &uri), range: def_range(&d) },
            container_name: Some(uri.path().rsplit('/').next().unwrap_or_default().to_string()),
        });
    }
    out
}

/// 折叠：函数体（@NAME → 下一个 @）、[SKIPSTART]..[SKIPEND]、连续注释块。
pub fn folding_ranges(ctx: &Ctx) -> Vec<FoldingRange> {
    let mut out = Vec::new();
    let count = ctx.doc.line_count();
    let mut func_start: Option<(u32, String)> = None;
    let mut skip_start: Option<u32> = None;
    let mut comment_start: Option<u32> = None;

    fn close_func(out: &mut Vec<FoldingRange>, start: u32, name: &str, end: u32) {
        if end > start + 1 {
            out.push(FoldingRange {
                start_line: start,
                start_character: None,
                end_line: end,
                end_character: None,
                kind: Some(FoldingRangeKind::Region),
                collapsed_text: Some(format!("@{} ...", name)),
            });
        }
    }

    for line_no in 0..count {
        let Some(text) = ctx.doc.line(line_no) else { continue };
        let t = text.trim_start();

        if let Some(s) = skip_start {
            if t.starts_with("[SKIPEND]") {
                out.push(FoldingRange {
                    start_line: s,
                    start_character: None,
                    end_line: line_no,
                    end_character: None,
                    kind: Some(FoldingRangeKind::Region),
                    collapsed_text: Some("[SKIPSTART] ... [SKIPEND]".into()),
                });
                skip_start = None;
            }
            continue;
        }
        if t.starts_with("[SKIPSTART]") {
            skip_start = Some(line_no);
            continue;
        }

        let is_comment = t.starts_with(';') && !t.is_empty();
        if is_comment {
            if comment_start.is_none() {
                comment_start = Some(line_no);
            }
        } else if let Some(s) = comment_start.take() {
            if line_no > s + 1 {
                out.push(FoldingRange {
                    start_line: s,
                    start_character: None,
                    end_line: line_no - 1,
                    end_character: None,
                    kind: Some(FoldingRangeKind::Comment),
                    collapsed_text: None,
                });
            }
        }

        // 只有 @ 行才闭合/开启函数区间（旧实现每遇到一个 # 行就重开一次，
        // 同一个函数会产出多个重叠区间）。
        if t.starts_with('@') {
            if let Some((start, name)) = func_start.take() {
                close_func(&mut out, start, &name, line_no.saturating_sub(1));
            }
            func_start = Some((line_no, t.trim_start_matches('@').to_string()));
        }
    }

    if let Some(s) = comment_start {
        // 走到这里说明注释块一直延续到文件最后一行（没有末尾空行来闭合它），
        // 末行就是 count - 1；旧实现按「末尾空行」减了两次，没换行的文件会漏掉最后一行。
        if count > s + 1 {
            out.push(FoldingRange {
                start_line: s,
                start_character: None,
                end_line: count - 1,
                end_character: None,
                kind: Some(FoldingRangeKind::Comment),
                collapsed_text: None,
            });
        }
    }
    if let Some((start, name)) = func_start {
        close_func(&mut out, start, &name, count.saturating_sub(1));
    }
    if let Some(s) = skip_start {
        // 与注释块 EOF 分支同口径：单行 skip 块（skip_start 在末行）不产出 start==end 的退化折叠。
        if count > s + 1 {
            out.push(FoldingRange {
                start_line: s,
                start_character: None,
                end_line: count - 1,
                end_character: None,
                kind: Some(FoldingRangeKind::Region),
                collapsed_text: Some("[SKIPSTART]".into()),
            });
        }
    }
    out
}

/// 选择范围：词 → 行 → 所在函数 → 全文（所在函数用**分析结果**，不用裸文本 @ 扫描）。
pub fn selection_range(ctx: &Ctx, pos: Position) -> Option<SelectionRange> {
    let line = ctx.doc.line(pos.line)?;
    let span = crate::text::word_span(line, pos.character);
    let word_range = span.map(|(s, e)| crate::text::range_in_line(line, pos.line, s, e));
    let line_range = Range {
        start: Position { line: pos.line, character: 0 },
        end: Position { line: pos.line, character: crate::text::utf16_len(line) },
    };

    let func_start = ctx
        .analysis
        .defs
        .iter()
        .filter(|d| d.kind == DefKind::Function && d.decl_line <= pos.line)
        .max_by_key(|d| d.decl_line)
        .map(|d| d.decl_line)
        .unwrap_or(0);
    let func_end = ctx
        .analysis
        .defs
        .iter()
        .filter(|d| d.kind == DefKind::Function && d.decl_line > pos.line)
        .map(|d| d.decl_line.saturating_sub(1))
        .min()
        .unwrap_or_else(|| ctx.doc.line_count().saturating_sub(1));
    let func_range = Range {
        start: Position { line: func_start, character: 0 },
        end: Position {
            line: func_end,
            character: crate::text::utf16_len(ctx.doc.line(func_end).unwrap_or("")),
        },
    };
    let last = ctx.doc.line_count().saturating_sub(1);
    let doc_range = Range {
        start: Position { line: 0, character: 0 },
        end: Position { line: last, character: crate::text::utf16_len(ctx.doc.line(last).unwrap_or("")) },
    };

    let mut sel = SelectionRange { range: doc_range, parent: None };
    if func_range != doc_range {
        sel = SelectionRange { range: func_range, parent: Some(Box::new(sel)) };
    }
    if line_range != func_range {
        sel = SelectionRange { range: line_range, parent: Some(Box::new(sel)) };
    }
    if let Some(w) = word_range {
        if w != line_range {
            sel = SelectionRange { range: w, parent: Some(Box::new(sel)) };
        }
    }
    Some(sel)
}

// ---------------------------------------------------------------------------
// 调用层级（call hierarchy）
// ---------------------------------------------------------------------------

/// 一行属于哪个 @ 函数（返回该函数定义；文件级代码返回 None）。
fn enclosing_function(defs: &[Definition], line: u32) -> Option<&Definition> {
    defs.iter()
        .filter(|d| d.kind == DefKind::Function && d.decl_line <= line)
        .max_by_key(|d| d.decl_line)
}

fn item_of(ctx: &Ctx, uri: &Url, def: &Definition) -> CallHierarchyItem {
    let range = def_range(def);
    CallHierarchyItem {
        name: def.name.clone(),
        kind: SymbolKind::FUNCTION,
        tags: None,
        detail: Some(if def.argc >= 0 { format!("{} 个形参", def.argc) } else { "无原型".into() }),
        uri: out_uri(ctx, uri),
        range,
        selection_range: range,
        data: None,
    }
}

/// textDocument/prepareCallHierarchy
pub fn prepare_call_hierarchy(ctx: &Ctx, pos: Position) -> Option<Vec<CallHierarchyItem>> {
    let up = entity(ctx, pos)?.0;
    if let Some(d) = local_defs(ctx, &up).into_iter().find(|d| d.kind == DefKind::Function) {
        return Some(vec![item_of(ctx, &ctx.doc.uri, d)]);
    }
    if let Some((uri, d)) = ctx.index.primary_definition(&up) {
        return Some(vec![item_of(ctx, uri, d)]);
    }
    let d = enclosing_function(&ctx.analysis.defs, pos.line)?;
    Some(vec![item_of(ctx, &ctx.doc.uri, d)])
}

/// callHierarchy/incomingCalls：谁在调用它。
pub fn incoming_calls(ctx: &Ctx, item: &CallHierarchyItem) -> Vec<CallHierarchyIncomingCall> {
    let mut out: Vec<CallHierarchyIncomingCall> = Vec::new();

    fn push(
        from: CallHierarchyItem,
        range: Range,
        out: &mut Vec<CallHierarchyIncomingCall>,
    ) {
        match out.iter_mut().find(|c| c.from.name == from.name && c.from.uri == from.uri) {
            Some(existing) => {
                if !existing.from_ranges.contains(&range) {
                    existing.from_ranges.push(range);
                }
            }
            None => out.push(CallHierarchyIncomingCall { from, from_ranges: vec![range] }),
        }
    }

    let up = item.name.to_ascii_uppercase();
    // 当前文档（缓冲区）优先，其余走索引
    let mut files: Vec<Url> = vec![ctx.doc.uri.clone()];
    for (uri, _) in ctx.index.references(&up) {
        let c = crate::lang::index::canon(&uri);
        if !files.iter().any(|f| crate::lang::index::canon(f) == c) {
            files.push(uri);
        }
    }
    for uri in files {
        let defs = defs_of_file(ctx, &uri);
        for call in calls_of_file(ctx, &uri) {
            if call.name.to_ascii_uppercase() != up {
                continue;
            }
            let Some(caller) = enclosing_function(&defs, call.line) else { continue };
            push(item_of(ctx, &uri, caller), call_range(&call), &mut out);
        }
    }
    out.sort_by(|a, b| a.from.name.cmp(&b.from.name));
    out
}

/// callHierarchy/outgoingCalls：它调用了谁。
pub fn outgoing_calls(ctx: &Ctx, item: &CallHierarchyItem) -> Vec<CallHierarchyOutgoingCall> {
    let defs = defs_of_file(ctx, &ctx.doc.uri);
    let Some(def) = defs
        .iter()
        .find(|d| d.kind == DefKind::Function && d.name.eq_ignore_ascii_case(&item.name))
    else {
        return Vec::new();
    };
    // 函数体范围：下一个 @ 之前
    let end_line = defs
        .iter()
        .filter(|d| d.kind == DefKind::Function && d.decl_line > def.decl_line)
        .map(|d| d.decl_line)
        .min()
        .unwrap_or(ctx.doc.line_count());

    let mut out: Vec<CallHierarchyOutgoingCall> = Vec::new();
    for call in calls_of_file(ctx, &ctx.doc.uri) {
        if call.line < def.decl_line || call.line >= end_line {
            continue;
        }
        let up = call.name.to_ascii_uppercase();
        let target = defs
            .iter()
            .find(|d| d.kind == DefKind::Function && d.name.to_ascii_uppercase() == up)
            .map(|d| (ctx.doc.uri.clone(), d))
            .or_else(|| ctx.index.primary_definition(&up).map(|(u, d)| (u.clone(), d)));
        let Some((uri, target)) = target else { continue };
        let to = item_of(ctx, &uri, target);
        let range = call_range(&call);
        match out.iter_mut().find(|c| c.to.name == to.name && c.to.uri == to.uri) {
            Some(existing) => {
                if !existing.from_ranges.contains(&range) {
                    existing.from_ranges.push(range);
                }
            }
            None => out.push(CallHierarchyOutgoingCall { to, from_ranges: vec![range] }),
        }
    }
    out.sort_by(|a, b| a.to.name.cmp(&b.to.name));
    out
}

// ---------------------------------------------------------------------------
// code lens（引用计数）
// ---------------------------------------------------------------------------

/// 每个 @ 函数上方一个「N 处引用」透镜。
///
/// 引用查询走索引的倒排表（O(命中数)）；旧实现是「每个函数一次全项目线性扫描」，
/// 2.4 MB / 132 函数的文件实测 1.48 s。
pub fn code_lenses(ctx: &Ctx) -> Vec<CodeLens> {
    let mut out = Vec::new();
    let cur = ctx.doc.uri.clone();
    for d in ctx.analysis.defs.iter().filter(|d| d.kind == DefKind::Function) {
        let up = d.name.to_ascii_uppercase();
        let mut all: Vec<Location> = Vec::new();
        let cur_key = crate::lang::index::canon(&cur);
        for (uri, c) in ctx.index.references(&up) {
            if crate::lang::index::canon(&uri) == cur_key {
                continue; // 当前文档以缓冲区为准，下面统一 push
            }
            let u = out_uri(ctx, &uri);
            let r = call_range(&c);
            if !all.iter().any(|x| x.uri == u && x.range == r) {
                all.push(Location { uri: u, range: r });
            }
        }
        for c in calls_of_file(ctx, &cur) {
            if c.name.to_ascii_uppercase() == up {
                let r = call_range(&c);
                if !all.iter().any(|x| x.uri == cur && x.range == r) {
                    all.push(Location { uri: cur.clone(), range: r });
                }
            }
        }
        let range = def_range(d);
        let cmd = if all.is_empty() {
            None
        } else {
            Some(lsp_types::Command {
                title: format!("{} 处引用", all.len()),
                command: "editor.action.showReferences".to_string(),
                arguments: Some(vec![
                    serde_json::json!(cur.as_str()),
                    serde_json::json!({ "line": range.start.line, "character": range.start.character }),
                    serde_json::to_value(&all).unwrap_or(serde_json::Value::Null),
                ]),
            })
        };
        out.push(CodeLens { range, command: cmd, data: None });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Document;
    use crate::lang::index::SymbolIndex;
    use crate::lang::lex::analyze;
    use crate::lang::LangHost;

    #[test]
    fn comment_fold_without_trailing_newline_reaches_last_line() {
        let text = "; comment 1\n; comment 2\n@F\nRETURN\n; eof comment 1\n; eof comment 2";
        let host = LangHost::without_project();
        let index = SymbolIndex::empty();
        let doc = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), text.to_string());
        let a = analyze(&host, index.user_methods(), "t.erb", text);
        let ctx = Ctx::new(&host, &index, &doc, &a);
        let folds = folding_ranges(&ctx);
        let eof = folds
            .iter()
            .find(|f| f.kind == Some(FoldingRangeKind::Comment) && f.start_line == 4)
            .unwrap_or_else(|| panic!("缺少 EOF 注释块折叠：{folds:?}"));
        assert_eq!(eof.end_line, 5, "最后一行注释不能丢：{folds:?}");
    }

    #[test]
    fn unclosed_skip_start_at_eof_does_not_emit_degenerate_fold() {
        let text = "@F\nRETURN\n[SKIPSTART]";
        let host = LangHost::without_project();
        let index = SymbolIndex::empty();
        let doc = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), text.to_string());
        let a = analyze(&host, index.user_methods(), "t.erb", text);
        let ctx = Ctx::new(&host, &index, &doc, &a);
        let folds = folding_ranges(&ctx);
        assert!(
            folds.iter().all(|f| f.collapsed_text.as_deref() != Some("[SKIPSTART]")),
            "末行单行 SKIPSTART 不应产出 start==end 的退化折叠：{folds:?}"
        );

        let two_line = "@F\nRETURN\n[SKIPSTART]\nfoo";
        let doc2 = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), two_line.to_string());
        let a2 = analyze(&host, index.user_methods(), "t.erb", two_line);
        let ctx2 = Ctx::new(&host, &index, &doc2, &a2);
        let folds2 = folding_ranges(&ctx2);
        assert!(
            folds2.iter().any(|f| f.start_line == 2 && f.end_line == 3 && f.collapsed_text.as_deref() == Some("[SKIPSTART]")),
            "未闭合 SKIPSTART 后还有正文时仍应折叠：{folds2:?}"
        );
    }
}
