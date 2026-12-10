//! ERB 语言服务的**纯判据层**。
//!
//! 设计纪律：本模块只认字符串与索引，不认 LSP 类型、
//! 不认文件 IO、不认 Monaco/编辑器。协议翻译在 `backend.rs`。这样每一条判据都能独立单测，
//! 也不会出现「两份词表漂移」——所有候选都从 vendored 词表派生，这里一个词都不手抄。
//!
//! 语义真源（全部来自 vendor/erbcc-lang，零拷贝编译期嵌入）：
//! - 词法：`ErbLexer::analyse` + `LexerConfig::default()`（= Emuera 默认口径）
//! - 内建函数：`BuiltinTable`（vendor 的 builtins.tsv，单源 = core-vm Builtins.registry）
//! - 指令/别名：`OpcodeTable`（vendor 的 opcodes.tsv，单源 = Opcode.NAMES + StatementAliases.ALL）

use std::sync::OnceLock;

use erbcc_lang::lexer::{flag, CharStream, ErbLexer, LexEnd, LexError, Token, TokKind};
use erbcc_lang::tables::{BuiltinTable, OpcodeTable};

/// 内建函数表（编译期嵌入，进程内一次解析）。
fn builtins() -> &'static BuiltinTable {
    static T: OnceLock<BuiltinTable> = OnceLock::new();
    T.get_or_init(|| {
        BuiltinTable::from_tsv(include_str!("../vendor/erbcc-lang/tests/data/builtins.tsv"))
            .expect("builtins.tsv 随仓，必须可解析")
    })
}

/// 指令表（编译期嵌入，进程内一次解析）。
fn opcodes() -> &'static OpcodeTable {
    static T: OnceLock<OpcodeTable> = OnceLock::new();
    T.get_or_init(|| {
        OpcodeTable::from_tsv(include_str!("../vendor/erbcc-lang/tests/data/opcodes.tsv"))
            .expect("opcodes.tsv 随仓，必须可解析")
    })
}

// ---------------------------------------------------------------------------
// 诊断
// ---------------------------------------------------------------------------

/// 一条诊断的**协议无关**投影。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: u32,
    /// UTF-16 code unit 列（与 LSP `Position.character` 同口径）。
    pub character: u32,
    pub message: String,
    pub severity: Severity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// 逐物理行跑词法器，收集错误。
///
/// 为什么按物理行而不是逻辑行：LSP 的 `didChange` 给的是整篇文本 + 行号，诊断必须落在
/// 编辑器看到的物理行上。`ErbLexer::analyse` 以 `LexEnd::EoL` 结束，喂单行正好。
/// 跨行结构（FORM 多行、续行）的语义诊断留给后续接 erbcc 编译链，原型只做词法层。
pub fn diagnose(text: &str) -> Vec<Diagnostic> {
    let lexer = ErbLexer::new(Default::default());
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        // 去掉行尾 CR（Windows 文本）；列号口径仍按 UTF-16，与 erbcc 一致。
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let mut st = CharStream::new(line);
        let line_no = i as i32 + 1;
        if let Err(e) = lexer.analyse(&mut st, LexEnd::EoL, flag::NONE, line_no) {
            out.push(diag_from_lex(&e));
        }
    }
    out
}

fn diag_from_lex(e: &LexError) -> Diagnostic {
    Diagnostic {
        line: e.line_no.saturating_sub(1) as u32,
        character: e.column.max(0) as u32,
        message: e.message.clone(),
        severity: Severity::Error,
    }
}

// ---------------------------------------------------------------------------
// 补全
// ---------------------------------------------------------------------------

/// 一条补全候选的**协议无关**投影。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    pub kind: CompletionKind,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Function,
    Statement,
    Keyword,
}

/// 给定当前行与光标列，返回补全候选。
///
/// 位置门（抄 kojo completion 的纪律）：
/// - 行首（光标前只有空白）⇒ 给指令 + 内建函数 + 变量族关键字；
/// - 非行首 ⇒ 只给内建函数（表达式位），不给指令，避免 `PRINT "ADDCHARA"` 里也冒出语句。
/// - 字符串字面量内 ⇒ 不补（原型用「前面有未闭合引号」近似）。
pub fn complete(text: &str, line: u32, character: u32) -> Vec<Completion> {
    // 空文档 / 行号越界都按「空行」处理（客户端刚 didOpen 的空文件常见）。
    let raw = text.lines().nth(line as usize).unwrap_or("");
    let source = raw.strip_suffix('\r').unwrap_or(raw);
    // 光标列是 UTF-16 口径；Rust str 是字节，按 char 走并在末尾 clamp。
    let before: String = source.chars().take(character as usize).collect();
    if inside_string(&before) {
        return Vec::new();
    }
    // 行首位 = 光标前除了「正在输入的那个词」之外只剩空白（或 @ / # 前缀）。
    // 这样输入 "PR" 时光标在词尾仍算行首，指令候选才会出现。
    let head = before.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_');
    let at_line_start = head.trim().is_empty()
        || head.trim_end().ends_with('@')
        || head.trim_end().ends_with('#');

    let mut out = Vec::new();
    if at_line_start {
        for a in opcodes().aliases() {
            out.push(Completion {
                label: a.name.clone(),
                kind: CompletionKind::Statement,
                detail: format!("指令 · opcode {}", a.opcode),
            });
        }
        for (name, slot) in variable_keywords() {
            out.push(Completion {
                label: (*name).to_string(),
                kind: CompletionKind::Keyword,
                detail: format!("变量族关键字 · {slot}"),
            });
        }
    }
    for row in builtins().rows() {
        if row.placeholder {
            continue; // 未落地的能力不进候选（与原表纪律一致）
        }
        let argc = if row.max_args < 0 {
            format!("≥{}", row.min_args)
        } else if row.min_args == row.max_args {
            format!("{}", row.min_args)
        } else {
            format!("{}..{}", row.min_args, row.max_args)
        };
        out.push(Completion {
            label: row.name.clone(),
            kind: CompletionKind::Function,
            detail: format!("内建函数 · {} → {} · {} 参", row.name, row.ret_type, argc),
        });
    }
    out
}

/// 变量族关键字的**保底名单**。
///
/// 关键字的真源是项目里的 CSV/.als（erbcc-rs 的 `KeywordTables::load(csv_dir)`），
/// LSP 原型没有项目上下文，不能假装装载了它。这里只给「族头名」这一类在任何项目都成立、
/// 且与具体 CSV 内容无关的名字；项目级关键字（如 `ABL` 下的具体技能名）留给后续接
/// `KeywordTables` 后注入 —— 与 kojo「未注入 = 零候选，不猜」同一条纪律：
/// 宁可补得少，不许猜一个像的塞进去。
fn variable_keywords() -> &'static [(&'static str, &'static str)] {
    static KW: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    &KW.get_or_init(|| {
        const FAMILY_HEADS: &[&str] = &[
            "ABL", "EXP", "TALENT", "PALAM", "MARK", "ITEM", "BASE", "SOURCE", "EX",
            "EQUIP", "TEQUIP", "FLAG", "TFLAG", "CFLAG", "TCVAR", "CSTR", "STAIN",
            "SAVESTR", "GLOBAL", "GLOBALS", "DAY", "TIME", "MONEY",
        ];
        FAMILY_HEADS.iter().map(|&n| (n, n)).collect()
    }) as &'static [(&'static str, &'static str)]
}

/// 一个近似的「光标是否在字符串里」判据：数未闭合的半角双引号。
/// erbcc 词法器对引号有完整规则；原型用轻量判据做位置门，不冒充语义。
fn inside_string(before: &str) -> bool {
    let mut open = false;
    let mut it = before.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                it.next();
            }
            '"' => open = !open,
            _ => {}
        }
    }
    open
}

// ---------------------------------------------------------------------------
// 悬停
// ---------------------------------------------------------------------------

/// 光标处 token 的描述（协议无关）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverInfo {
    pub word: String,
    pub detail: String,
}

pub fn hover(text: &str, line: u32, character: u32) -> Option<HoverInfo> {
    let raw = text.lines().nth(line as usize)?;
    let source = raw.strip_suffix('\r').unwrap_or(raw);
    // 光标处的词用「文本判据」取，不依赖词法 token 命中：
    // 光标停在词尾/词中/词后都能拿到同一个词，比 token 闭区间稳。
    let word = word_at(source, character)?;

    // 内建函数优先（表里有参数语义），再指令，最后词法类型。
    if let Some(row) = builtins().get(&word) {
        let argc = if row.max_args < 0 {
            format!("≥{}", row.min_args)
        } else {
            format!("{}..{}", row.min_args, row.max_args)
        };
        return Some(HoverInfo {
            word: word.clone(),
            detail: format!("内建函数 `{word}` → {} · {argc} 参（源：erbcc builtins.tsv）", row.ret_type),
        });
    }
    if let Some(a) = opcodes().alias(&word) {
        return Some(HoverInfo {
            word: word.clone(),
            detail: format!("指令 `{word}` → opcode {} / variant {}（源：erbcc opcodes.tsv）", a.opcode, a.variant),
        });
    }
    // 表外词：先问词法器它是什么 token（同一行重跑一次，判据仍来自 erbcc-rs）；
    // 词法器没给出匹配就按文本形态兜底，不猜语义。
    let kind = tokenize_line(source, line as i32 + 1)
        .and_then(|ts| ts.into_iter().find(|t| t.text == word).map(|t| t.kind))
        .map(|k| match k {
            TokKind::Ident => "标识符",
            TokKind::Int => "整数",
            TokKind::Float => "浮点",
            TokKind::Str => "字符串",
            TokKind::Op => "运算符",
            TokKind::Sym => "符号",
            TokKind::Form => "FORM 串",
        })
        .unwrap_or_else(|| {
            if word.chars().all(|c| c.is_ascii_digit()) {
                "整数"
            } else {
                "标识符"
            }
        });
    Some(HoverInfo { word, detail: format!("词法 token：{kind}") })
}

// ---------------------------------------------------------------------------
// 定义跳转（本文件内的 @LABEL）
// ---------------------------------------------------------------------------

/// 一个标注位置的**协议无关**投影（0 基行、UTF-16 列）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub line: u32,
    pub character: u32,
    pub length: u32,
}

/// 找光标处 `@LABEL` / `CALL LABEL` 的同类名字在本文件的定义处。
///
/// 原型只做「文本级同名跳转」：收集所有 `@NAME` 定义行，光标处若是标识符且在别处有定义，
/// 就跳过去。不解析调用关系（那是 Era IR 的活）。
pub fn definition(text: &str, line: u32, character: u32) -> Option<Location> {
    let lines: Vec<&str> = text.lines().collect();
    let raw = *lines.get(line as usize)?;
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    let name = word_at(line, character)?;
    if name.is_empty() {
        return None;
    }
    let upper = name.to_ascii_uppercase();
    for (i, l) in lines.iter().enumerate() {
        let l = l.strip_suffix('\r').unwrap_or(l);
        let s = l.trim_start();
        if let Some(rest) = s.strip_prefix('@') {
            let def_name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if def_name.to_ascii_uppercase() == upper {
                let col = l.find('@').unwrap_or(0) as u32;
                return Some(Location { line: i as u32, character: col, length: def_name.len() as u32 });
            }
        }
    }
    None
}

fn word_at(line: &str, character: u32) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let at = (character as usize).min(chars.len());
    if at == 0 || at > chars.len() {
        return None;
    }
    // 光标在词尾时取前一个字符
    let idx = if at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
        at
    } else {
        at - 1
    };
    let start = (0..=idx).rev().take_while(|&i| chars[i].is_alphanumeric() || chars[i] == '_').last()?;
    Some(chars[start..=idx].iter().collect())
}

/// 供单测与后端共用的「单行 tokenize」薄封装。
pub fn tokenize_line(line: &str, line_no: i32) -> Option<Vec<Token>> {
    let lexer = ErbLexer::new(Default::default());
    let mut st = CharStream::new(line);
    lexer.analyse(&mut st, LexEnd::EoL, flag::NONE, line_no).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnose_clean_line_has_no_error() {
        assert!(diagnose("PRINT 1\r\n").is_empty());
    }

    #[test]
    fn diagnose_unclosed_string_is_error() {
        let d = diagnose("PRINTL \"oops\n");
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].line, 0);
        assert_eq!(d[0].severity, Severity::Error);
    }

    #[test]
    fn diagnose_line_number_is_zero_based() {
        let d = diagnose("PRINT 1\nPRINTL \"bad\n");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].line, 1);
    }

    #[test]
    fn completion_at_line_start_has_statements() {
        let c = complete("PR", 0, 2);
        assert!(c.iter().any(|x| x.kind == CompletionKind::Statement));
    }

    #[test]
    fn completion_inside_string_is_empty() {
        let c = complete("PRINTL \"AB", 0, 9);
        assert!(c.is_empty(), "{:?}", c);
    }

    #[test]
    fn completion_from_single_source_has_builtins() {
        let c = complete("", 0, 0);
        assert!(c.iter().any(|x| x.label == "ABS" && x.kind == CompletionKind::Function));
        assert_eq!(builtins().len(), builtins().rows().len());
    }

    #[test]
    fn hover_builtin_has_signature() {
        let h = hover("RESULT = ABS(-3)", 0, 11).expect("hover");
        assert!(h.detail.contains("内建函数"), "{}", h.detail);
        assert!(h.detail.contains("ABS"));
    }

    #[test]
    fn definition_jumps_to_at_label() {
        let text = "@FOO\nRETURN\nCALL FOO\n";
        let loc = definition(text, 2, 9).expect("definition");
        assert_eq!(loc.line, 0);
        assert_eq!(loc.character, 0);
    }
}
