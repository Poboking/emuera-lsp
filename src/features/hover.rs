//! 悬停 —— 「这条名字是什么」。
//!
//! 判定顺序（谁更具体谁优先）：项目 `#DIM` 变量 → 用户函数（含原型形参与定义位置）→
//! 变量族关键字（`CFLAG:夢子`）→ 内建函数 → 指令别名 → 词法类别兜底。

use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position};

use crate::features::Ctx;
use crate::lang::tables;
use crate::text::{word_at, word_at_bare};

pub fn hover(ctx: &Ctx, pos: Position) -> Option<Hover> {
    let line = ctx.doc.line(pos.line)?;
    let word = word_at_bare(line, pos.character)?;
    if word.is_empty() {
        return None;
    }
    let up = word.to_ascii_uppercase();
    let span = crate::text::word_span(line, pos.character)?;
    let range = crate::text::range_in_line(line, pos.line, span.0, span.1);

    // 1) 本文件里的 `#DIM` 变量（函数体内 = 局部，`.ERH` 首个 @ 之前 = 全局）
    if let Some(d) = ctx.analysis.variables().find(|d| d.name.eq_ignore_ascii_case(word)) {
        let scope = if d.scope == crate::lang::lex::VarScope::Global { "全局" } else { "局部" };
        return Some(hover_md(
            format!(
                "**{scope}变量** `{}`\n\n```erb\n{}\n```\n\n声明于第 {} 行",
                d.name,
                crate::lang::vars::headline(d.dim, d.flags, &d.name, &[]),
                d.decl_line + 1
            ),
            range,
        ));
    }

    // 1b) 项目级 `#DIM`（`.ERH` 文件级声明 = 全局变量）
    if let Some((uri, d)) = ctx.index.globals(&up).first() {
        return Some(hover_md(
            format!(
                "**全局变量** `{}`\n\n```erb\n{}\n```\n\n声明于 `{}:{}`",
                d.name,
                crate::lang::vars::headline(d.dim, d.flags, &d.name, &[]),
                uri.path().rsplit('/').next().unwrap_or_default(),
                d.decl_line + 1
            ),
            range,
        ));
    }

    // 2) 变量族关键字（`CFLAG:` 后面那个词）
    if let Some(family) = family_before(line, span.0) {
        if let Some(entries) = ctx.host.keywords.entries(&family) {
            if let Ok(i) = entries.binary_search_by(|(n, _)| n.as_str().cmp(word)) {
                let (name, idx) = &entries[i];
                return Some(hover_md(
                    format!("**{family} 关键字** `{name}`\n\n下标 `{idx}`（源：项目 `CSV/{family}.CSV`）"),
                    range,
                ));
            }
        }
    }

    // 3) 用户函数（本文件 + 项目索引）
    if let Some(d) = ctx.analysis.defs.iter().find(|d| {
        d.name.eq_ignore_ascii_case(word)
            && matches!(d.kind, crate::lang::lex::DefKind::Function | crate::lang::lex::DefKind::FunctionProto)
    }) {
        return Some(hover_md(function_doc(&d.name, &d.params, d.argc, d.decl_line as u32, None), range));
    }
    let defs = ctx.index.definitions(&up);
    if let Some((uri, d)) = defs.first() {
        let loc = format!(
            "`{}:{}`",
            uri.path().rsplit('/').next().unwrap_or_default(),
            d.decl_line + 1
        );
        return Some(hover_md(
            function_doc(&d.name, &d.params, d.argc, d.decl_line as u32, Some(&loc)),
            range,
        ));
    }

    // 4) 内建函数
    if let Some(row) = tables::builtins().get(&up) {
        let mut s = format!(
            "**内建函数** `{}`\n\n返回 `{}` · {} 参",
            row.name,
            row.ret_type,
            tables::arity_text(row.min_args, row.max_args)
        );
        if row.needs_expr_args {
            s.push_str("\n\n需要未求值的实参表达式（如 `IIF`）");
        }
        if row.placeholder {
            s.push_str("\n\n> 该能力尚未落地（调用会抛「尚未实现」）");
        }
        s.push_str("\n\n源：`erbcc` 内建函数表");
        return Some(hover_md(s, range));
    }

    // 5) 指令 / 别名
    if let Some(a) = tables::opcodes().alias(&up) {
        return Some(hover_md(
            format!(
                "**指令** `{}`\n\nopcode `{}` · variant `{}` · 规范名 `{}`",
                a.name, a.opcode, a.variant, a.canonical
            ),
            range,
        ));
    }

    // 6) 兜底：词法类别
    let toks = crate::lang::lex::tokenize(line);
    let class = toks
        .iter()
        .find(|t| t.start <= span.0 && t.end >= span.1)
        .map(|t| match t.class {
            crate::lang::lex::TokClass::Number => "数字",
            crate::lang::lex::TokClass::Str => "字符串",
            crate::lang::lex::TokClass::Comment => "注释",
            crate::lang::lex::TokClass::Label => "标签",
            crate::lang::lex::TokClass::Operator => "运算符",
            crate::lang::lex::TokClass::Symbol => "符号",
            _ => "标识符",
        })
        .unwrap_or("标识符");
    Some(hover_md(format!("`{word}` · {class}"), range))
}

fn function_doc(name: &str, params: &[String], argc: i32, line: u32, loc: Option<&str>) -> String {
    let sig = if params.is_empty() {
        format!("@{name}")
    } else {
        format!("@{name}({})", params.join(", "))
    };
    let mut s = format!("**函数** `{sig}`\n\n");
    if argc >= 0 {
        s.push_str(&format!("形参 {} 个\n\n", argc));
    } else {
        s.push_str("无原型形参（调用点参数个数不做校验）\n\n");
    }
    match loc {
        Some(l) => s.push_str(&format!("定义于 {l}")),
        None => s.push_str(&format!("定义于本文件第 {} 行", line + 1)),
    }
    s
}

/// `CFLAG:夢子` 里 `夢子` 前面的族名。
fn family_before(line: &str, word_start: usize) -> Option<String> {
    let head = line[..word_start].trim_end();
    let colon = head.chars().next_back()?;
    if colon != ':' {
        return None;
    }
    let head = head[..head.len() - 1].trim_end();
    // 列口径必须是 UTF-16 code unit（旧实现用 chars().count()，含 emoji 时会取错词）。
    Some(word_at(head, crate::text::utf16_len(head))?.to_ascii_uppercase())
}

fn hover_md(value: String, range: lsp_types::Range) -> Hover {
    Hover {
        contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value }),
        range: Some(range),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Document;
    use crate::lang::index::SymbolIndex;
    use crate::lang::lex::analyze;
    use crate::lang::LangHost;
    use lsp_types::Url;

    fn md(text: &str, line: u32, character: u32) -> String {
        let host = LangHost::without_project();
        let index = SymbolIndex::empty();
        let doc = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), text.to_string());
        let a = analyze(&host, index.user_methods(), "t.erb", text);
        let ctx = Ctx::new(&host, &index, &doc, &a);
        match hover(&ctx, Position { line, character }).expect("hover").contents {
            HoverContents::Markup(m) => m.value,
            _ => String::new(),
        }
    }

    #[test]
    fn builtin_shows_arity_and_type() {
        let s = md("X = ABS(-1)", 0, 5);
        assert!(s.contains("内建函数"), "{s}");
        assert!(s.contains("ABS"), "{s}");
    }

    #[test]
    fn instruction_shows_opcode() {
        let s = md("PRINTL 1", 0, 2);
        assert!(s.contains("指令"), "{s}");
    }

    #[test]
    fn user_function_shows_prototype() {
        let s = md("@ADD(a, b)\nRETURN a\nADD(1, 2)", 2, 1);
        assert!(s.contains("ADD(a, b)"), "{s}");
    }

    #[test]
    fn local_dim_variable_is_explained() {
        let s = md("#DIM COUNTER\nCOUNTER = 1", 1, 2);
        assert!(s.contains("局部变量"), "{s}");
    }
}
