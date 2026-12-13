//! 导航与结构：定义、引用、重命名、文档符号、工作区符号、折叠、选择范围、高亮。
//!
//! 跨文件能力全部走 [`crate::lang::index::SymbolIndex`]；本文件内实体（`$` 标签、`#DIM`）
//! 走 [`crate::lang::lex::FileAnalysis`]。位置一律经 [`crate::text`] 换算成 UTF-16。

use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, CodeLens, DocumentHighlight,
    DocumentHighlightKind, DocumentSymbol, FoldingRange, FoldingRangeKind,
    GotoDefinitionResponse, Location, LocationLink, Position, PrepareRenameResponse, Range,
    SelectionRange, SymbolInformation, SymbolKind, TextEdit, Url, WorkspaceEdit,
};

use crate::features::Ctx;
use crate::lang::lex::DefKind;
use crate::text::word_at_bare;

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

pub fn definition(ctx: &Ctx, pos: Position) -> Option<GotoDefinitionResponse> {
    let line = ctx.doc.line(pos.line)?;
    let (up, word, span) = entity(ctx, pos)?;
    let origin = crate::text::range_in_line(line, pos.line, span.0, span.1);

    // 1) `$` 跳转标签：只在本文件
    if line[..span.0].trim_end().ends_with('$') {
        if let Some(d) = ctx.analysis.defs.iter().find(|d| {
            d.kind == DefKind::GotoLabel && d.name.eq_ignore_ascii_case(&word)
        }) {
            let target_line = ctx.doc.line(d.decl_line)?;
            return Some(GotoDefinitionResponse::Scalar(Location {
                uri: ctx.doc.uri.clone(),
                range: crate::text::range_in_line(target_line, d.decl_line, d.start, d.end),
            }));
        }
    }

    // 2) `#DIM` 变量：本文件
    if let Some(d) = ctx.analysis.variables().find(|d| d.name.eq_ignore_ascii_case(&word)) {
        let target_line = ctx.doc.line(d.decl_line)?;
        return Some(GotoDefinitionResponse::Scalar(Location {
            uri: ctx.doc.uri.clone(),
            range: crate::text::range_in_line(target_line, d.decl_line, d.start, d.end),
        }));
    }

    // 2b) 项目级 `#DIM`（全局变量）
    if let Some((uri, d)) = ctx.index.globals(&up).first() {
        if let Some(target) = target_range_for(ctx, uri, d.decl_line, d.start, d.end) {
            return Some(GotoDefinitionResponse::Scalar(Location {
                uri: uri.clone(),
                range: target,
            }));
        }
    }

    // 3) 全局函数：项目索引（可能多处定义 —— 全给，客户端自己排）
    let defs = ctx.index.definitions(&up);
    if !defs.is_empty() {
        let links: Vec<LocationLink> = defs
            .iter()
            .filter_map(|(uri, d)| {
                let target = target_range_for(ctx, uri, d.decl_line, d.start, d.end)?;
                Some(LocationLink {
                    origin_selection_range: Some(origin),
                    target_uri: uri.clone(),
                    target_range: target,
                    target_selection_range: target,
                })
            })
            .collect();
        if !links.is_empty() {
            return Some(GotoDefinitionResponse::Link(links));
        }
    }

    // 4) 本文件里的定义（索引还没建时也能用）
    if let Some(d) = ctx.analysis.find_def(&up) {
        let target_line = ctx.doc.line(d.decl_line)?;
        return Some(GotoDefinitionResponse::Scalar(Location {
            uri: ctx.doc.uri.clone(),
            range: crate::text::range_in_line(target_line, d.decl_line, d.start, d.end),
        }));
    }
    None
}

/// 目标文件的 range：同文件直接用当前文档，跨文件读盘算行索引（索引里只有行号）。
fn target_range_for(ctx: &Ctx, uri: &Url, line: u32, start: usize, end: usize) -> Option<Range> {
    if uri == &ctx.doc.uri {
        let text = ctx.doc.line(line)?;
        return Some(crate::text::range_in_line(text, line, start, end));
    }
    // 跨文件：走 filecache（按 mtime 失效），避免一次「查引用」把几十个大文件全读一遍。
    let path = uri.to_file_path().ok()?;
    let (text, index) = crate::filecache::read_text_and_index(&path)?;
    let line_text = index.line_text(&text, line)?;
    Some(crate::text::range_in_line(line_text, line, start, end))
}

pub fn references(ctx: &Ctx, pos: Position, include_declaration: bool) -> Vec<Location> {
    let Some((up, _, _)) = entity(ctx, pos) else { return Vec::new() };
    let mut out = Vec::new();

    if include_declaration {
        for (uri, d) in ctx.index.definitions(&up) {
            if let Some(r) = target_range_for(ctx, uri, d.decl_line, d.start, d.end) {
                out.push(Location { uri: uri.clone(), range: r });
            }
        }
        if out.is_empty() {
            if let Some(d) = ctx.analysis.find_def(&up) {
                if let Some(line) = ctx.doc.line(d.decl_line) {
                    out.push(Location {
                        uri: ctx.doc.uri.clone(),
                        range: crate::text::range_in_line(line, d.decl_line, d.start, d.end),
                    });
                }
            }
        }
    }

    for (uri, c) in ctx.index.references(&up) {
        if let Some(r) = target_range_for(ctx, &uri, c.line, c.start, c.end) {
            out.push(Location { uri, range: r });
        }
    }
    // 当前文档里索引还没收录的引用（刚打开、索引未建）
    let cur = ctx.doc.uri.clone();
    for c in &ctx.analysis.calls {
        if c.name.eq_ignore_ascii_case(&up) {
            if let Some(line) = ctx.doc.line(c.line) {
                let loc = Location {
                    uri: cur.clone(),
                    range: crate::text::range_in_line(line, c.line, c.start, c.end),
                };
                if !out.iter().any(|l| l.uri == loc.uri && l.range == loc.range) {
                    out.push(loc);
                }
            }
        }
    }
    out
}

pub fn document_highlight(ctx: &Ctx, pos: Position) -> Vec<DocumentHighlight> {
    let Some((up, _, _)) = entity(ctx, pos) else { return Vec::new() };
    let mut out = Vec::new();
    for c in &ctx.analysis.calls {
        if c.name.eq_ignore_ascii_case(&up) {
            if let Some(line) = ctx.doc.line(c.line) {
                out.push(DocumentHighlight {
                    range: crate::text::range_in_line(line, c.line, c.start, c.end),
                    kind: Some(DocumentHighlightKind::TEXT),
                });
            }
        }
    }
    for d in ctx.analysis.defs.iter().filter(|d| d.name.eq_ignore_ascii_case(&up)) {
        if let Some(line) = ctx.doc.line(d.decl_line) {
            out.push(DocumentHighlight {
                range: crate::text::range_in_line(line, d.decl_line, d.start, d.end),
                kind: Some(DocumentHighlightKind::WRITE),
            });
        }
    }
    out
}

pub fn prepare_rename(ctx: &Ctx, pos: Position) -> Option<PrepareRenameResponse> {
    let line = ctx.doc.line(pos.line)?;
    let (_, _, span) = entity(ctx, pos)?;
    Some(PrepareRenameResponse::Range(crate::text::range_in_line(line, pos.line, span.0, span.1)))
}

/// 重命名：全局函数改索引里的定义与全部调用点；`#DIM` 变量只改本文件。
pub fn rename(ctx: &Ctx, pos: Position, new_name: &str) -> Option<WorkspaceEdit> {
    if new_name.is_empty() || new_name.chars().any(|c| erbcc_lang::lexer::is_identifier_terminator(c)) {
        return None;
    }
    let (up, _word, _) = entity(ctx, pos)?;
    let mut changes: std::collections::HashMap<Url, Vec<TextEdit>> = Default::default();

    let is_global = !ctx.index.definitions(&up).is_empty();
    if is_global {
        for (uri, d) in ctx.index.definitions(&up) {
            if let Some(range) = target_range_for(ctx, uri, d.decl_line, d.start, d.end) {
                changes
                    .entry(uri.clone())
                    .or_default()
                    .push(TextEdit { range, new_text: new_name.to_string() });
            }
        }
        for (uri, c) in ctx.index.references(&up) {
            if let Some(range) = target_range_for(ctx, &uri, c.line, c.start, c.end) {
                changes
                    .entry(uri)
                    .or_default()
                    .push(TextEdit { range, new_text: new_name.to_string() });
            }
        }
    }

    // 当前文档token级兜底（`$` 标签、`#DIM` 变量、索引未建时的函数）
    let cur = ctx.doc.uri.clone();
    let mut local_hits = 0usize;
    for d in ctx.analysis.defs.iter().filter(|d| d.name.eq_ignore_ascii_case(&up)) {
        if let Some(line) = ctx.doc.line(d.decl_line) {
            changes.entry(cur.clone()).or_default().push(TextEdit {
                range: crate::text::range_in_line(line, d.decl_line, d.start, d.end),
                new_text: new_name.to_string(),
            });
            local_hits += 1;
        }
    }
    for c in ctx.analysis.calls.iter().filter(|c| c.name.eq_ignore_ascii_case(&up)) {
        if let Some(line) = ctx.doc.line(c.line) {
            changes.entry(cur.clone()).or_default().push(TextEdit {
                range: crate::text::range_in_line(line, c.line, c.start, c.end),
                new_text: new_name.to_string(),
            });
            local_hits += 1;
        }
    }
    if !is_global && local_hits == 0 {
        return None;
    }
    // 同名同位置的编辑去重（索引与现场分析可能都命中）
    for edits in changes.values_mut() {
        edits.sort_by_key(|e| (e.range.start.line, e.range.start.character));
        edits.dedup_by(|a, b| a.range == b.range);
    }
    Some(WorkspaceEdit { changes: Some(changes), ..Default::default() })
}

/// 文档符号：`@函数` 为父，其后的 `#DIM`/`#DEFINE` 为子（ERB 的声明总是紧跟在函数头之后）。
pub fn document_symbols(ctx: &Ctx) -> Vec<DocumentSymbol> {
    let mut out: Vec<DocumentSymbol> = Vec::new();
    let mut children: Vec<DocumentSymbol> = Vec::new();
    let mut current: Option<usize> = None;

    for d in &ctx.analysis.defs {
        let Some(line_text) = ctx.doc.line(d.decl_line) else { continue };
        let range = crate::text::range_in_line(line_text, d.decl_line, d.start, d.end);
        let (kind, detail) = match d.kind {
            DefKind::Function => (SymbolKind::FUNCTION, prototype(d)),
            DefKind::GotoLabel => (SymbolKind::KEY, format!("${}", d.name)),
            DefKind::FunctionProto => (SymbolKind::INTERFACE, prototype(d)),
            DefKind::Variable => (SymbolKind::VARIABLE, format!("#DIM {}", d.name)),
            DefKind::Macro => (SymbolKind::CONSTANT, format!("#DEFINE {}", d.name)),
            DefKind::Directive => (SymbolKind::NULL, d.name.clone()),
        };
        let sym = DocumentSymbol {
            name: d.name.clone(),
            detail: Some(detail),
            kind,
            tags: None,
            #[allow(deprecated)]
            deprecated: None,
            range,
            selection_range: range,
            children: None,
        };
        match d.kind {
            DefKind::Function | DefKind::FunctionProto => {
                if let Some(i) = current.take() {
                    out[i].children = Some(std::mem::take(&mut children));
                }
                out.push(sym);
                current = Some(out.len() - 1);
            }
            _ => {
                if current.is_some() {
                    children.push(sym);
                } else {
                    out.push(sym);
                }
            }
        }
    }
    if let Some(i) = current {
        out[i].children = Some(children);
    }
    out
}

fn prototype(d: &crate::lang::lex::Definition) -> String {
    if d.params.is_empty() {
        format!("@{}", d.name)
    } else {
        format!("@{}({})", d.name, d.params.join(", "))
    }
}

pub fn workspace_symbols(ctx: &Ctx, query: &str) -> Vec<SymbolInformation> {
    workspace_symbols_with_limit(ctx, query, 200)
}

/// 同 [`workspace_symbols`]，但让调用方定上限。
///
/// 用途：客户端支持 `partialResult` 时可以分块流式回（见 `server` 的 `workspace/symbol`），
/// 这样「查 `M_KOJO_K1` 命中上万条」不会被 200 条硬截断。
pub fn workspace_symbols_with_limit(ctx: &Ctx, query: &str, limit: usize) -> Vec<SymbolInformation> {
    let mut out = Vec::new();
    for (uri, d) in ctx.index.search(query, limit) {
        let Some(range) = target_range_for(ctx, &uri, d.decl_line, d.start, d.end) else { continue };
        out.push(SymbolInformation {
            name: d.name.clone(),
            kind: SymbolKind::FUNCTION,
            tags: None,
            #[allow(deprecated)]
            deprecated: None,
            location: Location { uri: uri.clone(), range },
            container_name: Some(uri.path().rsplit('/').next().unwrap_or_default().to_string()),
        });
    }
    out
}

/// 折叠：函数体（`@NAME` → 下一个 `@`/`#`行之前）、`[SKIPSTART]..[SKIPEND]`、连续注释块。
pub fn folding_ranges(ctx: &Ctx) -> Vec<FoldingRange> {
    let mut out = Vec::new();
    let count = ctx.doc.line_count();
    let mut func_start: Option<(u32, String)> = None;
    let mut skip_start: Option<u32> = None;
    let mut comment_start: Option<u32> = None;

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
                    collapsed_text: Some("[SKIPSTART] … [SKIPEND]".into()),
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

        if let Some((start, name)) = func_start.take() {
            if t.starts_with('@') || t.starts_with('#') {
                if line_no > start + 1 {
                    out.push(FoldingRange {
                        start_line: start,
                        start_character: None,
                        end_line: line_no - 1,
                        end_character: None,
                        kind: Some(FoldingRangeKind::Region),
                        collapsed_text: Some(format!("@{name} …")),
                    });
                }
                if t.starts_with('@') {
                    func_start = Some((line_no, t.trim_start_matches('@').to_string()));
                }
            } else {
                func_start = Some((start, name));
            }
        } else if t.starts_with('@') {
            func_start = Some((line_no, t.trim_start_matches('@').to_string()));
        }
    }

    if let Some((start, name)) = func_start {
        if count > start + 1 {
            out.push(FoldingRange {
                start_line: start,
                start_character: None,
                end_line: count - 1,
                end_character: None,
                kind: Some(FoldingRangeKind::Region),
                collapsed_text: Some(format!("@{name} …")),
            });
        }
    }
    if let Some(s) = skip_start {
        out.push(FoldingRange {
            start_line: s,
            start_character: None,
            end_line: count.saturating_sub(1),
            end_character: None,
            kind: Some(FoldingRangeKind::Region),
            collapsed_text: Some("[SKIPSTART]".into()),
        });
    }
    out
}

/// 选择范围：词 → 行 → 所在函数 → 全文。
pub fn selection_range(ctx: &Ctx, pos: Position) -> Option<SelectionRange> {
    let line = ctx.doc.line(pos.line)?;
    let span = crate::text::word_span(line, pos.character);
    let word_range = span.map(|(s, e)| crate::text::range_in_line(line, pos.line, s, e));
    let line_range = Range {
        start: Position { line: pos.line, character: 0 },
        end: Position { line: pos.line, character: crate::text::utf16_len(line) },
    };

    // 所在函数：向上找最近一个 `@`
    let mut func_start = 0u32;
    for l in (0..=pos.line).rev() {
        if let Some(t) = ctx.doc.line(l) {
            if t.trim_start().starts_with('@') {
                func_start = l;
                break;
            }
        }
    }
    let func_end = (func_start + 1..ctx.doc.line_count())
        .find(|&l| ctx.doc.line(l).map(|t| t.trim_start().starts_with('@')).unwrap_or(false))
        .map(|l| l - 1)
        .unwrap_or_else(|| ctx.doc.line_count().saturating_sub(1));
    let func_range = Range {
        start: Position { line: func_start, character: 0 },
        end: Position { line: func_end, character: crate::text::utf16_len(ctx.doc.line(func_end).unwrap_or("")) },
    };
    let doc_range = Range {
        start: Position { line: 0, character: 0 },
        end: Position {
            line: ctx.doc.line_count().saturating_sub(1),
            character: crate::text::utf16_len(
                ctx.doc.line(ctx.doc.line_count().saturating_sub(1)).unwrap_or(""),
            ),
        },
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

/// 一行属于哪个 `@` 函数（返回该函数定义；文件级代码返回 `None`）。
fn enclosing_function<'a>(
    defs: &'a [crate::lang::lex::Definition],
    line: u32,
) -> Option<&'a crate::lang::lex::Definition> {
    defs.iter()
        .filter(|d| d.kind == DefKind::Function && d.decl_line <= line)
        .max_by_key(|d| d.decl_line)
}

/// 一条定义 → `CallHierarchyItem`（跨文件时用 filecache 取行文本算列）。
fn item_of(
    ctx: &Ctx,
    uri: &Url,
    def: &crate::lang::lex::Definition,
) -> Option<CallHierarchyItem> {
    let range = target_range_for(ctx, uri, def.decl_line, def.start, def.end)?;
    Some(CallHierarchyItem {
        name: def.name.clone(),
        kind: SymbolKind::FUNCTION,
        tags: None,
        detail: Some(if def.argc >= 0 { format!("{} 个形参", def.argc) } else { "无原型".into() }),
        uri: uri.clone(),
        range,
        selection_range: range,
        data: None,
    })
}

/// `textDocument/prepareCallHierarchy`
pub fn prepare_call_hierarchy(ctx: &Ctx, pos: Position) -> Option<Vec<CallHierarchyItem>> {
    let up = entity(ctx, pos)?.0;
    // 1) 本文件定义
    if let Some(d) = ctx.analysis.defs.iter().find(|d| {
        d.kind == DefKind::Function && d.name.eq_ignore_ascii_case(&up)
    }) {
        return item_of(ctx, &ctx.doc.uri, d).map(|i| vec![i]);
    }
    // 2) 项目索引
    if let Some((uri, d)) = ctx.index.definitions(&up).first() {
        return item_of(ctx, uri, d).map(|i| vec![i]);
    }
    // 3) 光标在函数体内但词不是函数名 ⇒ 退化成「所在函数」
    let d = enclosing_function(&ctx.analysis.defs, pos.line)?;
    item_of(ctx, &ctx.doc.uri, d).map(|i| vec![i])
}

/// `callHierarchy/incomingCalls`：谁在调用它。调用者的「所在函数」从索引里的定义行推断。
pub fn incoming_calls(ctx: &Ctx, item: &CallHierarchyItem) -> Vec<CallHierarchyIncomingCall> {
    let mut out: Vec<CallHierarchyIncomingCall> = Vec::new();
    // 当前文档：索引只在 didSave 时并入，正在编辑的文件必须先看眼前这份分析。
    let cur_uri = ctx.doc.uri.clone();
    let cur_calls: Vec<crate::lang::lex::CallSite> = ctx
        .analysis
        .calls
        .iter()
        .filter(|c| c.name.eq_ignore_ascii_case(&item.name))
        .cloned()
        .collect();
    for call in cur_calls {
        let Some(caller) = enclosing_function(&ctx.analysis.defs, call.line).cloned() else { continue };
        let Some(from) = item_of(ctx, &cur_uri, &caller) else { continue };
        let Some(range) = target_range_for(ctx, &cur_uri, call.line, call.start, call.end) else { continue };
        match out.iter_mut().find(|c| c.from.name == from.name && c.from.uri == from.uri) {
            Some(existing) => existing.from_ranges.push(range),
            None => out.push(CallHierarchyIncomingCall { from, from_ranges: vec![range] }),
        }
    }
    for (uri, call) in ctx.index.references(&item.name.to_ascii_uppercase()) {
        let caller = ctx
            .index
            .file(&uri)
            .and_then(|f| enclosing_function(&f.defs, call.line).cloned());
        let Some(caller) = caller else { continue };
        let Some(from) = item_of(ctx, &uri, &caller) else { continue };
        let Some(range) = target_range_for(ctx, &uri, call.line, call.start, call.end) else { continue };
        match out.iter_mut().find(|c| c.from.name == from.name && c.from.uri == from.uri) {
            Some(existing) => existing.from_ranges.push(range),
            None => out.push(CallHierarchyIncomingCall { from, from_ranges: vec![range] }),
        }
    }
    out.sort_by(|a, b| a.from.name.cmp(&b.from.name));
    out
}

/// `callHierarchy/outgoingCalls`：它调用了谁（只从当前文档的分析里取 —— 目标文件没打开时
/// 也只有索引的函数名，够用于导航）。
pub fn outgoing_calls(ctx: &Ctx, item: &CallHierarchyItem) -> Vec<CallHierarchyOutgoingCall> {
    let Some(def) = ctx
        .analysis
        .defs
        .iter()
        .find(|d| d.kind == DefKind::Function && d.name.eq_ignore_ascii_case(&item.name))
    else {
        return Vec::new();
    };
    // 函数体范围：下一个 `@` 之前
    let end_line = ctx
        .analysis
        .defs
        .iter()
        .filter(|d| d.kind == DefKind::Function && d.decl_line > def.decl_line)
        .map(|d| d.decl_line)
        .min()
        .unwrap_or(ctx.doc.line_count());

    let mut out: Vec<CallHierarchyOutgoingCall> = Vec::new();
    for call in ctx
        .analysis
        .calls
        .iter()
        .filter(|c| c.line >= def.decl_line && c.line < end_line)
    {
        let up = call.name.to_ascii_uppercase();
        let Some((uri, target)) = ctx
            .analysis
            .defs
            .iter()
            .find(|d| d.kind == DefKind::Function && d.name.eq_ignore_ascii_case(&call.name))
            .map(|d| (ctx.doc.uri.clone(), d.clone()))
            .or_else(|| {
                ctx.index
                    .definitions(&up)
                    .first()
                    .map(|(u, d)| (u.clone(), d.clone()))
            })
        else {
            continue;
        };
        let Some(to) = item_of(ctx, &uri, &target) else { continue };
        let Some(range) = ctx.doc.line(call.line).map(|l| {
            crate::text::range_in_line(l, call.line, call.start, call.end)
        }) else {
            continue;
        };
        match out.iter_mut().find(|c| c.to.name == to.name && c.to.uri == to.uri) {
            Some(existing) => existing.from_ranges.push(range),
            None => out.push(CallHierarchyOutgoingCall { to, from_ranges: vec![range] }),
        }
    }
    out.sort_by(|a, b| a.to.name.cmp(&b.to.name));
    out
}
// ---------------------------------------------------------------------------
// code lens（引用计数）
// ---------------------------------------------------------------------------

/// 每个 `@` 函数上方一个「N 处引用」透镜。
///
/// 为什么带具体 `command`：LSP 的 code lens 必须能执行。这里用 VS Code 内置的
/// `editor.action.showReferences`（参数 = [uri, 位置, 位置数组]），点一下直接开引用面板；
/// 其它客户端的命令不匹配时最多是「点了没反应」，不影响编辑。
/// 因此由服务端按客户端名决定是否提供（见 `server::World::code_lens_enabled`）。
pub fn code_lenses(ctx: &Ctx) -> Vec<CodeLens> {
    let mut out = Vec::new();
    for d in ctx.analysis.defs.iter().filter(|d| d.kind == DefKind::Function) {
        let up = d.name.to_ascii_uppercase();
        let refs: Vec<Location> = ctx
            .index
            .references(&up)
            .into_iter()
            .filter_map(|(uri, c)| target_range_for(ctx, &uri, c.line, c.start, c.end).map(|range| Location { uri, range }))
            .collect();
        // 当前文档里的调用点也要算（索引只在 didSave 并入）
        let local: Vec<Location> = ctx
            .analysis
            .calls
            .iter()
            .filter(|c| c.name.eq_ignore_ascii_case(&d.name))
            .filter_map(|c| {
                ctx.doc
                    .line(c.line)
                    .map(|l| Location { uri: ctx.doc.uri.clone(), range: crate::text::range_in_line(l, c.line, c.start, c.end) })
            })
            .collect();
        let mut all = refs;
        for l in local {
            if !all.iter().any(|x| x.uri == l.uri && x.range == l.range) {
                all.push(l);
            }
        }
        let Some(line_text) = ctx.doc.line(d.decl_line) else { continue };
        let range = crate::text::range_in_line(line_text, d.decl_line, d.start, d.end);
        let (title, cmd) = if all.is_empty() {
            ("0 处引用".to_string(), None)
        } else {
            (
                format!("{} 处引用", all.len()),
                Some(lsp_types::Command {
                    title: format!("{} 处引用", all.len()),
                    command: "editor.action.showReferences".to_string(),
                    arguments: Some(vec![
                        serde_json::json!(ctx.doc.uri.as_str()),
                        serde_json::json!({ "line": range.start.line, "character": range.start.character }),
                        serde_json::to_value(&all).unwrap_or(serde_json::Value::Null),
                    ]),
                }),
            )
        };
        let _ = cmd;
        out.push(CodeLens { range, command: cmd, data: None });
        let _ = title;
    }
    out
}