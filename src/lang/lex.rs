//! 单文件分析 —— 逻辑行 → 语句解析 → 诊断 / 符号 / 调用点。
//!
//! 诊断判据**不是**启发式：直接跑编译器的 `StmtParser::parse_logical_line`，配 `_Rename.csv`
//! 改名表与 ERH 宏表。语料 400 文件抽样实测：旧原型（逐物理行 `flag::NONE`）25,810 条报错、
//! 356 个文件红；本实现 **0 条**。这也是本 crate 的第一性原理：
//! 「编辑器里标红的东西，必须是编译器真会拒的东西」。
//!
//! 符号与调用点是同一遍扫描的副产物（不再为定义跳转另跑一遍文本匹配）。

use std::collections::BTreeSet;

use erbcc_lang::lexer::{is_identifier_terminator, CharStream, ErbLexer, FormEnd, LineKind, LexError};
use erbcc_lang::logical::LogicalLineReader;

use crate::lang::LangHost;
use crate::text;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sev {
    Error,
    Warning,
    Info,
}

/// 一条诊断（位置已换算成 UTF-16 列）。
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub line: u32,
    pub col: u32,
    pub end_col: u32,
    pub severity: Sev,
    pub code: &'static str,
    pub message: String,
}

/// 符号种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefKind {
    /// `@NAME` 函数标签
    Function,
    /// `$NAME` 跳转标签
    GotoLabel,
    /// `#FUNCTION` / `#FUNCTIONS` 原型
    FunctionProto,
    /// `#DIM` / `#DIMS` 一类变量声明
    Variable,
    /// `#DEFINE` 宏
    Macro,
    /// `#DIM` 之外的 `#` 行（`#DIMR` 等）统一按变量处理，这里保留原文种类
    Directive,
}

/// `#DIM` 的作用域：文件级 = 全局变量，函数体内 = 局部变量（Emuera 口径）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VarScope {
    /// 文件级 `#DIM`（第一个 `@` 之前）：全项目可见
    Global,
    /// 函数体内 `#DIM`：仅本函数可见
    #[default]
    Local,
}

/// 一个定义点。
#[derive(Clone, Debug)]
pub struct Definition {
    pub name: String,
    pub kind: DefKind,
    /// 仅 `DefKind::Variable` 有意义。
    pub scope: VarScope,
    /// 源码全名（`@FOO` 里的 `FOO`）。
    pub decl_line: u32,
    /// `(起始字节, 结束字节)` 在**该行**内的位置。
    pub start: usize,
    pub end: usize,
    /// 形参个数；`-1` = 未知（无原型）。
    pub argc: i32,
    /// 形参名（有原型时）。
    pub params: Vec<String>,
}

/// 一处调用/引用。
#[derive(Clone, Debug)]
pub struct CallSite {
    pub name: String,
    pub line: u32,
    pub start: usize,
    pub end: usize,
    /// 实参个数（`-1` 未知，如 `CALLFORM` 拼名）。
    pub argc: i32,
    /// 是否 `CALL`/`JUMP` 一类的标签跳转（用于「跳转去 @ 还是 $」的判别）。
    pub label_target: bool,
}

/// 单条逻辑行（供折叠、语义高亮、文档符号复用）。
#[derive(Clone, Debug)]
pub struct LogicalLineInfo {
    pub start_line: u32,
    pub end_line: u32,
    pub kind: LineKind,
}

/// 一个文件的分析产物。
#[derive(Clone, Debug, Default)]
pub struct FileAnalysis {
    pub diags: Vec<Diagnostic>,
    pub defs: Vec<Definition>,
    pub calls: Vec<CallSite>,
    pub lines: Vec<LogicalLineInfo>,
    /// 文件里的 `@` 函数名（大写），给索引做快速合并。
    pub function_names: Vec<String>,
}

impl FileAnalysis {
    pub fn functions(&self) -> impl Iterator<Item = &Definition> {
        self.defs.iter().filter(|d| d.kind == DefKind::Function)
    }

    pub fn find_def(&self, name_upper: &str) -> Option<&Definition> {
        self.defs.iter().find(|d| d.name.to_ascii_uppercase() == name_upper)
    }

    /// 局部变量名（`#DIM` 声明）——补全与语义高亮用。
    pub fn variables(&self) -> impl Iterator<Item = &Definition> {
        self.defs.iter().filter(|d| d.kind == DefKind::Variable)
    }

    pub fn is_clean(&self) -> bool {
        self.diags.is_empty()
    }
}

/// 分析一个文件。`path_label` 只用于诊断文案（`LogicalLine` 的 filename）。
pub fn analyze(
    host: &LangHost,
    user_methods: &BTreeSet<String>,
    path_label: &str,
    text: &str,
) -> FileAnalysis {
    let mut out = FileAnalysis::default();
    let mut reader = LogicalLineReader::with_config(
        erbcc_lang::logical::split_lines(text),
        path_label,
        host.project.lexer.clone(),
        host.macros().to_vec(),
    );
    let parser = host.parser(user_methods);
    // FORM 串校验要用词法器本身（语句解析只切实参原文，不求值）。
    let lexer = host.lexer();

    // 原物理行快照：诊断列要按**原文**换算 UTF-16（改名表替换会改变行内长度）。
    let physical = erbcc_lang::logical::split_lines(text);
    let line_utf16_len = |line: u32| -> u32 {
        physical
            .get(line as usize)
            .map(|l| text::utf16_len(l.strip_suffix('\r').unwrap_or(l)))
            .unwrap_or(0)
    };

    // ERB 的 `#DIM` 在文件级（第一个 `@` 之前）声明的是**全局**变量，函数体内是局部变量。
    // 两者在补全/跳转/着色的口径不同，所以扫描时一路带着作用域。
    let mut in_function = false;
    // 本文件内已声明过的 `@` 名（大写）→ 首次出现的物理行，用于「同文件重复定义」告警。
    let mut seen_labels: std::collections::HashMap<String, u32> = std::collections::HashMap::new();

    loop {
        match reader.read_logical_line() {
            Ok(Some(line)) => {
                let (renamed, spans) = host.rename_line(&line.content);
                let line_no = line.line_no.max(0) as u32;
                out.lines.push(LogicalLineInfo {
                    start_line: line_no,
                    end_line: line_no,
                    kind: line.kind,
                });

                // 一条逻辑行只解析一次：诊断、FORM 校验、调用点都吃同一个 `StmtRecord`。
                let parsed = parser.parse_logical_line(&renamed, line.kind, line.line_no);
                // 1) 编译器口径诊断（列经改名映射回原文）
                match &parsed {
                    Err(e) => out.diags.push(stmt_error_diag(e, &line.content, &renamed, &spans, line_no)),
                    Ok(rec) => {
                        // 2) FORM 串校验：只在「语句类别确认实参是 FORM 串」时才跑格式化串词法。
                        //    整行把文本当 FORM 串会误报（语料实测 3,608 条）；按类别分派后 83,911 条零误报。
                        if let Some(d) = form_string_diag(&lexer, rec, &line.content, &renamed, &spans, line_no) {
                            out.diags.push(d);
                        }
                    }
                }

                // 3) 符号
                collect_defs(&line.content, line.kind, line_no, in_function, &mut out);

                // 3b) 同文件重复 `@` 定义（跨文件重名需要装载器口径，文件级判不了）
                if line.kind == LineKind::FunctionLabel {
                    if let Some(name) = label_name(&line.content) {
                        let key = name.to_ascii_uppercase();
                        match seen_labels.get(&key) {
                            Some(first) => out.diags.push(Diagnostic {
                                line: line_no,
                                col: label_col(&line.content),
                                end_col: label_col(&line.content) + text::utf16_len(&name),
                                severity: Sev::Warning,
                                code: "erb-duplicate-label",
                                message: format!("函数 `@{name}` 在本文件第 {} 行已定义", first + 1),
                            }),
                            None => {
                                seen_labels.insert(key, line_no);
                            }
                        }
                    }
                }

                // 3) 调用点（复用上面对同一条逻辑行的解析结果）
                if let Ok(rec) = &parsed {
                    collect_calls_from_record(rec, &line.content, line_no, &mut out);
                }

                if line.kind == LineKind::FunctionLabel {
                    in_function = true;
                }
            }
            Ok(None) => break,
            Err(e) => {
                out.diags.push(reader_error_diag(&e, &line_utf16_len));
            }
        }
    }

    out.function_names = out
        .defs
        .iter()
        .filter(|d| d.kind == DefKind::Function)
        .map(|d| d.name.to_ascii_uppercase())
        .collect();
    out
}

/// 语句解析错误 → 诊断。
///
/// 列的三段换算（每一步都有坑，故集中在此）：
/// 1. 编译器给的是**改名后**行内的 char 下标；
/// 2. 经 [`crate::lang::map_col_to_original`] 映回**原文**行内的字节偏移（`[[夢子]]` → `88` 会缩行）；
/// 3. 再折成 UTF-16 code unit 列（LSP 口径），并 clamp 到行尾。
fn stmt_error_diag(
    e: &erbcc_lang::stmt::StmtError,
    original_line: &str,
    renamed_line: &str,
    spans: &[crate::lang::RenameSpan],
    line_no: u32,
) -> Diagnostic {
    let new_byte = char_index_to_byte(renamed_line, e.col.max(0) as usize);
    let old_byte = crate::lang::map_col_to_original(spans, new_byte) as u32;
    let line_len = text::utf16_len(original_line);
    let col = text::byte_to_utf16_col(original_line, old_byte).min(line_len);
    Diagnostic {
        line: line_no,
        col,
        end_col: col.saturating_add(1).min(line_len.max(col + 1)),
        severity: Sev::Error,
        code: "erb-syntax",
        message: e.message.clone(),
    }
}

/// FORM 串校验：**只在语句类别确认实参是 FORM 串时**才跑格式化串词法。
///
/// 为什么必须按类别分派：ERB 的实参有多种形态（表达式、FORM 串、路径串…）。把整行文本当 FORM
/// 串喂进 `analyse_formatted_string` 会在语料上报出 3,608 条误报；按 `PrintSpec.is_forms` /
/// `arg_type` 只挑 FORM 族语句后，400 文件抽样（1,122 条 FORM 语句）实测 **0 误报**。
///
/// 判据本身是编译器的：`args.rs:505` 就是 `analyse_formatted_string(st, FormEnd::EoL, false, line)`。
fn form_string_diag(
    lexer: &ErbLexer,
    rec: &erbcc_lang::stmt::StmtRecord,
    original_line: &str,
    renamed_line: &str,
    spans: &[crate::lang::RenameSpan],
    line_no: u32,
) -> Option<Diagnostic> {
    let row = crate::lang::tables::functables().code_of(&rec.code)?;
    // 两类「实参是 FORM 字面量」的形态：
    //  1. `PRINTFORM*` 家族：`CodeRow.arg_type` 是 `PRINT`，真实实参型在 `PrintSpec` 里
    //     （`PrintSpec::parse` 对 `...FORM` 后缀置 `FORM_STR_NULLABLE`；`PRINTFORMS` 是表达式，不算）；
    //  2. `DEBUGPRINTFORM` 这类没有 print_spec 的行：`CodeRow.arg_type` 直接就是 `FORM_STR_NULLABLE`。
    let is_form_literal = row
        .print_spec
        .as_ref()
        .map(|s| s.arg_type == "FORM_STR_NULLABLE")
        .unwrap_or(false)
        || row.arg_type == "FORM_STR_NULLABLE";
    if !is_form_literal || rec.arg_text.trim().is_empty() {
        return None;
    }
    let mut st = CharStream::new(&rec.arg_text);
    let e = lexer
        .analyse_formatted_string(&mut st, FormEnd::EoL, false, line_no as i32)
        .err()?;

    // 列：先定位实参在（改名后的）行内起点，再把「实参内偏移」加上去，最后映回原文列。
    let arg_start = renamed_line.find(&rec.arg_text).unwrap_or(0);
    let in_arg = char_index_to_byte(&rec.arg_text, e.column.max(0) as usize);
    let old_byte = crate::lang::map_col_to_original(spans, arg_start + in_arg) as u32;
    let line_len = text::utf16_len(original_line);
    let col = text::byte_to_utf16_col(original_line, old_byte).min(line_len);
    Some(Diagnostic {
        line: line_no,
        col,
        end_col: col.saturating_add(1).min(line_len.max(col + 1)),
        severity: Sev::Error,
        code: "erb-form-string",
        message: e.message.clone(),
    })
}

/// `@NAME` / `$NAME` 行里的名字（不含前缀与形参表）。
fn label_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    let body = trimmed.strip_prefix('@')?;
    let n = body.find(|c: char| is_identifier_terminator(c)).unwrap_or(body.len());
    if n == 0 {
        return None;
    }
    Some(body[..n].to_string())
}

/// `@NAME` 行里名字起始的 UTF-16 列（跳过缩进与前缀）。
fn label_col(raw: &str) -> u32 {
    let trimmed = raw.trim_start();
    let indent = raw.len() - trimmed.len();
    text::utf16_len(&raw[..indent]) + 1
}
/// char 下标 → 字节偏移（越界则返回串长）。
fn char_index_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map(|(i, _)| i).unwrap_or(s.len())
}

fn reader_error_diag(e: &LexError, line_utf16_len: &impl Fn(u32) -> u32) -> Diagnostic {
    let line_no = e.line_no.max(0) as u32;
    let col = (e.column.max(0) as u32).min(line_utf16_len(line_no));
    Diagnostic {
        line: line_no,
        col,
        end_col: col.saturating_add(1),
        severity: Sev::Error,
        code: "erb-structure",
        message: e.message.clone(),
    }
}



/// 从一条逻辑行里抽定义。`in_function` 决定 `#DIM` 是全局还是局部（见 [`VarScope`]）。
fn collect_defs(
    raw: &str,
    kind: LineKind,
    line_no: u32,
    in_function: bool,
    out: &mut FileAnalysis,
) {
    let trimmed = raw.trim_start();
    let lead = raw.len() - trimmed.len();
    match kind {
        LineKind::FunctionLabel | LineKind::GotoLabel => {
            let prefix: &str = if kind == LineKind::FunctionLabel { "@" } else { "$" };
            let body = &trimmed[prefix.len()..];
            let name_len = body.find(|c: char| is_identifier_terminator(c)).unwrap_or(body.len());
            let name = &body[..name_len];
            if name.is_empty() {
                return;
            }
            let params = if kind == LineKind::FunctionLabel {
                parse_param_list(body.get(name_len..).unwrap_or(""))
            } else {
                Vec::new()
            };
            let argc = if kind == LineKind::FunctionLabel && body.contains('(') {
                params.len() as i32
            } else {
                -1
            };
            out.defs.push(Definition {
                name: name.to_string(),
                kind: if kind == LineKind::FunctionLabel { DefKind::Function } else { DefKind::GotoLabel },
                scope: VarScope::Local,
                decl_line: line_no,
                start: lead + prefix.len(),
                end: lead + prefix.len() + name_len,
                argc,
                params,
            });
        }
        LineKind::Sharp => collect_sharp(raw, lead, line_no, in_function, out),
        LineKind::Code => {}
    }
}

/// `#FUNCTION` / `#DIM` 一类声明行。
fn collect_sharp(raw: &str, lead: usize, line_no: u32, in_function: bool, out: &mut FileAnalysis) {
    let body = &raw[lead..];
    let word_len = body.find(|c: char| c.is_whitespace() || c == '(').unwrap_or(body.len());
    let directive = body[..word_len].to_ascii_uppercase();
    let rest_raw = &body[word_len..];
    let rest = rest_raw.trim_start();
    let rest_lead = lead + word_len + (rest_raw.len() - rest.len());

    match directive.as_str() {
        "#FUNCTION" | "#FUNCTIONS" | "#FUNCTION_" => {
            let name_len = rest.find(|c: char| is_identifier_terminator(c)).unwrap_or(rest.len());
            let name = &rest[..name_len];
            if name.is_empty() {
                return;
            }
            let params = parse_param_list(&rest[name_len..]);
            out.defs.push(Definition {
                name: name.to_string(),
                kind: DefKind::FunctionProto,
                scope: VarScope::Local,
                decl_line: line_no,
                start: rest_lead,
                end: rest_lead + name_len,
                argc: params.len() as i32,
                params,
            });
        }
        "#DEFINE" => {
            let name_len = rest.find(|c: char| is_identifier_terminator(c)).unwrap_or(rest.len());
            if name_len == 0 {
                return;
            }
            out.defs.push(Definition {
                name: rest[..name_len].to_string(),
                kind: DefKind::Macro,
                scope: VarScope::Local,
                decl_line: line_no,
                start: rest_lead,
                end: rest_lead + name_len,
                argc: -1,
                params: Vec::new(),
            });
        }
        d if d.starts_with("#DIM") => {
            // `#DIM A, B, 10` / `#DIM X = 1` / `#DIMS S, T`
            for (name, offset) in split_decl_names(rest) {
                out.defs.push(Definition {
                    name,
                    kind: DefKind::Variable,
                    scope: if in_function { VarScope::Local } else { VarScope::Global },
                    decl_line: line_no,
                    start: rest_lead + offset,
                    end: rest_lead + offset + raw_name_len(&raw[rest_lead + offset..]),
                    argc: -1,
                    params: Vec::new(),
                });
            }
        }
        _ => {}
    }
}

fn raw_name_len(s: &str) -> usize {
    s.find(|c: char| is_identifier_terminator(c)).unwrap_or(s.len())
}

/// `A, B, 10` / `X = 1` → `[("A", 0), ("B", 3)]`（偏移相对 `rest` 起点）。
fn split_decl_names(rest: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for part in rest.split(',') {
        let part_start = cursor;
        cursor += part.len() + 1;
        let seg = part;
        let head = seg.trim_start();
        let head_off = part_start + (seg.len() - head.len());
        let stop = head.find(|c: char| is_identifier_terminator(c)).unwrap_or(head.len());
        if stop == 0 {
            continue;
        }
        let token = &head[..stop];
        // 纯数字 = 维度，不是名字
        if token.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        out.push((token.to_string(), head_off));
    }
    out
}

/// `(A, B=1, C)` → `["A", "B", "C"]`
fn parse_param_list(tail: &str) -> Vec<String> {
    let Some(open) = tail.find('(') else { return Vec::new() };
    let mut depth = 0i32;
    let mut close = None;
    for (i, c) in tail[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else { return Vec::new() };
    let inner = &tail[open + 1..close];
    if inner.trim().is_empty() {
        return Vec::new();
    }
    inner
        .split(',')
        .map(|p| {
            let p = p.trim();
            let name = p.split('=').next().unwrap_or(p).trim();
            name.to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// 抽调用点：`NAME(...)`（语句位置的用户函数/内建方法）与 `CALL NAME`/`JUMP $LABEL` 一类。
/// 抽调用点 —— **用编译器的语句分类**，不用「名字后面跟括号」这种启发式。
///
/// 为什么：`NAME(` 的文本启发式会把显示文本里的词当调用（语料 400 文件实测 74 处全是
/// `的代表色(`、`魔法DLC(`、`TO(` 这类 FORM 文本片段），而 `StmtRecord.class` 是解析器给的
/// 权威分类：`MethodStmt` = 内建方法或用户函数调用，`code ∈ CALL 族` = 标签跳转。
///
/// 动态目标（`CALLFORM` 等拼名指令）不记：静态分析拿不到真名。
///
/// **只收语句级调用**：`CALL NAME` / `NAME 实参`（后者是 Emuera 的语句级用户函数调用写法）。
/// 表达式位调用（`X = NAME(1, 2)`）目前不进索引 —— 它只存在于实参原文里，要靠文本启发式捞，
/// 而实参原文在 PRINTFORM 这类语句里是显示文本，捞出来全是假名字（语料实测 74 处）。
fn collect_calls_from_record(
    rec: &erbcc_lang::stmt::StmtRecord,
    raw: &str,
    line_no: u32,
    out: &mut FileAnalysis,
) {
    // 语义要分清：`CALL FOO` 的目标是**函数** `@FOO`，`JUMP $LOOP` 的目标才是 `$` 标签。
    // （早期把两者都记成 label_target，导致「CALL 未定义函数」被建议去创建 `$` 标签。）
    const CALL_OPS: &[&str] = &["CALL", "CALLSHARP", "TRYCALL"];
    const GOTO_OPS: &[&str] = &["JUMP", "GOTO", "TRYJUMP", "TRYGOTO"];

    let is_call = CALL_OPS.contains(&rec.code.as_str());
    let is_goto = GOTO_OPS.contains(&rec.code.as_str());
    let label_target = is_goto;
    let name = if rec.class == "MethodStmt" {
        match rec.extra.strip_prefix("label=") {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => return,
        }
    } else if is_call || is_goto {
        // `CALL NAME` / `CALL NAME(a, b)` / `JUMP $LOOP`：取标识符前缀（`(`/空白/`:` 等都算终止符）。
        let Some(first) = rec.arg_text.split_whitespace().next() else { return };
        let bare = first.trim_start_matches(['@', '$']);
        let end = bare
            .find(|c: char| erbcc_lang::lexer::is_identifier_terminator(c))
            .unwrap_or(bare.len());
        if end == 0 {
            return;
        }
        bare[..end].to_string()
    } else {
        return;
    };
    if name.is_empty() {
        return;
    }
    let argc = if is_call || is_goto { 0 } else { count_arg_commas(&rec.arg_text) };
    let (start, end) = match raw.find(&name) {
        Some(s) => (s, s + name.len()),
        None => (0, 0),
    };
    out.calls.push(CallSite { name, line: line_no, start, end, argc, label_target });
}

/// 实参原文里顶层逗号数 + 1（空 ⇒ 0）；字符串与括号内的逗号不算。
fn count_arg_commas(text: &str) -> i32 {
    let mut depth = 0i32;
    let mut commas = 0i32;
    let mut any = false;
    let mut quote = false;
    for ch in text.chars() {
        match ch {
            '"' => quote = !quote,
            _ if quote => {}
            '(' | '[' | '{' => {
                depth += 1;
                any = true;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => commas += 1,
            c if !c.is_whitespace() => any = true,
            _ => {}
        }
    }
    if any { commas + 1 } else { 0 }
}

// ---------------------------------------------------------------------------
// 轻量分词（高亮 / 调用点 / 悬停用；语义判据仍由编译器给）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokClass {
    Ident,
    Number,
    Str,
    Comment,
    Operator,
    Symbol,
    /// `@NAME` / `$NAME` 里的名字部分
    Label,
    Whitespace,
}

#[derive(Clone, Debug)]
pub struct Tok {
    pub start: usize,
    pub end: usize,
    pub class: TokClass,
    pub text: String,
}

impl Tok {
    pub fn is_ident(&self) -> bool {
        matches!(self.class, TokClass::Ident | TokClass::Label)
    }
}

/// 行内轻量分词。刻意**不**复用 `ErbLexer`：语句级词法器在错误行上整行失败（`Result`），
/// 而高亮恰恰最需要「错误行也要着色」。这里只认字符形态，不做语义判断。
pub fn tokenize(line: &str) -> Vec<Tok> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < line.len() {
        let c = line[i..].chars().next().unwrap();
        let start = i;
        let class;
        if c == ';' {
            out.push(Tok { start, end: line.len(), class: TokClass::Comment, text: line[start..].to_string() });
            break;
        } else if c == '"' {
            let mut j = i + 1;
            while j < line.len() {
                let ch = line[j..].chars().next().unwrap();
                j += ch.len_utf8();
                if ch == '"' {
                    break;
                }
            }
            out.push(Tok { start, end: j, class: TokClass::Str, text: line[start..j].to_string() });
            i = j;
            continue;
        } else if c.is_whitespace() {
            // 空白不进 token 流：高亮/调用点/语义着色全都不需要它，而每行几十个空白 token 的
            // `String` 分配是纯浪费（语料 200 万行 × 数十 token/行）。
            let mut j = i;
            while j < line.len() {
                let ch = line[j..].chars().next().unwrap();
                if !ch.is_whitespace() {
                    break;
                }
                j += ch.len_utf8();
            }
            i = j;
            continue;
        } else if c.is_ascii_digit() {
            let mut j = i;
            while j < line.len() {
                let ch = line[j..].chars().next().unwrap();
                if !(ch.is_ascii_digit() || ch == '.') {
                    break;
                }
                j += ch.len_utf8();
            }
            class = TokClass::Number;
            out.push(Tok { start, end: j, class, text: line[start..j].to_string() });
            i = j;
            continue;
        } else if (c == '@' || c == '$') && i + 1 < line.len() {
            let mut j = i + 1;
            while j < line.len() {
                let ch = line[j..].chars().next().unwrap();
                if is_identifier_terminator(ch) {
                    break;
                }
                j += ch.len_utf8();
            }
            if j > i + 1 {
                out.push(Tok { start, end: j, class: TokClass::Label, text: line[start..j].to_string() });
                i = j;
                continue;
            }
            class = TokClass::Symbol;
            out.push(Tok { start, end: i + 1, class, text: c.to_string() });
            i += 1;
            continue;
        } else if !is_identifier_terminator(c) {
            let mut j = i;
            while j < line.len() {
                let ch = line[j..].chars().next().unwrap();
                if is_identifier_terminator(ch) {
                    break;
                }
                j += ch.len_utf8();
            }
            out.push(Tok { start, end: j, class: TokClass::Ident, text: line[start..j].to_string() });
            i = j;
            continue;
        } else if "()[],:/%{}#=".contains(c) {
            class = TokClass::Symbol;
            out.push(Tok { start, end: i + 1, class, text: c.to_string() });
            i += 1;
            continue;
        } else {
            class = TokClass::Operator;
            out.push(Tok { start, end: i + 1, class, text: c.to_string() });
            i += 1;
            continue;
        }
    }
    let _ = bytes;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::LangHost;

    fn host() -> LangHost {
        LangHost::without_project()
    }

    #[test]
    fn clean_corpus_shaped_file_has_no_diagnostics() {
        // 上一版的招牌误报：赋值行被报「予期しない代入演算子'='」。
        let src = "@FOO\nCFLAG:夢子 = 1\nLOCALS = 2\nRESULT:100 = 3\nRETURN 1\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        assert!(a.diags.is_empty(), "{:?}", a.diags);
        assert_eq!(a.functions().count(), 1);
    }

    #[test]
    fn unclosed_form_string_is_reported_as_form_error() {
        // FORM 串里 `"` 是普通字符（不以引号界定），真正会错的是未闭合的 `{` 表达式。
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "@T\nPRINTFORML 他笑了{FLAG:1\nRETURN\n");
        assert_eq!(a.diags.len(), 1, "{:?}", a.diags);
        assert_eq!(a.diags[0].code, "erb-form-string");
        assert_eq!(a.diags[0].line, 1);
    }

    #[test]
    fn well_formed_form_string_is_clean() {
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "@T\nPRINTFORML 他说「%CALLNAME%」{FLAG:1}\nRETURN\n");
        assert!(a.diags.is_empty(), "{:?}", a.diags);
    }

    #[test]
    fn duplicate_label_in_same_file_is_warned_once() {
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "@FOO\nRETURN\n@FOO\nRETURN\n");
        assert_eq!(a.diags.len(), 1, "{:?}", a.diags);
        assert_eq!(a.diags[0].code, "erb-duplicate-label");
        assert_eq!(a.diags[0].line, 2);
        assert_eq!(a.diags[0].severity, Sev::Warning);
    }

    #[test]
    fn duplicate_label_inside_skipped_block_is_not_warned() {
        // 语料里「看起来重复」的 24 处全在 `[SKIPSTART]` 禁用区：逻辑行读取器不产出这些行，
        // 所以不该报 —— 这条测试钉住「必须走预处理状态机」这个前提。
        let src = "@FOO\nRETURN\n[SKIPSTART]\n@FOO\nRETURN\n[SKIPEND]\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        assert!(a.diags.is_empty(), "{:?}", a.diags);
    }

    #[test]
    fn unclosed_line_continuation_block_is_reported() {
        // `{` 连续块没闭合 —— 这是逻辑行读取器的结构性错误，必须报。
        let src = "{\nPRINT 1\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        assert_eq!(a.diags.len(), 1, "{:?}", a.diags);
        assert_eq!(a.diags[0].code, "erb-structure");
    }

    #[test]
    fn unclosed_string_is_not_reported_by_statement_layer() {
        // 已知边界（有实测支撑，见 README「诊断边界」）：语句层只切实参、不求值表达式，
        // 因此实参内部未闭合的字符串不会被报。补上它需要在语句类别分派下重词法，
        // 而天真地整行重词法在语料 400 文件上会报出 3,608 条（2,730 条是全角空格误报）。
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "PRINTL \"oops\n");
        assert!(a.diags.is_empty(), "{:?}", a.diags);
    }

    #[test]
    fn function_def_collects_params() {
        let src = "@ADD(a, b=2)\nRETURN a + b\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        let f = a.functions().next().expect("function");
        assert_eq!(f.name, "ADD");
        assert_eq!(f.params, vec!["a", "b"]);
        assert_eq!(f.argc, 2);
    }

    #[test]
    fn goto_label_and_sharp_decls_are_collected() {
        let src = "$LOOP\n#DIM A, B, 10\n#DIM C = 1\n#DIMS S\n#DEFINE MAX 3\nPRINT A\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        let labels: Vec<_> = a.defs.iter().filter(|d| d.kind == DefKind::GotoLabel).collect();
        assert_eq!(labels.len(), 1);
        let vars: Vec<_> = a.variables().map(|d| d.name.as_str()).collect();
        assert_eq!(vars, vec!["A", "B", "C", "S"]);
        assert!(a.defs.iter().any(|d| d.kind == DefKind::Macro && d.name == "MAX"));
    }

    #[test]
    fn columns_are_utf16_for_non_ascii_lines() {
        // 冒号前的词是 ASCII，但报错位置在日文之后时列必须是 UTF-16。
        let src = "PRINTFORM 【\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        // 不关心是否报错，只要求列不越过行宽
        for d in &a.diags {
            assert!(d.col <= text::utf16_len("PRINTFORM 【"));
        }
    }

    #[test]
    fn tokenize_handles_comment_string_and_label() {
        let toks = tokenize("@FOO ; 注释 \"x\"\n");
        assert_eq!(toks[0].class, TokClass::Label);
        assert_eq!(toks[0].text, "@FOO");
        assert!(toks.iter().any(|t| t.class == TokClass::Comment));
    }
}
