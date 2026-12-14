//! 代码动作 —— 目前只做「补上缺的东西」这一类，但都是真痛点：
//! - 调用了不存在的 `@函数` → 生成存根；
//! - `JUMP/CALL $标签` 指向不存在的标签 → 在当前函数末尾补标签；
//! - 名字拼错 → 按编辑距离给最像的已定义函数（一次改对，三处同改）。

use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, Diagnostic, Position, Range, TextEdit, Url,
    WorkspaceEdit,
};

use crate::features::Ctx;
use crate::lang::tables;
use crate::text::word_at_bare;

pub fn code_actions(ctx: &Ctx, range: Range, _diags: &[Diagnostic]) -> Vec<CodeActionOrCommand> {
    let mut out = Vec::new();
    let pos: Position = range.start;
    let Some(line) = ctx.doc.line(pos.line) else { return out };
    let Some(word) = word_at_bare(line, pos.character) else { return out };
    if word.is_empty() {
        return out;
    }
    // 编辑器里光标可能落在 `$LABEL` / `@FUNC` 上（词法边界会把前缀一起带出来），
    // 比对实体前先剥掉前缀，否则 `$NOPE` 与索引里的 `NOPE` 永远对不上。
    let bare = word.trim_start_matches(['@', '$']);
    if bare.is_empty() {
        return out;
    }
    let up = bare.to_ascii_uppercase();
    let word = bare;

    let is_called = ctx.analysis.calls.iter().any(|c| c.name.eq_ignore_ascii_case(&word));
    let is_defined = ctx.analysis.find_def(&up).is_some()
        || !ctx.index.definitions(&up).is_empty()
        || tables::builtins().get(&up).is_some()
        || ctx.index.known_name(&up);
    let label_target = ctx.analysis.calls.iter().any(|c| c.name.eq_ignore_ascii_case(&word) && c.label_target);

    if is_called && !is_defined {
        let stub = if label_target {
            format!("${}\n", word)
        } else {
            format!("\n@{}\nRETURN\n", word)
        };
        let edit = insert_at_end(ctx, stub);
        out.push(quickfix(
            if label_target {
                format!("创建跳转标签 ${word}")
            } else {
                format!("创建函数存根 @{word}")
            },
            ctx,
            vec![edit],
        ));
    }

    // 「是不是拼错了」：只在确实被调用/被定义、且与最近候选差 1~2 个字符时给建议。
    if is_called || is_defined {
        if let Some(best) = nearest_name(ctx, &up) {
            if best != up && !best.is_empty() {
                if let Some(edits) = rename_all(ctx, &word, &best) {
                    out.push(quickfix(format!("改为相近的定义 `{best}`"), ctx, edits));
                }
            }
        }
    }

    out
}

fn quickfix(title: String, ctx: &Ctx, edits: Vec<TextEdit>) -> CodeActionOrCommand {
    let mut changes: std::collections::HashMap<Url, Vec<TextEdit>> = Default::default();
    changes.insert(ctx.doc.uri.clone(), edits);
    CodeActionOrCommand::CodeAction(CodeAction {
        title,
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: None,
        edit: Some(WorkspaceEdit { changes: Some(changes), ..Default::default() }),
        command: None,
        is_preferred: Some(true),
        ..Default::default()
    })
}

/// 在文件末尾插入（EOL 处，不做全文重写）。
fn insert_at_end(ctx: &Ctx, mut text: String) -> TextEdit {
    let last = ctx.doc.line_count().saturating_sub(1);
    let last_text = ctx.doc.line(last).unwrap_or("");
    // 文件末尾没有换行时，插入点在本行行尾；不补换行会把新存根拼到旧代码同一行
    // （例如 `JUMP $NOPE` + `$NOPE` → `JUMP $NOPE$NOPE`）。
    if !last_text.is_empty() && !text.starts_with(['\n', '\r']) {
        text.insert(0, '\n');
    }
    TextEdit {
        range: Range {
            start: Position { line: last, character: crate::text::utf16_len(last_text) },
            end: Position { line: last, character: crate::text::utf16_len(last_text) },
        },
        new_text: text,
    }
}

/// 与本文件/项目里已有函数名的最短编辑距离候选（阈值 2）。
fn nearest_name(ctx: &Ctx, target: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    let mut consider = |name: &str| {
        if name.eq_ignore_ascii_case(target) {
            return;
        }
        let d = levenshtein(target, &name.to_ascii_uppercase());
        if d <= 2 && best.as_ref().map(|(bd, _)| d < *bd).unwrap_or(true) {
            best = Some((d, name.to_string()));
        }
    };
    // 候选面用 labels（全部 `@` 标签 + `#FUNCTION*` 声明）：`user_methods` 只是解析器输入，
    // 里面没有普通 `@` 标签，拿它做拼写纠正会漏掉绝大多数函数。
    for n in ctx.index.labels() {
        consider(n);
    }
    for d in ctx.analysis.defs.iter() {
        consider(&d.name);
    }
    for row in tables::builtins().rows() {
        if row.placeholder {
            continue;
        }
        consider(&row.name);
    }
    best.map(|(_, n)| n)
}

fn rename_all(ctx: &Ctx, from: &str, to: &str) -> Option<Vec<TextEdit>> {
    let mut edits = Vec::new();
    for c in ctx.analysis.calls.iter().filter(|c| c.name.eq_ignore_ascii_case(from)) {
        edits.push(TextEdit {
            range: lsp_types::Range {
                start: lsp_types::Position { line: c.line, character: c.col },
                end: lsp_types::Position { line: c.line, character: c.end_col.max(c.col) },
            },
            new_text: to.to_string(),
        });
    }
    if edits.is_empty() {
        None
    } else {
        Some(edits)
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Document;
    use crate::lang::index::SymbolIndex;
    use crate::lang::lex::analyze;
    use crate::lang::LangHost;

    fn ctx_of(text: &str) -> (LangHost, SymbolIndex, Document, crate::lang::lex::FileAnalysis) {
        let host = LangHost::without_project();
        let index = SymbolIndex::empty();
        let doc = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), text.to_string());
        let a = analyze(&host, index.user_methods(), "t.erb", text);
        (host, index, doc, a)
    }

    fn titles(actions: Vec<CodeActionOrCommand>) -> Vec<String> {
        actions
            .into_iter()
            .map(|a| match a {
                CodeActionOrCommand::CodeAction(c) => c.title,
                CodeActionOrCommand::Command(c) => c.title,
            })
            .collect()
    }

    #[test]
    fn offers_stub_for_undefined_function() {
        // ERB 里没有 `#FUNCTION` 原型时，函数调用只能写成 `CALL NAME`（`NAME(...)` 需要原型）。
        let (h, i, d, a) = ctx_of("CALL MISSING\n");
        let c = Ctx::new(&h, &i, &d, &a);
        let t = titles(code_actions(&c, Range { start: Position { line: 0, character: 6 }, end: Position { line: 0, character: 6 } }, &[]));
        assert!(t.iter().any(|s| s.contains("创建函数存根")), "{t:?}");
    }

    #[test]
    fn offers_label_creation_for_missing_goto() {
        let (h, i, d, a) = ctx_of("JUMP $NOPE\n");
        let c = Ctx::new(&h, &i, &d, &a);
        let t = titles(code_actions(&c, Range { start: Position { line: 0, character: 6 }, end: Position { line: 0, character: 6 } }, &[]));
        assert!(t.iter().any(|s| s.contains("创建跳转标签")), "{t:?}");
    }

    #[test]
    fn label_stub_gets_own_line_without_trailing_newline() {
        let (h, i, d, a) = ctx_of("JUMP $NOPE");
        let c = Ctx::new(&h, &i, &d, &a);
        let actions = code_actions(
            &c,
            Range {
                start: Position { line: 0, character: 6 },
                end: Position { line: 0, character: 6 },
            },
            &[],
        );
        let edit = actions
            .into_iter()
            .find_map(|a| match a {
                CodeActionOrCommand::CodeAction(ca)
                    if ca.title.contains("创建跳转标签") =>
                {
                    ca.edit?.changes?.into_values().next()?.into_iter().next()
                }
                _ => None,
            })
            .expect("应有创建跳转标签的 quickfix");
        assert_eq!(edit.new_text, "\n$NOPE\n", "不能把标签拼到 JUMP 行尾");
    }

    #[test]
    fn suggests_near_definition_for_typo() {
        let (h, i, d, a) = ctx_of("@PRINTLINE\nRETURN\nCALL PRINTLIN\n");
        let c = Ctx::new(&h, &i, &d, &a);
        let t = titles(code_actions(&c, Range { start: Position { line: 2, character: 6 }, end: Position { line: 2, character: 6 } }, &[]));
        assert!(t.iter().any(|s| s.contains("改为相近的定义")), "{t:?}");
    }

    #[test]
    fn typo_fix_reaches_labels_from_other_files() {
        // 回归：候选面必须是 labels（全部 @ 标签），不是 user_methods（只有 #FUNCTION*）。
        // 这里正解 `@PRINTLINE` 只存在于**另一个文件**且没有 #FUNCTION 声明。
        let host = LangHost::without_project();
        let mut index = SymbolIndex::empty();
        let other = analyze(&host, index.user_methods(), "o.erb", "@PRINTLINE\nRETURN\n");
        index.upsert(Url::parse("file:///o.erb").unwrap(), &other);
        assert!(index.user_methods().is_empty(), "普通 @标签 不进方法表");
        assert!(index.labels().contains("PRINTLINE"), "但要在 labels 里");

        let text = "CALL PRINTLIN\n";
        let doc = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), text.to_string());
        let a = analyze(&host, index.user_methods(), "t.erb", text);
        let c = Ctx::new(&host, &index, &doc, &a);
        let t = titles(code_actions(&c, Range { start: Position { line: 0, character: 6 }, end: Position { line: 0, character: 6 } }, &[]));
        assert!(t.iter().any(|s| s.contains("改为相近的定义")), "{t:?}");
    }
    #[test]
    fn levenshtein_basic() {
        assert_eq!(levenshtein("ABC", "ABD"), 1);
        assert_eq!(levenshtein("", "AB"), 2);
        assert_eq!(levenshtein("AB", "AB"), 0);
    }
}
