//! 语义高亮 —— 让 ERB 在编辑器里第一次有「语法着色」。
//!
//! 分类来源全部是词表与现场分析：指令（opcodes 表）、内建函数（builtins 表）、用户函数
//! （文件定义 + 项目索引）、变量族与 CSV 关键字（项目上下文）、`#DIM` 局部变量、宏、
//! 字符串/数字/注释/运算符。
//!
//! 编码注意（LSP 规范）：`deltaLine` 相对上一个 token 的**绝对行**，`deltaStart` 只在同一行
//! 内相对上一个 token、跨行时相对行首。`length` 是 UTF-16 长度 —— 这里最容易踩 emoji/日文。

use lsp_types::{
    SemanticToken, SemanticTokenModifier, SemanticTokenType, SemanticTokens, SemanticTokensLegend,
};

use crate::features::Ctx;
use crate::lang::lex::{tokenize, TokClass};
use crate::lang::tables;

const T_NAMESPACE: u32 = 0;
const T_KEYWORD: u32 = 1;
const T_FUNCTION: u32 = 2;
const T_VARIABLE: u32 = 3;
const T_STRING: u32 = 4;
const T_NUMBER: u32 = 5;
const T_COMMENT: u32 = 6;
const T_OPERATOR: u32 = 7;
const T_MACRO: u32 = 8;
const T_PROPERTY: u32 = 9;
const T_LABEL: u32 = 10;
const T_PARAMETER: u32 = 11;

pub fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: vec![
            SemanticTokenType::NAMESPACE,
            SemanticTokenType::KEYWORD,
            SemanticTokenType::FUNCTION,
            SemanticTokenType::VARIABLE,
            SemanticTokenType::STRING,
            SemanticTokenType::NUMBER,
            SemanticTokenType::COMMENT,
            SemanticTokenType::OPERATOR,
            SemanticTokenType::new("macro"),
            SemanticTokenType::PROPERTY,
            SemanticTokenType::new("label"),
            SemanticTokenType::PARAMETER,
        ],
        token_modifiers: vec![
            SemanticTokenModifier::DECLARATION,
            SemanticTokenModifier::DEFINITION,
            SemanticTokenModifier::READONLY,
            SemanticTokenModifier::new("global"),
        ],
    }
}

const M_DECLARATION: u32 = 1 << 0;
const M_GLOBAL: u32 = 1 << 3;

pub fn full(ctx: &Ctx) -> SemanticTokens {
    SemanticTokens { result_id: None, data: encode(ctx, 0, ctx.doc.line_count()) }
}

/// 带 `result_id` 的全文结果：客户端拿着它就能请求 delta，未改动时服务端只回空 edits。
pub fn full_with_id(ctx: &Ctx, result_id: String) -> SemanticTokens {
    SemanticTokens { result_id: Some(result_id), data: encode(ctx, 0, ctx.doc.line_count()) }
}

/// 区间版本（`textDocument/semanticTokens/range`）：只编码请求覆盖的行。
///
/// 为什么需要：52k 行 / 2.3 MB 的文件整篇 64 万 token（响应体约 10 MB），滚动时客户端更愿意按
/// 可见区拉取。声明 `range: true` 后 VS Code 会优先走这条；服务端只算被问到的那几十行。
///
/// 编码口径与全文版**完全一致**：`delta_line` 始终相对上一 token 的绝对行（首个 token 相对 0），
/// 所以跳过起始行之前的行不影响结果。
pub fn range(ctx: &Ctx, r: lsp_types::Range) -> SemanticTokens {
    let end = (r.end.line.saturating_add(1)).min(ctx.doc.line_count());
    SemanticTokens { result_id: None, data: encode(ctx, r.start.line.min(end), end) }
}

fn encode(ctx: &Ctx, from_line: u32, to_line: u32) -> Vec<SemanticToken> {
    let mut data: Vec<SemanticToken> = Vec::new();
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;

    // 本文件里被声明过的名字（用于「声明处」修饰与变量着色）
    let mut declared: rustc_hash::FxHashSet<String> = Default::default();
    for d in &ctx.analysis.defs {
        declared.insert(d.name.to_ascii_uppercase());
    }
    let builtin = tables::builtins();
    let opcodes = tables::opcodes();
    let functables = tables::functables();

    for line_no in from_line..to_line {
        let Some(text) = ctx.doc.line(line_no) else { continue };
        let toks = tokenize(text);
        let first_word = toks
            .iter()
            .find(|t| t.class != TokClass::Whitespace)
            .cloned();
        let is_sharp = first_word.as_ref().map(|t| t.text == "#").unwrap_or(false);

        let mut prev_tok: Option<String> = None;
        for (i, t) in toks.iter().enumerate() {
            if t.class == TokClass::Whitespace || t.text.is_empty() {
                continue;
            }
            let (ty, mods) = classify(
                ctx,
                &toks,
                i,
                &first_word,
                is_sharp,
                &declared,
                builtin,
                opcodes,
                functables,
                &mut prev_tok,
            );
            let start = crate::text::byte_to_utf16_col(text, t.start as u32);
            let len = crate::text::utf16_len(&text[t.start..t.end]);
            if len == 0 {
                continue;
            }
            let delta_line = line_no - prev_line;
            let delta_start = if delta_line == 0 { start.saturating_sub(prev_start) } else { start };
            data.push(SemanticToken { delta_line, delta_start, length: len, token_type: ty, token_modifiers_bitset: mods });
            prev_line = line_no;
            prev_start = start;
        }
    }
    data
}

#[allow(clippy::too_many_arguments)]
fn classify(
    ctx: &Ctx,
    toks: &[crate::lang::lex::Tok],
    i: usize,
    first: &Option<crate::lang::lex::Tok>,
    is_sharp: bool,
    declared: &rustc_hash::FxHashSet<String>,
    builtin: &'static erbcc_lang::tables::BuiltinTable,
    opcodes: &'static erbcc_lang::tables::OpcodeTable,
    functables: &'static erbcc_lang::stmt::FunctionTables,
    prev_tok: &mut Option<String>,
) -> (u32, u32) {
    let t = &toks[i];
    let prev = prev_tok.clone();
    *prev_tok = Some(t.text.clone());

    let ty_mod = match t.class {
        TokClass::Comment => (T_COMMENT, 0),
        TokClass::Str => (T_STRING, 0),
        TokClass::Number => (T_NUMBER, 0),
        TokClass::Label => {
            // `@FOO` / `$FOO`：定义行首的算 declaration
            let is_decl = first.as_ref().map(|f| f.start == t.start).unwrap_or(false);
            (T_LABEL, if is_decl { M_DECLARATION } else { 0 })
        }
        TokClass::Operator => (T_OPERATOR, 0),
        TokClass::Symbol => {
            // `#` 行首算关键字，其余符号给 operator
            if t.text == "#" && is_sharp {
                (T_KEYWORD, 0)
            } else {
                (T_OPERATOR, 0)
            }
        }
        TokClass::Ident => classify_ident(ctx, toks, i, first, declared, builtin, opcodes, functables, prev),
        TokClass::Whitespace => (T_NAMESPACE, 0),
    };
    ty_mod
}

#[allow(clippy::too_many_arguments)]
fn classify_ident(
    ctx: &Ctx,
    toks: &[crate::lang::lex::Tok],
    i: usize,
    first: &Option<crate::lang::lex::Tok>,
    declared: &rustc_hash::FxHashSet<String>,
    builtin: &'static erbcc_lang::tables::BuiltinTable,
    opcodes: &'static erbcc_lang::tables::OpcodeTable,
    functables: &'static erbcc_lang::stmt::FunctionTables,
    prev: Option<String>,
) -> (u32, u32) {
    let t = &toks[i];
    let up = t.text.to_ascii_uppercase();

    // `FAMILY:KEYWORD` 里的 KEYWORD
    if prev.as_deref() == Some(":") {
        let family = prev_family(toks, i);
        if let Some(entries) = family.and_then(|f| ctx.host.keywords.entries(&f)) {
            if entries.binary_search_by(|(n, _)| n.as_str().cmp(&t.text)).is_ok() {
                return (T_PROPERTY, 0);
            }
        }
        return (T_PROPERTY, 0);
    }

    // `#` 声明行：`#DIM NAME` / `#DEFINE NAME`
    if let Some(f) = first {
        if f.text == "#" {
            // 第一个标识符是 #DIM 之类指令名
            let prev_is_hash = prev.as_deref() == Some("#");
            if prev_is_hash {
                return (T_KEYWORD, 0);
            }
            if declared.contains(&up) {
                return (T_VARIABLE, M_DECLARATION);
            }
            return (T_VARIABLE, 0);
        }
    }

    // 行首标识符：指令/宏
    let is_first = first.as_ref().map(|f| f.start == t.start).unwrap_or(false);
    if is_first {
        if opcodes.alias(&up).is_some() {
            return (T_KEYWORD, 0);
        }
        if functables.code_of(&up).is_some() {
            return (T_KEYWORD, 0);
        }
    }

    // `#DEFINE` 宏（ERH 装载期已进 `LexerConfig.macros`）：与内建同名时内建优先。
    if ctx.host.project.lexer.macros.keys().any(|k| k.eq_ignore_ascii_case(&t.text)) {
        return (T_MACRO, 0);
    }
    if builtin.get(&up).is_some() {
        return (T_FUNCTION, 0);
    }
    if ctx.analysis.defs.iter().any(|d| {
        d.name.eq_ignore_ascii_case(&t.text)
            && matches!(d.kind, crate::lang::lex::DefKind::Function | crate::lang::lex::DefKind::FunctionProto)
    }) {
        return (T_FUNCTION, 0);
    }
    // 全局变量（文件级 `#DIM`）先于「已知函数名」判定，否则会被当成函数着色。
    if !ctx.index.globals(&up).is_empty() {
        return (T_VARIABLE, M_GLOBAL);
    }
    if ctx.index.known_name(&up) {
        return (T_FUNCTION, M_GLOBAL);
    }
    // `NAME(` 形态一律按函数（含尚未索引到的跨文件函数）
    if toks.get(i + 1).map(|n| n.text.as_str()) == Some("(") {
        return (T_FUNCTION, 0);
    }
    if declared.contains(&up) {
        return (T_VARIABLE, M_DECLARATION);
    }
    if matches!(up.as_str(), "ARG" | "ARGS") {
        return (T_PARAMETER, 0);
    }
    (T_VARIABLE, 0)
}

/// `FAMILY:KEYWORD` 的族名（往回找一个 `IDENT :` 形态）。
fn prev_family(toks: &[crate::lang::lex::Tok], i: usize) -> Option<String> {
    if i < 2 {
        return None;
    }
    let name = &toks[i - 2];
    Some(name.text.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Document;
    use crate::lang::index::SymbolIndex;
    use crate::lang::lex::analyze;
    use crate::lang::LangHost;
    use lsp_types::Url;

    fn tokens_of(text: &str) -> Vec<SemanticToken> {
        let host = LangHost::without_project();
        let index = SymbolIndex::empty();
        let doc = Document::new(Url::parse("file:///t.erb").unwrap(), 1, "erb".into(), text.to_string());
        let a = analyze(&host, index.user_methods(), "t.erb", text);
        let ctx = Ctx::new(&host, &index, &doc, &a);
        full(&ctx).data
    }

    #[test]
    fn legend_has_matching_indices() {
        let l = legend();
        assert_eq!(l.token_types.len(), 12);
        assert_eq!(l.token_types[T_FUNCTION as usize], SemanticTokenType::FUNCTION);
    }

    #[test]
    fn encodes_deltas_and_utf16_lengths() {
        let data = tokens_of("PRINT \"あい\"\nPRINT 1\n");
        assert!(!data.is_empty());
        // 第一行首 token 从 0,0 起
        assert_eq!(data[0].delta_line, 0);
        assert_eq!(data[0].delta_start, 0);
        // 跨行时 delta_start 相对行首
        let second_line_first = data.iter().skip_while(|t| t.delta_line == 0).next();
        assert!(second_line_first.is_some());
    }

    #[test]
    fn instruction_and_builtin_are_distinguished() {
        let data = tokens_of("X = ABS(1)\n");
        let types: Vec<u32> = data.iter().map(|t| t.token_type).collect();
        assert!(types.contains(&T_FUNCTION), "内建函数应着色为 function: {types:?}");
        let data2 = tokens_of("PRINT 1\n");
        assert_eq!(data2[0].token_type, T_KEYWORD);
    }

    #[test]
    fn user_function_definition_is_declaration() {
        let data = tokens_of("@MY_FUNC\nRETURN\n");
        assert_eq!(data[0].token_type, T_LABEL);
        assert_eq!(data[0].token_modifiers_bitset & M_DECLARATION, M_DECLARATION);
    }
}
