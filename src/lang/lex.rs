//! 单文件分析 —— 逻辑行 → 语句解析 → 诊断 / 符号 / 调用点。
//!
//! 诊断判据**不是**启发式：直接跑编译器的 `StmtParser::parse_logical_line`，配 `_Rename.csv` 改名表与 ERH 宏表。
//!
//! # 位置模型（唯一基准）
//!
//! 编译器给的一切位置都是「**逻辑行内容**（`LogicalLine.content`）内的 offset」，而逻辑行内容是：
//! 1. 物理行**剥掉行首空白与注释前缀**之后的余下部分（`LogicalLineReader` 的 `text[ws..]`）；
//! 2. `{}` 连续块则把块内多行用连接符拼成一条（`replace_continuation_br` 去引号后是一个空格），再剥行首空白。
//!
//! 所以「逻辑行 offset」与「编辑器里的 (物理行, UTF-16 列)」**不是同一个坐标系**。旧实现直接把
//! offset 当物理列用，于是：有缩进的行整列偏左（缩进宽度）；`{}` 块内的位置被 clamp 到右花括号
//! 那一行的行尾（行、列双错）。
//!
//! 这里把换算收敛成 [`LineMap`]：**分析期一次性把 offset 折成 `(物理行, UTF-16 列)`**，
//! [`Definition`] / [`CallSite`] / [`Diagnostic`] 一律只存折好的坐标。下游（nav / hover /
//! semantic / codeLens / 跨文件跳转）不再需要目标行原文，也就不会再出现「索引行号 + 缓冲区文本」混算。
//!
//! [`LineMap::build`] 的重建规则与读取器逐条对齐（单行直配 → 向前找 `{` 行 → 段表后缀校验），
//! 校验不过就**降级为单行映射**（与旧行为一致、绝不更坏），并把计数留在
//! [`FileAnalysis::unmapped_lines`] 上 —— corpus 闸断言它为 0，防「位置模型悄悄失效」。

use std::collections::BTreeSet;

use erbcc_lang::lexer::{is_identifier_terminator, CharStream, ErbLexer, FormEnd, LineKind, LexError};
use erbcc_lang::logical::LogicalLineReader;

use crate::lang::LangHost;
use crate::text;

const FULLWIDTH_SPACE: char = '\u{3000}';
const BOM: char = '\u{FEFF}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sev {
    Error,
    Warning,
    Info,
}

/// 一条诊断（位置已折成物理行 + UTF-16 列）。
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
    /// `@@NAME` 函数标签
    Function,
    /// `$NAME` 跳转标签
    GotoLabel,
    /// `#FUNCTION` / `#FUNCTIONS` 原型
    FunctionProto,
    /// `#DIM` / `#DIMS` 一类变量声明
    Variable,
    /// `#DEFINE` 宏
    Macro,
}

/// `#DIM` 的作用域：文件级 = 全局变量，函数体内 = 局部变量（Emuera 口径）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VarScope {
    /// 文件级 `#DIM`（第一个 `` 之前）：全项目可见
    Global,
    /// 函数体内 `#DIM`：仅本函数可见
    #[default]
    Local,
}

/// 一个定义点。`decl_line` / `col` / `end_col` 是**物理行与 UTF-16 列**，可直接上协议。
#[derive(Clone, Debug)]
pub struct Definition {
    pub name: String,
    pub kind: DefKind,
    /// 仅 [`DefKind::Variable`] 有意义。
    pub scope: VarScope,
    pub decl_line: u32,
    pub col: u32,
    pub end_col: u32,
    /// 形参个数；`-1` = 未知（无原型）。
    pub argc: i32,
    /// 形参名（有原型时）。
    pub params: Vec<String>,
    /// 仅 [`DefKind::Variable`] 有意义：`#DIM*` 的修饰符位集（CONST/SAVEDATA/…）。
    pub flags: crate::lang::vars::VarFlags,
    /// 仅 [`DefKind::Variable`] 有意义：`DIM` / `DIMS` / `DIMF`。
    pub dim: crate::lang::vars::DimKind,
}

/// 一处调用/引用。
#[derive(Clone, Debug)]
pub struct CallSite {
    pub name: String,
    pub line: u32,
    pub col: u32,
    pub end_col: u32,
    /// 实参个数（`-1` 未知，如 `CALLFORM` 拼名）。
    pub argc: i32,
    /// 是否 `CALL`/`JUMP` 一类的标签跳转（用于「跳转去 @ 还是 $」的判别）。
    pub label_target: bool,
}

/// 一个文件的分析产物。
#[derive(Clone, Debug, Default)]
pub struct FileAnalysis {
    pub diags: Vec<Diagnostic>,
    pub defs: Vec<Definition>,
    pub calls: Vec<CallSite>,
    /// 本文件声明的**用户方法名**（大写）：`#FUNCTION NAME(...)` 的 NAME，以及写在
    /// `@FOO(args)` 体内的**无名** `#FUNCTION`（Emuera 用它把当前函数声明成方法）。
    /// 这是语句解析器 `with_user_methods` 的唯一合法来源。
    pub method_protos: std::collections::BTreeSet<String>,
    /// `LineMap` 降级为单行映射的逻辑行数。corpus 闸断言为 0（防位置模型悄悄失效）。
    pub unmapped_lines: usize,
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

    /// 本文件里名字等于 `name_upper` 的**全部**定义（`#FUNCTION` 原型 + `` 实现是两处）。
    pub fn defs_of<'a>(&'a self, name_upper: &'a str) -> impl Iterator<Item = &'a Definition> + 'a {
        self.defs.iter().filter(move |d| d.name.to_ascii_uppercase() == name_upper)
    }

    pub fn calls_of<'a>(&'a self, name_upper: &'a str) -> impl Iterator<Item = &'a CallSite> + 'a {
        self.calls.iter().filter(move |c| c.name.to_ascii_uppercase() == name_upper)
    }

    pub fn is_clean(&self) -> bool {
        self.diags.is_empty()
    }
}

// ---------------------------------------------------------------------------
// 逻辑行 offset → 物理 (行, UTF-16 列)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Seg {
    /// 该段在 content 内的字节区间 `[cs, ce)`
    cs: usize,
    ce: usize,
    /// 对应物理行
    phys: u32,
    /// 该段内容在物理行内的起始字节
    pbase: usize,
}

#[derive(Debug)]
enum LineMapKind {
    /// content == physical[line][base..]
    Single { line: u32, base: usize },
    /// `{}` 连续块：多段拼接
    Segments(Vec<Seg>),
}

/// 一条逻辑行的坐标换算表。
#[derive(Debug)]
struct LineMap {
    kind: LineMapKind,
    /// content 的字节长度（offset 上限）
    len: usize,
}

impl LineMap {
    /// 建表。返回 `(map, resolved)`：`resolved=false` 表示只能降级成单行映射。
    ///
    /// 输入只有三个**权威**事实：物理行、上游读取器给的 `phys_span`、逻辑行 `content`。
    /// 恢复规则就是读取器自己那条（`logical.rs:400-453`）：
    ///
    /// ```text
    /// sb   = concat(physical[k] + joiner for k in span.0+1 .. span.1)   // 块内各行原样
    /// ws   = skip_ws_fast(sb)                                          // 整块行首空白/注释
    /// content == &sb[ws..]
    /// ```
    ///
    /// 旧实现不知道块在哪，只能「从 `line_no` 向前扫最多 4096 行找一行孤立的 `{`，再把候选行拼起来
    /// 要求 content 是它的后缀」——多一份启发式、多一个窗口常量。上游 `3fcd36e00` 把 `phys_span`
    /// 导出之后，这些都能删掉：块首块尾是**读出来的**，不是**猜出来的**。
    fn build(
        physical: &[String],
        span: (u32, u32),
        content: &str,
        full_space: bool,
        debug_mode: bool,
        joiner: &str,
    ) -> (Self, bool) {
        let len = content.len();
        let (first, last) = (span.0, span.1);
        let single = |line: u32, base: usize| LineMap {
            kind: LineMapKind::Single { line, base },
            len,
        };

        // 单行逻辑行：content 就是该物理行去掉行首空白（与首行 BOM）之后的部分。
        if first == last {
            let phys0 = physical.get(last as usize).map(String::as_str).unwrap_or("");
            // 读取器只对首物理行剥一个 BOM；必须先跨过 BOM 再数行首空白，
            // 否则「BOM + 缩进」会让 lead_ws_len 停在 BOM 上、整行映射降级。
            let (bom_len, body) = if last == 0 && phys0.starts_with(BOM) {
                (BOM.len_utf8(), &phys0[BOM.len_utf8()..])
            } else {
                (0, phys0)
            };
            let base = bom_len + lead_ws_len(body, full_space, debug_mode).min(body.len());
            if phys0.get(base..) == Some(content) {
                return (single(last, base), true);
            }
            if content.is_empty() {
                return (single(last, base), true);
            }
            // 走到这里说明 lead_ws_len 与读取器不一致（镜像漂移）：不猜，降级并计入 unmapped。
            return (single(last, 0), false);
        }

        // `{}` 连续块：块首块尾由 `phys_span` 给出，内容行 = (块首, 块尾) 开区间。
        if content.is_empty() || last <= first + 1 {
            return (single(last, 0), false);
        }
        let inner: Vec<u32> = ((first + 1)..last).collect();
        let mut sb = String::new();
        for &k in &inner {
            sb.push_str(physical.get(k as usize).map(String::as_str).unwrap_or(""));
            sb.push_str(joiner);
        }
        let ws = lead_ws_len(&sb, full_space, debug_mode).min(sb.len());
        if sb.get(ws..) != Some(content) {
            // 同上：镜像漂移就降级，不猜位置（错位比缺失更坏）。
            return (single(last, 0), false);
        }
        let mut segs = Vec::with_capacity(inner.len());
        let mut cur = 0usize;
        for &k in &inner {
            let line = physical.get(k as usize).map(String::as_str).unwrap_or("");
            let (pstart, pend) = (cur, cur + line.len());
            cur = pend + joiner.len();
            let cs = pstart.saturating_sub(ws);
            let ce = pend.saturating_sub(ws).min(content.len());
            if ce > cs {
                segs.push(Seg { cs, ce, phys: k, pbase: ws.saturating_sub(pstart) });
            }
        }
        if segs.is_empty() || segs[0].cs != 0 {
            return (single(last, 0), false);
        }
        (LineMap { kind: LineMapKind::Segments(segs), len }, true)
    }

    /// 该逻辑行覆盖的物理行闭区间：单行 `(n, n)`；`{}` 块 `(首行, 末行)`。

    /// content 内字节 offset → (物理行, UTF-16 列)。offset 越界按 content 长度处理。
    fn pos(&self, physical: &[String], off: usize) -> (u32, u32) {
        let off = off.min(self.len);
        match &self.kind {
            LineMapKind::Single { line, base } => (*line, col_in(physical, *line, base + off)),
            LineMapKind::Segments(segs) => {
                // 段区间按 [cs, ce] **闭**区间判定：名字的结束偏移恰好落在段尾时（最常见：
                // 段尾紧跟连接符空格），必须算在**本段的行尾**，否则会漂到下一条物理行的行首。
                for s in segs {
                    if off >= s.cs && off <= s.ce {
                        return (s.phys, col_in(physical, s.phys, s.pbase + (off - s.cs)));
                    }
                }
                // 多字节连接符落在两个段之间：归前一段的行尾（连接符没有真实字符）。
                for s in segs.iter().rev() {
                    if off >= s.ce {
                        return (s.phys, col_in(physical, s.phys, s.pbase + (s.ce - s.cs)));
                    }
                }
                match segs.first() {
                    Some(s) => (s.phys, col_in(physical, s.phys, s.pbase)),
                    None => (0, 0),
                }
            }
        }
    }
}

/// 物理行内字节偏移 → 该行的 UTF-16 列（先夹到字符边界；行尾 `\r` 不算列）。
fn col_in(physical: &[String], line: u32, byte: usize) -> u32 {
    let text = physical.get(line as usize).map(String::as_str).unwrap_or("");
    let text = text.strip_suffix('\r').unwrap_or(text);
    text::byte_to_utf16_col(text, byte as u32)
}

/// 行首空白/注释前缀的长度 —— 与读取器的 `skip_ws_fast` 逐条对齐。
///
/// 上游是私有方法，这里镜像一份；万一漂移，`build` 的单行匹配会失败 → 走段表重建 → 再失败则降级
/// （等价旧行为），不会崩、也不会比旧实现更坏；`unmapped_lines` 会把漂移暴露出来。
fn lead_ws_len(s: &str, full_space: bool, debug_mode: bool) -> usize {
    let b = s.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' => i += 1,
            b';' => {
                if debug_mode && s[i..].starts_with(";#;") {
                    i += 3;
                    continue;
                }
                if s[i..].starts_with(";!;") || s[i..].starts_with(";^;") {
                    i += 3;
                    continue;
                }
                return b.len();
            }
            _ => {
                if b[i] >= 0x80 && s[i..].starts_with(FULLWIDTH_SPACE) && full_space {
                    i += 3;
                    continue;
                }
                return i;
            }
        }
    }
    i
}

/// 重建 `{}` 连续块的段表；校验不过返回 `None`（调用方降级）。

// ---------------------------------------------------------------------------
// 分析主循环
// ---------------------------------------------------------------------------

/// 分析一个文件。`path_label` 只用于诊断文案（`LogicalLine` 的 filename）。
///
/// `user_methods` 必须是**只由 `#FUNCTION*` 声明产生的名字集合**（见 `SymbolIndex::upsert`）。
/// 注入普通 `@标签` 或变量名会让语句解析器把赋值行抢成方法调用（上游 `3fcd36e00` 已把方法分支
/// 改成「赋值两段式判不出来才算方法」，这里再收窄一次，双保险）。
pub fn analyze(
    host: &LangHost,
    user_methods: &BTreeSet<String>,
    path_label: &str,
    text_src: &str,
) -> FileAnalysis {
    let mut out = FileAnalysis::default();
    let physical = erbcc_lang::logical::split_lines(text_src);
    let full_space = host.project.lexer.system_allow_full_space;
    let debug_mode = host.project.lexer.debug_mode;
    // 连接符：与读取器同一表达式（`replace_continuation_br` 去掉引号）。
    let joiner: String = host.project.lexer.replace_continuation_br.replace('"', "");
    // `.ERH` 里首个 `@` 标签之前的 `#DIM` 才是全局变量（Emuera 装载器口径，同上游 `dim-dump`）。
    let is_erh = path_label.to_ascii_lowercase().ends_with(".erh");

    let mut reader = LogicalLineReader::with_config(
        erbcc_lang::logical::split_lines(text_src),
        path_label,
        host.project.lexer.clone(),
        host.macros().to_vec(),
    );
    let parser = host.parser(user_methods);
    let lexer = host.lexer();

    // ERB 的 `#DIM` 在文件级（第一个 `` 之前）声明的是**全局**变量，函数体内是局部变量。
    let mut in_function = false;
    // 本文件内已声明过的 `` 名（大写）→ 首次出现的物理行，用于「同文件重复定义」告警。
    let mut seen_labels: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    // 当前所在的 `@` 函数名（无名 `#FUNCTION` 要靠它确定声明的是谁）。
    let mut current_fn: Option<String> = None;
    // 下一条逻辑行可能开始的物理行：读取器的 `line_no` 在合并块上指向右花括号行，
    // 在 EOF 类错误上还会越界，所以错误定位需要这个独立锚点。
    let mut next_phys = 0u32;

    loop {
        match reader.read_logical_line() {
            Ok(Some(line)) => {
                let line_no = line.line_no.max(0) as u32;
                let span = (
                    line.phys_span.0.max(0) as u32,
                    line.phys_span.1.max(0) as u32,
                );
                let (map, resolved) =
                    LineMap::build(&physical, span, &line.content, full_space, debug_mode, &joiner);
                if !resolved {
                    out.unmapped_lines += 1;
                }
                let (renamed, spans) = host.rename_line(&line.content);

                // 一条逻辑行只解析一次：诊断、FORM 校验、调用点都吃同一个 `StmtRecord`。
                let parsed = parser.parse_logical_line(&renamed, line.kind, line.line_no);
                match &parsed {
                    Err(e) => out.diags.push(stmt_error_diag(e, &renamed, &spans, &map, &physical)),
                    Ok(rec) => {
                        if let Some(d) =
                            form_string_diag(&lexer, rec, &renamed, &spans, &map, &physical)
                        {
                            out.diags.push(d);
                        }
                    }
                }

                // 符号
                collect_defs(
                    &line.content,
                    line.kind,
                    &map,
                    &physical,
                    in_function,
                    current_fn.as_deref(),
                    is_erh,
                    &mut out,
                );

                // 同文件重复 `` 定义（跨文件重名需要装载器口径，文件级判不了）
                if line.kind == LineKind::FunctionLabel {
                    if let Some(name) = label_name(&line.content) {
                        let (l, c) = map.pos(&physical, label_name_offset(&line.content));
                        let key = name.to_ascii_uppercase();
                        match seen_labels.get(&key) {
                            Some(first) => out.diags.push(Diagnostic {
                                line: l,
                                col: c,
                                end_col: c + text::utf16_len(&name),
                                severity: Sev::Warning,
                                code: "erb-duplicate-label",
                                message: format!("函数 ${name}@@@ 在本文件第 {} 行已定义", first + 1),
                            }),
                            None => {
                                seen_labels.insert(key, l);
                            }
                        }
                    }
                }

                // 调用点（复用上面对同一条逻辑行的解析结果）
                if let Ok(rec) = &parsed {
                    collect_calls_from_record(rec, &line.content, &map, &physical, &mut out);
                }

                if line.kind == LineKind::FunctionLabel {
                    in_function = true;
                    current_fn = label_name(&line.content);
                }
                next_phys = line_no + 1;
            }
            Ok(None) => break,
            Err(e) => {
                out.diags.push(reader_error_diag(&e, next_phys, &physical));
                next_phys = next_phys.max(reader.line_no().max(0) as u32 + 1);
            }
        }
    }

    out
}

/// 语句解析错误 → 诊断。
///
/// 列的三段换算（每一步都有坑，故集中在此）：
/// 1. 编译器给的是**改名后**行内的 char 下标；
/// 2. 经 [`crate::lang::map_col_to_original`] 映回**原文**行内的字节偏移；
/// 3. 再由 [`LineMap`] 折成物理行 + UTF-16 列。
fn stmt_error_diag(
    e: &erbcc_lang::stmt::StmtError,
    renamed_line: &str,
    spans: &[crate::lang::RenameSpan],
    map: &LineMap,
    physical: &[String],
) -> Diagnostic {
    let new_byte = char_index_to_byte(renamed_line, e.col.max(0) as usize);
    let old_byte = crate::lang::map_col_to_original(spans, new_byte);
    let (line, col) = map.pos(physical, old_byte);
    let line_len = line_utf16_len(physical, line);
    Diagnostic {
        line,
        col,
        end_col: (col + 1).min(line_len.max(col)),
        severity: Sev::Error,
        code: "erb-syntax",
        // 上游把行内哨兵字符原样写进消息（`"…は代入演算子として認識できません"` 里的那个字符
        // 其实是 EOS `\u{0}`）。编辑器里会显示成一个空白/方框，看不出发生了什么 —— 换成可读写法。
        message: e.message.replace('\u{0}', "行末(EOS)"),
    }
}

fn line_utf16_len(physical: &[String], line: u32) -> u32 {
    let t = physical.get(line as usize).map(String::as_str).unwrap_or("");
    let t = t.strip_suffix('\r').unwrap_or(t);
    text::utf16_len(t)
}

/// FORM 串校验：**只在语句类别确认实参是 FORM 串时**才跑格式化串词法。
///
/// 判据本身是编译器的：`args.rs:505` 就是 `analyse_formatted_string(st, FormEnd::EoL, false, line)`。
fn form_string_diag(
    lexer: &ErbLexer,
    rec: &erbcc_lang::stmt::StmtRecord,
    renamed_line: &str,
    spans: &[crate::lang::RenameSpan],
    map: &LineMap,
    physical: &[String],
) -> Option<Diagnostic> {
    let row = crate::lang::tables::functables().code_of(&rec.code)?;
    // 两类「实参是 FORM 字面量」的形态：
    //  1. `PRINTFORM*` 家族：`CodeRow.arg_type` 是 `PRINT`，真实实参型在 `PrintSpec` 里；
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
    let e = lexer.analyse_formatted_string(&mut st, FormEnd::EoL, false, 0).err()?;

    // 实参在（改名后的）行内的起点：优先用「指令词之后的实参锚点」，退化为查找。
    let arg_start = arg_anchor(renamed_line, &rec.arg_text)
        .or_else(|| renamed_line.find(&rec.arg_text))
        .unwrap_or(0);
    let in_arg = char_index_to_byte(&rec.arg_text, e.column.max(0) as usize);
    let old_byte = crate::lang::map_col_to_original(spans, arg_start + in_arg);
    let (line, col) = map.pos(physical, old_byte);
    let line_len = line_utf16_len(physical, line);
    Some(Diagnostic {
        line,
        col,
        end_col: (col + 1).min(line_len.max(col)),
        severity: Sev::Error,
        code: "erb-form-string",
        message: e.message.clone(),
    })
}

/// 实参原文在行内的锚点：指令词（第一个标识符）之后跳过空白处的替换起点。
///
/// 为什么不用 `find`：`find` 是子串搜索，会命中更早出现的同样文本（注释、字符串、更长的标识符）。
fn arg_anchor(line: &str, arg_text: &str) -> Option<usize> {
    let head_len = line.find(|c: char| is_identifier_terminator(c)).unwrap_or(line.len());
    let mut i = head_len;
    while i < line.len() {
        let c = line[i..].chars().next()?;
        if !c.is_whitespace() {
            break;
        }
        i += c.len_utf8();
    }
    // 只有「从锚点开始就是实参原文」才采信（否则交给调用方退化处理）。
    line[i..].starts_with(arg_text).then_some(i)
}

/// `@@NAME` / `$NAME` 行里的名字（不含前缀与形参表）。
fn label_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    let body = trimmed.strip_prefix('@')?;
    let n = body.find(|c: char| is_identifier_terminator(c)).unwrap_or(body.len());
    if n == 0 {
        return None;
    }
    Some(body[..n].to_string())
}

/// `@@NAME` 行里名字的起始字节偏移（相对 content）。
fn label_name_offset(raw: &str) -> usize {
    let trimmed = raw.trim_start();
    let indent = raw.len() - trimmed.len();
    indent + 1
}

/// char 下标 → 字节偏移（越界则返回串长）。
fn char_index_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map(|(i, _)| i).unwrap_or(s.len())
}

/// 读取器错误的定位。
///
/// `LexError.line_no` 在「块没闭合」这类**以 EOF 结尾**的错误上等于 `next_no`（越界行号），
/// 旧实现会因此把错误挂到不存在（或被 `diagnostics_of` 直接丢弃）的行上。这里改用
/// `next_phys`：本次调用消费的**第一条**物理行 —— 也就是 `{` 所在行。
fn reader_error_diag(e: &LexError, next_phys: u32, physical: &[String]) -> Diagnostic {
    let last = (physical.len() as u32).saturating_sub(1);
    let reported = e.line_no.max(0) as u32;
    let line = if reported > last { next_phys.min(last) } else { reported };
    let line_len = line_utf16_len(physical, line);
    let col = (e.column.max(0) as u32).min(line_len);
    Diagnostic {
        line,
        col,
        end_col: (col + 1).min(line_len.max(col)),
        severity: Sev::Error,
        code: "erb-structure",
        message: e.message.clone(),
    }
}

// ---------------------------------------------------------------------------
// 符号抽取
// ---------------------------------------------------------------------------

/// `#DIM` 家族的前置修饰符（语料实测 + Emuera 文档）。
///
/// 语料分布（4,517 文件）：`CONST` 11,653 / `DYNAMIC` 9,736 / `SAVEDATA` 868 /
/// `REF` 732 / `CHARADATA` 93。只有在修饰符**后面还有别的标识符**时才剥
/// （`#DIM CONST` 这种把 CONST 当变量名的写法要保住）。

#[allow(clippy::too_many_arguments)]

fn collect_defs(
    raw: &str,
    kind: LineKind,
    map: &LineMap,
    physical: &[String],
    in_function: bool,
    current_fn: Option<&str>,
    is_erh: bool,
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
            push_def(
                out,
                map,
                physical,
                name,
                if kind == LineKind::FunctionLabel {
                    DefKind::Function
                } else {
                    DefKind::GotoLabel
                },
                VarScope::Local,
                lead + prefix.len(),
                name_len,
                argc,
                params,
            );
        }
        LineKind::Sharp => collect_sharp(raw, lead, map, physical, in_function, current_fn, is_erh, out),
        LineKind::Code => {}
    }
}

fn push_def(
    out: &mut FileAnalysis,
    map: &LineMap,
    physical: &[String],
    name: &str,
    kind: DefKind,
    scope: VarScope,
    start: usize,
    name_len: usize,
    argc: i32,
    params: Vec<String>,
) {
    if name.is_empty() {
        return;
    }
    let (line, col) = map.pos(physical, start);
    let (_, end_col) = map.pos(physical, start + name_len);

    out.defs.push(Definition {
        flags: crate::lang::vars::VarFlags::default(),
        dim: crate::lang::vars::DimKind::default(),
        name: name.to_string(),
        kind,
        scope,
        decl_line: line,
        col,
        end_col: end_col.max(col),
        argc,
        params,
    });
}

/// `#FUNCTION` / `#DIM` / `#DEFINE` 一类声明行。
fn collect_sharp(
    raw: &str,
    lead: usize,
    map: &LineMap,
    physical: &[String],
    in_function: bool,
    current_fn: Option<&str>,
    is_erh: bool,
    out: &mut FileAnalysis,
) {
    let body = &raw[lead..];
    let word_len = body.find(|c: char| c.is_whitespace() || c == '(').unwrap_or(body.len());
    let directive = body[..word_len].to_ascii_uppercase();
    let rest_raw = &body[word_len..];
    let rest = rest_raw.trim_start();
    let rest_lead = lead + word_len + (rest_raw.len() - rest.len());

    match directive.as_str() {
        "#FUNCTION" | "#FUNCTIONS" | "#FUNCTIONF" => {
            let name_len = rest.find(|c: char| is_identifier_terminator(c)).unwrap_or(rest.len());
            let name = &rest[..name_len];
            if name.is_empty() {
                // 无名形式：`@FOO(args)` 体内写一行 `#FUNCTION`，声明的是**当前函数**。
                // 语料里 5,174 处全是这种写法（`#FUNCTION NAME` 的命名形式罕见）。
                if let Some(f) = current_fn {
                    out.method_protos.insert(f.to_ascii_uppercase());
                }
                return;
            }
            out.method_protos.insert(name.to_ascii_uppercase());
            let params = parse_param_list(&rest[name_len..]);
            let argc = params.len() as i32;
            push_def(
                out,
                map,
                physical,
                name,
                DefKind::FunctionProto,
                VarScope::Local,
                rest_lead,
                name_len,
                argc,
                params,
            );
        }
        "#DEFINE" => {
            let name_len = rest.find(|c: char| is_identifier_terminator(c)).unwrap_or(rest.len());
            if name_len == 0 {
                return;
            }
            push_def(
                out,
                map,
                physical,
                &rest[..name_len],
                DefKind::Macro,
                VarScope::Local,
                rest_lead,
                name_len,
                -1,
                Vec::new(),
            );
        }
        d if d.starts_with("#DIM") => {
            // 变量声明只有一份解析实现（`lang::vars`，与上游 `parse_dim_decl` 对齐）。
            let Some(decl) = crate::lang::vars::parse_dim_decl(raw) else { return };
            // 作用域口径与上游 `dim-dump` 一致：`.ERH` 首个 `@` 标签之前 = 全局（跨文件可见）；
            // 其余（函数体内，或 `.ERB` 首个标签之前 —— 原版装载会报错的那类）一律文件私有。
            // 把 `.ERB` 的那类当全局会让别的文件看见本不该存在的变量。
            let scope = if is_erh && !in_function { VarScope::Global } else { VarScope::Local };
            push_var_def(out, map, physical, &decl, scope);
        }
        _ => {}
    }
}

/// 变量声明 → 定义（名字偏移直接用解析器给的字节位置，不再二次切分）。
fn push_var_def(
    out: &mut FileAnalysis,
    map: &LineMap,
    physical: &[String],
    decl: &crate::lang::vars::DimDecl,
    scope: VarScope,
) {
    push_def(
        out,
        map,
        physical,
        &decl.name,
        DefKind::Variable,
        scope,
        decl.name_at,
        decl.name_len,
        -1,
        Vec::new(),
    );
    if let Some(d) = out.defs.last_mut() {
        d.flags = decl.flags;
        d.dim = decl.kind;
    }
}

/// `#DIM` 声明 → `[(名字, 相对 rest 的字节偏移)]`。
///
/// 三条口径（旧实现只做了最后一条，于是 `#DIM CONST X = GETNUM(…)` 会把 `CONST` 与
/// 初始化表达式里的 `GETNUM` 都当变量名；语料 12,433 条含 `=` 的 `#DIM` 行受累）：
/// 1. 名字区截止到**第一个顶层 `=`** —— 之后是初始化表达式，不产生名字；
/// 2. 先剥前置修饰符（[`DIM_MODIFIERS`]，仅当后面还有标识符）；
/// 3. 名字区内按 `,` 分段，每段取首个标识符；纯数字是维度，跳过。

/// 在**顶层**（不在括号里）找第一个 `=`，返回 `(左, 右)`（`=` 归右侧）。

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
            p.split('=').next().unwrap_or(p).trim().to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// 抽调用点 —— **用编译器的语句分类**，不用「名字后面跟括号」这种启发式。
///
/// 位置来自**锚点**（语句词 / 实参起点），不用 `find` 子串搜索：`find` 会命中更早出现的
/// 同样文本（`CALL FOO ; FOO`、`TALENT:FOO` 里的 `FOO`）。
///
/// **只收语句级调用**：`CALL NAME` / `NAME 实参`（后者是 Emuera 的语句级用户函数调用写法）。
/// 表达式位调用（`X = NAME(1, 2)`）不进索引 —— 它只存在于实参原文里，要靠文本启发式捞，
/// 而实参原文在 PRINTFORM 这类语句里是显示文本，捞出来全是假名字（语料实测 74 处）。
fn collect_calls_from_record(
    rec: &erbcc_lang::stmt::StmtRecord,
    raw: &str,
    map: &LineMap,
    physical: &[String],
    out: &mut FileAnalysis,
) {
    // 语义要分清：`CALL FOO` 的目标是**函数** `@@FOO`，`JUMP $LOOP` 的目标才是 `$` 标签。
    const CALL_OPS: &[&str] = &["CALL", "CALLSHARP", "TRYCALL"];
    const GOTO_OPS: &[&str] = &["JUMP", "GOTO", "TRYJUMP", "TRYGOTO"];

    let is_call = CALL_OPS.contains(&rec.code.as_str());
    let is_goto = GOTO_OPS.contains(&rec.code.as_str());
    let label_target = is_goto;

    // (名字, 名字在 content 内的字节起点)
    let (name, at) = if rec.class == "MethodStmt" {
        // 语句级用户函数调用：名字就是语句词，位于 content 起点。
        match rec.extra.strip_prefix("label=") {
            Some(n) if !n.is_empty() => (n.to_string(), 0usize),
            _ => return,
        }
    } else if is_call || is_goto {
        let arg = rec.arg_text.as_str();
        let arg_at = arg_anchor(raw, arg).or_else(|| raw.find(arg)).unwrap_or(0);
        // 实参内：跳过空白与 ``/`$` 前缀再取标识符。
        let mut k = 0usize;
        while k < arg.len() {
            let c = arg[k..].chars().next().unwrap_or(' ');
            if c.is_whitespace() || c == '@' || c == '$' {
                k += c.len_utf8();
            } else {
                break;
            }
        }
        let tail = &arg[k..];
        let end = tail.find(|c: char| is_identifier_terminator(c)).unwrap_or(tail.len());
        if end == 0 {
            return;
        }
        (tail[..end].to_string(), arg_at + k)
    } else {
        return;
    };
    if name.is_empty() {
        return;
    }
    let argc = if is_call || is_goto { 0 } else { count_arg_commas(&rec.arg_text) };
    let (line, col) = map.pos(physical, at);
    let (_, end_col) = map.pos(physical, at + name.len());
    out.calls.push(CallSite {
        name,
        line,
        col,
        end_col: end_col.max(col),
        argc,
        label_target,
    });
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
// 轻量分词（高亮 / 悬停用；语义判据仍由编译器给）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokClass {
    Ident,
    Number,
    Str,
    Comment,
    Operator,
    Symbol,
    /// `@@NAME` / `$NAME` 里的名字部分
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
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> LangHost {
        LangHost::without_project()
    }

    #[test]
    fn clean_corpus_shaped_file_has_no_diagnostics() {
        let src = "@FOO\nCFLAG:夢子 = 1\nLOCALS = 2\nRESULT:100 = 3\nRETURN 1\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        assert!(a.diags.is_empty(), "{:?}", a.diags);
        assert_eq!(a.functions().count(), 1);
        assert_eq!(a.unmapped_lines, 0);
    }

    #[test]
    fn unclosed_form_string_is_reported_as_form_error() {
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
        assert_eq!(a.diags[0].col, 1);
        assert_eq!(a.diags[0].severity, Sev::Warning);
    }

    #[test]
    fn duplicate_label_inside_skipped_block_is_not_warned() {
        let src = "@FOO\nRETURN\n[SKIPSTART]\n@FOO\nRETURN\n[SKIPEND]\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        assert!(a.diags.is_empty(), "{:?}", a.diags);
    }

    #[test]
    fn unclosed_line_continuation_block_is_reported_at_open_brace() {
        let src = "{\nPRINT 1\nRETURN\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        assert_eq!(a.diags.len(), 1, "{:?}", a.diags);
        assert_eq!(a.diags[0].code, "erb-structure");
        assert_eq!(a.diags[0].line, 0, "必须报在左花括号那一行");
    }

    #[test]
    fn unclosed_block_without_trailing_newline_still_reports() {
        // 旧实现：line_no == line_count ⇒ 被 diagnostics_of 丢掉，整条错误静默消失。
        let src = "{\nPRINT 1";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        assert_eq!(a.diags.len(), 1, "{:?}", a.diags);
        assert_eq!(a.diags[0].line, 0);
    }

    #[test]
    fn unclosed_string_is_not_reported_by_statement_layer() {
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "PRINTL \"oops\n");
        assert!(a.diags.is_empty(), "{:?}", a.diags);
    }

    #[test]
    fn function_def_collects_params() {
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "@ADD(a, b=2)\nRETURN a + b\n");
        let f = a.functions().next().expect("function");
        assert_eq!(f.name, "ADD");
        assert_eq!(f.params, vec!["a", "b"]);
        assert_eq!(f.argc, 2);
        assert_eq!((f.decl_line, f.col, f.end_col), (0, 1, 4));
    }

    #[test]
    fn goto_label_and_sharp_decls_are_collected() {
        let src = "$LOOP\n#DIM A, B, 10\n#DIM C = 1\n#DIMS S\n#DEFINE MAX 3\nPRINT A\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        let labels: Vec<_> = a.defs.iter().filter(|d| d.kind == DefKind::GotoLabel).collect();
        assert_eq!(labels.len(), 1);
        let vars: Vec<_> = a.variables().map(|d| d.name.as_str()).collect();
        // `#DIM A, B, 10` 只声明 **A**：逗号后面是维度表达式（上游 `parse_dim_decl` 口径，
        // 旧实现把每个逗号段都当名字，于是 `B` 成了幽灵变量）。
        assert_eq!(vars, vec!["A", "C", "S"]);
        assert!(a.defs.iter().any(|d| d.kind == DefKind::Macro && d.name == "MAX"));
    }

    #[test]
    fn dim_modifiers_are_not_taken_as_names() {
        // 语料 11,653 处的写法：修饰符 CONST 与初始化表达式里的 GETNUM 都不该成为符号。
        let a = analyze(
            &host(),
            &BTreeSet::new(),
            "t.erb",
            "#DIM CONST C_FOO = GETNUM(TALENT, \"人类\"), 2\nPRINT C_FOO\n",
        );
        let vars: Vec<_> = a.variables().map(|d| (d.name.as_str(), d.col)).collect();
        assert_eq!(vars, vec![("C_FOO", 11)], "{vars:?}");
        assert!(!a.defs.iter().any(|d| d.name == "CONST"), "{:?}", a.defs);
        assert!(!a.defs.iter().any(|d| d.name == "GETNUM"), "{:?}", a.defs);
    }

    #[test]
    fn dim_dynamic_and_savedata_modifiers() {
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "#DIM DYNAMIC X\n#DIM SAVEDATA Y\n#DIM Z\n");
        let vars: Vec<_> = a.variables().map(|d| d.name.as_str()).collect();
        assert_eq!(vars, vec!["X", "Y", "Z"]);
    }

    #[test]
    fn columns_are_utf16_for_non_ascii_lines() {
        let src = "PRINTFORM 【\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        for d in &a.diags {
            assert!(d.col <= text::utf16_len("PRINTFORM 【"));
        }
    }

    #[test]
    fn indented_line_columns_include_the_indent() {
        // 旧实现整列偏左 = 缩进宽度。
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "@T\n\u{3000}\u{3000}ZZNOPE 1\nRETURN\n");
        let d = a.diags.first().expect("diag");
        assert_eq!(d.line, 1);
        assert!(d.col >= 10, "列必须算上 2 个全角缩进：{d:?}");
    }

    #[test]
    fn indented_definition_columns_include_the_indent() {
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "\u{3000}\u{3000}@FOO\nRETURN\n");
        let f = a.functions().next().expect("function");
        assert_eq!((f.decl_line, f.col, f.end_col), (0, 3, 6));
    }

    #[test]
    fn bom_plus_leading_indent_still_maps_columns() {
        // 回归：BOM 后的缩进曾让单行映射直接降级，符号列整体错位。
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "\u{FEFF}  @FOO\n  RETURN\n");
        assert_eq!(a.unmapped_lines, 0, "BOM + 缩进不应降级");
        let f = a.functions().next().expect("function");
        // 列按编辑器文本（BOM 占 1 个 UTF-16 单元）+ 两个空格 + 标签的 `@` 计。
        assert_eq!((f.decl_line, f.col, f.end_col), (0, 4, 7), "{f:?}");
    }

    #[test]
    fn block_definitions_map_to_real_physical_line() {
        // 合并块：读取器给的 line_no 是右花括号那行，符号必须落回 @BAR 的真行。
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "{\n@BAR\n}\n@BAZ\nRETURN\n");
        let bar = a.functions().find(|d| d.name == "BAR").expect("BAR");
        assert_eq!((bar.decl_line, bar.col, bar.end_col), (1, 1, 4), "{bar:?}");
        let baz = a.functions().find(|d| d.name == "BAZ").expect("BAZ");
        assert_eq!((baz.decl_line, baz.col), (3, 1));
        assert_eq!(a.unmapped_lines, 0);
    }

    #[test]
    fn block_with_two_inner_lines_keeps_columns() {
        // 回归：名字结束偏移恰好落在段尾（紧跟连接符空格）时，列不能漂到下一条物理行。
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "{\n@BAR\nCALL FOO\n}\n");
        let bar = a.functions().find(|d| d.name == "BAR").expect("BAR");
        assert_eq!((bar.decl_line, bar.col, bar.end_col), (1, 1, 4), "{bar:?}");
    }

    #[test]
    fn block_call_site_maps_to_real_physical_line() {
        let src = "@CALLER\n{\nCALL FOO\n}\nRETURN\n@FOO\nRETURN\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        let c = a.calls.iter().find(|c| c.name == "FOO").expect("call");
        assert_eq!((c.line, c.col, c.end_col), (2, 5, 8), "{c:?}");
        assert_eq!(a.unmapped_lines, 0);
    }

    #[test]
    fn block_diagnostic_maps_to_real_physical_line() {
        let src = "@FOO\n{\nPRINTFORM {FLAG:1\n}\nRETURN\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        assert_eq!(a.diags.len(), 1, "{:?}", a.diags);
        assert_eq!(a.diags[0].line, 2);
        assert!(a.diags[0].col >= 16, "{:?}", a.diags[0]);
    }

    #[test]
    fn call_site_position_is_anchored_not_found_by_substring() {
        // FOO 在注释里先出现：旧 find 会取到注释那处。
        let src = "@T\nCALL FOO ; FOO 在注释里\nRETURN\n";
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", src);
        let c = a.calls.iter().find(|c| c.name == "FOO").expect("call");
        assert_eq!((c.line, c.col, c.end_col), (1, 5, 8), "{c:?}");
    }

    #[test]
    fn method_stmt_call_sits_at_statement_head() {
        let mut methods = BTreeSet::new();
        methods.insert("MY_ADD".to_string());
        let a = analyze(&host(), &methods, "t.erb", "@MY_ADD(a,b)\nRETURN a\nMY_ADD 1, 2\n");
        let c = a.calls.iter().find(|c| c.name == "MY_ADD").expect("call");
        assert_eq!((c.line, c.col, c.end_col), (2, 0, 6));
        assert_eq!(c.argc, 2);
    }

    /// 与上游 `LogicalLine.phys_span` 对拍：我们自己的 `LineMap` 折出来的物理行区间，
    /// 必须和读取器现场记的一致。谁漂了都立刻红（这是「位置模型」唯一的跨实现校验）。
    ///
    /// 需要真语料（`ERATW_GAMEDIR`）；没设就跳过 —— CI 上没有语料，别把「跳过」当绿。
    /// 位置模型的唯一不变量：**逻辑行号 = `phys_span` 的末行**，且 `LineMap` 必须能解析出映射。
    ///
    /// 为什么这条最要紧：`LineMap` 现在**只吃** `phys_span`（不再向前找 `{`、不再后缀校验），
    /// 所以一旦上游改了口径，或我们镜像的 `lead_ws_len` 与读取器的 `skip_ws_fast` 不一致，
    /// `build` 会降级（`resolved=false`）—— 表现为诊断位置整体漂到行首。这条闸就是钉它。
    ///
    /// 需要真语料（`ERATW_GAMEDIR`）；没设就跳过 —— CI 上没有语料，别把「跳过」当绿。
    #[test]
    fn logical_line_maps_within_its_phys_span() {
        let Ok(root) = std::env::var("ERATW_GAMEDIR") else {
            eprintln!("跳过 logical_line_maps_within_its_phys_span：未设 ERATW_GAMEDIR");
            return;
        };
        let root = std::path::PathBuf::from(root);
        let host = LangHost::with_project(&root);
        let files = crate::lang::index::collect_sources(&root.join("ERB"));
        let step = (files.len() / 150).max(1);
        let full_space = host.project.lexer.system_allow_full_space;
        let debug_mode = host.project.lexer.debug_mode;
        let joiner: String = host.project.lexer.replace_continuation_br.replace('"', "");
        let mut checked = 0usize;
        let mut blocks = 0usize;
        let mut degraded = Vec::new();
        for p in files.iter().step_by(step) {
            let Ok(bytes) = std::fs::read(p) else { continue };
            let text = erbcc_lang::logical::decode_bytes(&bytes);
            let physical = erbcc_lang::logical::split_lines(&text);
            let mut reader = LogicalLineReader::with_config(
                erbcc_lang::logical::split_lines(&text),
                &p.to_string_lossy(),
                host.project.lexer.clone(),
                host.macros().to_vec(),
            );
            while let Ok(Some(line)) = reader.read_logical_line() {
                let span = (line.phys_span.0, line.phys_span.1);
                assert_eq!(line.line_no, span.1, "逻辑行号必须是 span 末行（原版语义）");
                assert!(span.0 <= span.1, "span 必须是有序区间：{span:?}");
                let (map, resolved) = LineMap::build(
                    &physical,
                    (span.0.max(0) as u32, span.1.max(0) as u32),
                    &line.content,
                    full_space,
                    debug_mode,
                    &joiner,
                );
                if !resolved {
                    if degraded.len() < 5 {
                        degraded.push(format!(
                            "{}:{:?}",
                            p.display(),
                            line.content.chars().take(32).collect::<String>()
                        ));
                    }
                    continue;
                }
                // 映射必须落在自己的 span 内：offset 0 → span 的内容行（块则是块首下一行）。
                let (mapped_line, _) = map.pos(&physical, 0);
                let low = if span.0 == span.1 { span.0 } else { span.0 + 1 };
                assert!(
                    mapped_line as i32 >= low && mapped_line as i32 <= span.1,
                    "{} content={:?} 映射到第 {mapped_line} 行，超出 span {span:?}",
                    p.display(),
                    line.content.chars().take(32).collect::<String>()
                );
                checked += 1;
                if span.0 != span.1 {
                    blocks += 1;
                }
            }
        }
        assert!(checked > 1_000, "样本太少：{checked} 条逻辑行");
        assert!(degraded.is_empty(), "有逻辑行映射降级（lead_ws_len 漂移？）：{degraded:#?}");
        eprintln!("对拍 {checked} 条逻辑行，其中 {blocks} 条来自连续块");
    }

    #[test]
    fn tokenize_handles_comment_string_and_label() {
        let toks = tokenize("@FOO ; 注释 \"x\"\n");
        assert_eq!(toks[0].class, TokClass::Label);
        assert_eq!(toks[0].text, "@FOO");
        assert!(toks.iter().any(|t| t.class == TokClass::Comment));
    }

    #[test]
    fn no_crlf_column_drift() {
        let a = analyze(&host(), &BTreeSet::new(), "t.erb", "@T\r\nZZNOPE 1\r\nRETURN\r\n");
        let d = a.diags.first().expect("diag");
        assert_eq!((d.line, d.col), (1, 8), "{d:?}");
    }
}
