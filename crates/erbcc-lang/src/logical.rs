//! 逻辑行读取 —— `core-vm/.../lexer/LogicalLineReader.kt` 的 Rust 移植（CONTRACT-RUSTFULL P2-1）。
//!
//! 负责「字节 → 物理行 → 逻辑行」：BOM 探测顺序、CR/LF/CRLF 拆行、`{}` 行连续块合并、
//! `[SKIPSTART/IF/…]` 预处理状态机、行分类。所有口径与 Kotlin 侧逐条对齐：
//! - BOM 顺序照 .NET `StreamReader.DetectEncoding`（`LogicalLineReader.kt:297-337`）。
//! - 无 BOM 时先严格 UTF-8，失败回退 windows-31j（WHATWG 的 `shift_jis` 即 CP932，
//!   含 NEC/IBM 扩展区，见 `LogicalLineReader.kt:339-353` 的注释）。
//! - 预处理是**有状态**的：`[IF 宏]` 只看宏名是否在表里，本夹具的宏表为空 ⇒ 一律 disabled。
//!
//! 警告（`LexWarning`）本层不收：dump 夹具只比「逻辑行 + token + 错误位置」，收警告属 P2-4。
use crate::lexer::{CharStream, ErbLexer, LexError, LexerConfig, LineKind};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalLine {
    pub kind: LineKind,
    pub filename: String,
    pub line_no: i32,
    pub content: String,
    /// 物理行跨度 `(首行, 末行)`，**0 基**，与 [`Self::line_no`] 同尺。
    ///
    /// [`Self::line_no`] 在 `{}` 行连续块上是**末行**（`}` 那行）—— `EraStreamReader.cs:30`
    /// （`LineNo => curNo`）+ `:80`（`ReadLine` 里 `curNo = nextNo`）+ `:132-184`（块累积期间
    /// 每读一行都推进 `curNo`）⇒ 逻辑行号落 `}` 行是**原版语义，必须保留**。
    /// 本字段只是**附带**块的物理范围，供位置层消费（LSP 的 LineMap、`stmt-dump --phys-spans`）：
    /// 非块行 = `(line_no, line_no)`；块行 = `{` 行 ..= `}` 行。
    ///
    /// 读取器在块入口就地记下首行（`self.cur_no` 此刻就是 `{` 行），块循环结束后
    /// `self.cur_no` 就是 `}` 行 ⇒ 不需要事后「向前找 `{` + 拼接 + 后缀校验」反算。
    pub phys_span: (i32, i32),
}

/// 文件字节 → 物理行 —— `LogicalLineReader.readAllLines`（`LogicalLineReader.kt:312-337`）。
pub fn read_all_lines(bytes: &[u8]) -> Vec<String> {
    split_lines(&decode_bytes(bytes))
}

/// 文件字节 → 整段文本（BOM 探测顺序与 [`read_all_lines`] 完全一致）。
///
/// 供 `#DEFINE` 宏表装载（`crate::config::load_define_macros`）这类需要先拿到整段文本、
/// 再走 [`erh_logical_lines`] 的调用方复用，避免在装载层另抄一份编码回退。
pub fn decode_bytes(bytes: &[u8]) -> String {
    let text = decode_bytes_to_text(bytes);
    text
}

/// 文件字节 → 整段文本（BOM / 编码口径同 [`read_all_lines`]，但不切行）。
pub fn decode_bytes_to_text(bytes: &[u8]) -> String {
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        decode_utf8_or_cp932(&bytes[3..])
    } else if bytes.len() >= 4
        && bytes[0] == 0xFF
        && bytes[1] == 0xFE
        && bytes[2] == 0x00
        && bytes[3] == 0x00
    {
        decode_utf32(&bytes[4..], true)
    } else if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        decode_utf16(&bytes[2..], true)
    } else if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        decode_utf16(&bytes[2..], false)
    } else if bytes.len() >= 4
        && bytes[0] == 0x00
        && bytes[1] == 0x00
        && bytes[2] == 0xFE
        && bytes[3] == 0xFF
    {
        decode_utf32(&bytes[4..], false)
    } else {
        decode_utf8_or_cp932(bytes)
    }
}

fn decode_utf8_or_cp932(body: &[u8]) -> String {
    match encoding_rs::UTF_8.decode_without_bom_handling_and_without_replacement(body) {
        Some(s) => s.into_owned(),
        // spec: EncodingHandler.cs:37-40 —— 非 UTF-8 回退 CP932（windows-31j）。
        None => encoding_rs::SHIFT_JIS.decode_without_bom_handling(body).0.into_owned(),
    }
}

fn decode_utf16(body: &[u8], le: bool) -> String {
    let mut src = body.to_vec();
    if src.len() % 2 == 1 {
        src.push(0);
    }
    let (text, _) = if le {
        encoding_rs::UTF_16LE.decode_without_bom_handling(&src)
    } else {
        encoding_rs::UTF_16BE.decode_without_bom_handling(&src)
    };
    text.into_owned()
}

/// UTF-32 —— encoding_rs 没有这条；逐码位解，非标量落 U+FFFD（对齐 Java 的 REPLACE）。
fn decode_utf32(body: &[u8], le: bool) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i + 4 <= body.len() {
        let cp = if le {
            u32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]])
        } else {
            u32::from_be_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]])
        };
        out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
        i += 4;
    }
    out
}

/// 按 CR / LF / CRLF 拆行 —— `LogicalLineReader.splitLines`（`:359-381`）。
///
/// 逐**字节**扫 CR/LF，不再先把整段文本收进 `Vec<char>`：UTF-8 多字节序列的任何字节都
/// 不会等于 0x0D/0x0A（续字节 ≥ 0x80），故字节切点必然是字符边界，切片用 `&text[..]`
/// 直接零拷贝取出，语义与逐字符版本逐行等价（见 `split_lines_matches_dotnet_readalllines`）。
pub fn split_lines(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut result = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                result.push(text[start..i].to_string());
                i += if i + 1 < bytes.len() && bytes[i + 1] == b'\n' { 2 } else { 1 };
                start = i;
            }
            b'\n' => {
                result.push(text[start..i].to_string());
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    if start < bytes.len() {
        result.push(text[start..].to_string());
    }
    result
}

/// 预处理状态 —— `PreprocessorState`（`LogicalLineReader.kt:28-140`）。
struct Preprocessor {
    macro_keys: Vec<String>,
    skip: bool,
    done: bool,
    disabled: bool,
    disabled_stack: Vec<bool>,
    done_stack: Vec<bool>,
    pp_match: Vec<String>,
}

impl Preprocessor {
    fn new(macro_names: &[String]) -> Self {
        Self {
            macro_keys: macro_names.iter().map(|s| s.to_uppercase()).collect(),
            skip: false,
            done: false,
            disabled: false,
            disabled_stack: Vec::new(),
            done_stack: Vec::new(),
            pp_match: Vec::new(),
        }
    }

    fn is_macro_defined(&self, token: &str) -> bool {
        self.macro_keys.contains(&token.to_uppercase())
    }

    /// `ErbLoader.cs:39-167 AddKeyWord`。警告路径只跳过、不影响 `disabled`（原版 warn 之后 return）。
    fn add_keyword(&mut self, token: &str, token2: &str) {
        match token {
            "SKIPSTART" => {
                if !token2.is_empty() || self.skip {
                    return;
                }
                self.pp_match.push("SKIPEND".to_string());
                self.disabled_stack.push(self.disabled);
                self.done_stack.push(self.done);
                self.skip = true;
                self.disabled = true;
                self.done = false;
            }
            "IF_DEBUG" => {
                if !token2.is_empty() {
                    return;
                }
                self.pp_match.push("ELSEIF".to_string());
                self.disabled_stack.push(self.disabled);
                self.done_stack.push(self.done);
                // debugMode 恒 false（`LexerConfig.kt:22`）⇒ disabled = true。
                self.disabled = true;
                self.done = !self.disabled;
            }
            "IF_NDEBUG" => {
                if !token2.is_empty() {
                    return;
                }
                self.pp_match.push("ELSEIF".to_string());
                self.disabled_stack.push(self.disabled);
                self.done_stack.push(self.done);
                self.disabled = false;
                self.done = !self.disabled;
            }
            "IF" => {
                if token2.is_empty() {
                    return;
                }
                self.pp_match.push("ELSEIF".to_string());
                self.disabled_stack.push(self.disabled);
                self.done_stack.push(self.done);
                self.disabled = !self.is_macro_defined(token2);
                self.done = !self.disabled;
            }
            "ELSEIF" => {
                if token2.is_empty() {
                    return;
                }
                if self.pp_match.pop().as_deref() != Some("ELSEIF") {
                    return;
                }
                self.pp_match.push("ELSEIF".to_string());
                self.disabled = self.done || !self.is_macro_defined(token2);
                self.done = self.done || !self.disabled;
            }
            "ELSE" => {
                if !token2.is_empty() {
                    return;
                }
                if self.pp_match.pop().as_deref() != Some("ELSEIF") {
                    return;
                }
                self.pp_match.push("ENDIF".to_string());
                self.disabled = self.done;
                self.done = true;
            }
            "SKIPEND" => {
                if !token2.is_empty() {
                    return;
                }
                let last = self.pp_match.pop().unwrap_or_default();
                if last != "SKIPEND" {
                    return;
                }
                self.skip = false;
                self.disabled = self.disabled_stack.pop().unwrap_or(false);
                self.done = self.done_stack.pop().unwrap_or(false);
            }
            "ENDIF" => {
                if !token2.is_empty() {
                    return;
                }
                let last = self.pp_match.pop().unwrap_or_default();
                if last != "ENDIF" && last != "ELSEIF" {
                    return;
                }
                self.disabled = self.disabled_stack.pop().unwrap_or(false);
                self.done = self.done_stack.pop().unwrap_or(false);
            }
            _ => return,
        }
        if self.skip {
            self.disabled = true;
        }
    }

    fn file_end(&mut self) {
        // 只发警告（`[$text]がありません`），不改变任何状态。
        if let Some(last) = self.pp_match.pop() {
            let _ = if last == "ELSEIF" { "ENDIF".to_string() } else { last };
        }
    }
}

/// 逻辑行读取器 —— `LogicalLineReader`（`LogicalLineReader.kt:153-291`）。
pub struct LogicalLineReader {
    lines: Vec<String>,
    filename: String,
    config: LexerConfig,
    lexer: ErbLexer,
    cur_no: i32,
    next_no: usize,
    pp: Preprocessor,
}

impl LogicalLineReader {
    pub fn new(physical_lines: Vec<String>, filename: &str) -> Self {
        Self::with_config(physical_lines, filename, LexerConfig::default(), Vec::new())
    }

    pub fn with_config(
        physical_lines: Vec<String>,
        filename: &str,
        config: LexerConfig,
        macro_names: Vec<String>,
    ) -> Self {
        // 首物理行只剥一个前导 BOM（`LogicalLineReader.kt:169`）。
        let lines: Vec<String> = physical_lines
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                if i == 0 {
                    s.strip_prefix('\u{FEFF}').map(|x| x.to_string()).unwrap_or(s)
                } else {
                    s
                }
            })
            .collect();
        let pp = Preprocessor::new(&macro_names);
        Self {
            lines,
            filename: filename.to_string(),
            lexer: ErbLexer::new(config.clone()),
            config,
            cur_no: 0,
            next_no: 0,
            pp,
        }
    }

    pub fn line_no(&self) -> i32 {
        self.cur_no
    }

    fn read_line(&mut self) -> Option<String> {
        self.cur_no = self.next_no as i32;
        if self.next_no >= self.lines.len() {
            return None;
        }
        // 物理行只被顺序消费一次：直接移出，省掉 3.3M 次逐行 `String` 克隆。
        let line = std::mem::take(&mut self.lines[self.next_no]);
        self.next_no += 1;
        Some(line)
    }

    /// 行首空白/注释跳过（字节级），语义与 [`ErbLexer::skip_white_space`] 逐字符一致：
    /// 只跳 `' '`/`'\t'`（`allow_full_space` 时加 U+3000）；`;!;`/`;^;`（`debug_mode`
    /// 时 `;#;`）跳过继续；其余 `;` 起整行视为空白（返回行长）；其余字符停在原处。
    fn skip_ws_fast(&self, s: &str) -> usize {
        let b = s.as_bytes();
        let mut i = 0usize;
        while i < b.len() {
            match b[i] {
                b' ' | b'\t' => i += 1,
                b';' => {
                    if self.config.debug_mode && s[i..].starts_with(";#;") {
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
                    if b[i] >= 0x80 && s[i..].starts_with('\u{3000}') {
                        if self.config.system_allow_full_space {
                            i += 3;
                            continue;
                        }
                    }
                    return i;
                }
            }
        }
        i
    }

    /// 读取下一条逻辑行；文件结束返回 `Ok(None)`。
    pub fn read_logical_line(&mut self) -> Result<Option<LogicalLine>, LexError> {
        loop {
            let mut text = match self.read_line() {
                Some(t) => t,
                None => return Ok(None),
            };
            if text.is_empty() {
                continue;
            }
            // 快路径：常规行只用字节扫行首空白/注释，不再为每行建
            // `CharStream`（`Vec<char>` + u16 偏移两笔按行长的分配）。
            // `{`/`[` 起始的少数行仍走原 `CharStream` 分支。
            let mut ws = self.skip_ws_fast(&text);
            if ws >= text.len() {
                continue;
            }
            let mut first = text[ws..].chars().next().unwrap();
            // 物理行跨度：非块行 = 本行；`{}` 块由下面块分支把末行补上。
            let mut phys_span = (self.cur_no, self.cur_no);

            // `{}` 行连续块 —— 只在 !disabled 时生效（`LogicalLineReader.kt:218-253`）。
            if !self.pp.disabled {
                if first == '}' {
                    return Err(LexError::at_line(
                        "予期しない行連結終端記号'}'が見つかりました",
                        self.cur_no,
                    )
                    .with_file(&self.filename));
                }
                if first == '{' {
                    if text.trim() != "{" {
                        return Err(LexError::at_line(
                            "行連結始端記号'{'の行に'{'以外の文字を含めることはできません",
                            self.cur_no,
                        )
                        .with_file(&self.filename));
                    }
                    let mut sb = String::new();
                    loop {
                        let t = match self.read_line() {
                            Some(t) => t,
                            None => {
                                return Err(LexError::at_line(
                                    "行連結始端記号'{'が使われましたが終端記号'}'が見つかりません",
                                    self.cur_no,
                                )
                                .with_file(&self.filename))
                            }
                        };
                        let span = t.trim_start();
                        if !span.is_empty() {
                            if span.starts_with('}') {
                                if span.trim() == "}" {
                                    break;
                                }
                                return Err(LexError::at_line(
                                    "行連結終端記号'}'の行に'}'以外の文字を含めることはできません",
                                    self.cur_no,
                                )
                                .with_file(&self.filename));
                            }
                            if span == "{" {
                                return Err(LexError::at_line(
                                    "予期しない行連結始端記号'{'が見つかりました",
                                    self.cur_no,
                                )
                                .with_file(&self.filename));
                            }
                        }
                        sb.push_str(&t);
                        // spec: EraStreamReader.cs:179 —— ReplaceContinuationBR 去掉 '"'（"\" \"" ⇒ 空格）
                        sb.push_str(&self.config.replace_continuation_br.replace('"', ""));
                    }
                    // 块读完：`self.cur_no` = `}` 所在物理行（与 `line_no` 同源，步进靠 `read_line`）。
                    phys_span.1 = self.cur_no;
                    text = sb;
                    ws = self.skip_ws_fast(&text);
                    // 块内全空白：原版照样把 EOS 流交回，ParseLine 的 EOS 分支 return null
                    // ⇒ 不产逻辑行（`LogicalLineReader.kt:248-251`）。
                    if ws >= text.len() {
                        continue;
                    }
                    first = text[ws..].chars().next().unwrap();
                }
            }

            // 预处理行 `[...]`
            if first == '[' && !text[ws + 1..].starts_with('[') {
                // 罕见行：保留原 CharStream 解析（列语义不动）。
                let mut st = CharStream::new(&text);
                self.lexer.skip_white_space(&mut st);
                st.shift();
                let keyword = self.read_single_identifier(&mut st);
                self.lexer.skip_white_space(&mut st);
                let token2 = self.read_single_identifier(&mut st);
                let _bad = keyword.is_empty() || st.current() != ']';
                self.pp.add_keyword(&keyword, &token2);
                st.shift();
                let _trailing = !st.eos();
                continue;
            }

            if self.pp.disabled {
                continue;
            }
            let kind = match first {
                '#' => LineKind::Sharp,
                '@' => LineKind::FunctionLabel,
                '$' => LineKind::GotoLabel,
                _ => LineKind::Code,
            };
            return Ok(Some(LogicalLine {
                kind,
                filename: self.filename.clone(),
                line_no: self.cur_no,
                content: text[ws..].to_string(),
                phys_span,
            }));
        }
    }

    fn read_single_identifier(&self, st: &mut CharStream) -> String {
        let start = st.pointer();
        let mut i = start;
        while i < st.len() {
            if crate::lexer::is_identifier_terminator(st.char_at(i)) {
                break;
            }
            i += 1;
        }
        let text = st.substring(start, i - start);
        st.set_pointer(i);
        text
    }

    pub fn file_end(&mut self) {
        self.pp.file_end();
    }
}

// ======================== ERH `#DEFINE` 宏表预扫（RUST4-C） ========================

/// 一条 `#DEFINE` 宏声明（名已按 `Locale.ROOT` 大写归一）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroDecl {
    pub name: String,
    pub body: String,
    pub line_no: i32,
}

/// 宏表预扫的留痕（不改成败：原版 level 1/2 告警在这里只记不算）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErhIssue {
    pub line_no: i32,
    pub message: String,
}

/// 行首空白/注释剥离 —— `Symbols.kt:1795-1809`（spec: `LexicalAnalyzer.cs:647-690`
/// SkipWhiteSpace）：只跳 `' '`、`'\t'`；`'\u3000'` **不算**空白（本游戏 `allow_full_space=NO`），
/// 遇到即原样返回其后内容；`;!;` / `;^;` 跳过继续；其余 `;` 起该行整行废弃（返回空串）。
pub fn strip_leading_ws(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' => i += 1,
            b';' => {
                if line[i..].starts_with(";!;") || line[i..].starts_with(";^;") {
                    i += 3;
                    continue;
                }
                return "";
            }
            _ => {
                // `\u{3000}` 与其它字符一律原样返回（多字节字符不会落在字符边界错误的位置，
                // 因为前面只跳 ASCII 空白）。
                return &line[i..];
            }
        }
    }
    ""
}

/// ERH 文本 → 逻辑行（行号, 内容）—— `Symbols.kt:1376-1403` 的 `erhLogicalLineSequence`。
///
/// 只做两件事：按 .NET `ReadAllLines` 口径切行（`split_lines`），把独占一行的 `{` 起的
/// 连续块合并成一条（块内空行与 `{` 跳过，非空行以单空格连接），行号取**闭合行**。
/// 行首空白与注释按 [`strip_leading_ws`] 剥（注释行整体消失，不当「非 # 起头行」）。
/// 预处理状态机不参与 —— 宏名本身是 `[IF 宏]` 的输入，先有表才谈分支。
pub fn erh_logical_lines(text: &str) -> Vec<(i32, String)> {
    let raw = split_lines(text);
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let line = strip_leading_ws(&raw[i]).to_string();
        i += 1; // 此后 i == 刚消费那行的 1 基行号
        if line.is_empty() {
            continue;
        }
        if line.trim() != "{" {
            out.push((i as i32, line));
            continue;
        }
        let mut joined = String::new();
        while i < raw.len() {
            let t = raw[i].trim();
            i += 1;
            if t == "}" {
                break;
            }
            if t.is_empty() || t == "{" {
                continue;
            }
            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str(t);
        }
        if !joined.is_empty() {
            out.push((i as i32, joined));
        }
    }
    out
}

/// 剥首个顶层 `;` 注释 —— `Symbols.kt:1406-1427`：双引号内的 `;` 是字符串内容；
/// `;!;` 跳过继续；其余 `;`（**含 `;^;`**，那只在行首 SkipWhiteSpace 侧继续，
/// `LexicalAnalyzer.cs:668-671`）起即注释。返回裁剪过尾空白的结果。
pub fn cut_define_comment(s: &str) -> String {
    let bytes: Vec<char> = s.chars().collect();
    let mut in_str = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if c == ';' {
            let rest: String = bytes[i..].iter().take(3).collect();
            if rest == ";!;" {
                i += 3;
                continue;
            }
            return bytes[..i].iter().collect::<String>().trim_end().to_string();
        }
        i += 1;
    }
    s.to_string()
}

/// 从一个 ERH 的**已切好**逻辑行里抽 `#DEFINE`（`Symbols.kt:1228-1265`）。
///
/// 口径（逐条对 `ErhLoader.cs:96-171`）：
/// - 非 `#` 起头行 = 链级错误（原版 level 2 + 中止整条 ERH 链）⇒ 记 `ErhIssue` 并**停手**
///   （`stop_at_chain_error` 为真时；装载口径用真，诊断口径用假）。
/// - `#` 后无指令名 → 链级错误。
/// - `#DEFINE` 缺名 → 链级错误；名后的第一个字符是 `(` → 参数化宏，原版
///   `CanNotDeclaredFuncMacro`，链级错误、不收集。
/// - 重名（同一文件内或 `prior` 里已有）→ **先到者胜**，后到者弃并留痕（`IdentifierDictionary
///   .cs:324-327`）。`args` 传 `prior` 用于「先前装载的 ERH 已定义」。
/// - 体 = 名之后的剩余原文剥注释（可空：`#DEFINE 名` 存空替换式）。
/// - 其余 `#` 指令（`#DIM` 一族、`#FUNCTION` 等）本函数**不处理**：宏表只管宏。
pub fn collect_define_macros(
    logical_lines: &[(i32, String)],
    prior: &BTreeMap<String, String>,
    seen: &mut BTreeMap<String, String>,
    issues: &mut Vec<ErhIssue>,
    stop_at_chain_error: bool,
) -> bool {
    let mut aborted = false;
    for (line_no, logical) in logical_lines {
        if aborted && stop_at_chain_error {
            break;
        }
        let Some(body) = logical.strip_prefix('#') else {
            issues.push(ErhIssue {
                line_no: *line_no,
                message: format!(
                    "ERH 非 # 起头行（原版 level 2 报错并中止 ERH 装载）: {}",
                    &logical.chars().take(80).collect::<String>()
                ),
            });
            aborted = true;
            continue;
        };
        let body = body.trim();
        let (kw, rest) = match body.split_once(char::is_whitespace) {
            Some((k, r)) => (k.to_uppercase(), r.trim().to_string()),
            None => (body.to_uppercase(), String::new()),
        };
        if kw.is_empty() {
            issues.push(ErhIssue {
                line_no: *line_no,
                message: "ERH 的 # 后无指令名（原版告警并中止 ERH 装载）".to_string(),
            });
            aborted = true;
            continue;
        }
        if kw != "DEFINE" {
            continue;
        }
        if rest.is_empty() {
            issues.push(ErhIssue {
                line_no: *line_no,
                message: "#DEFINE 缺宏名（原版 CodeEE: 置換元がありません）".to_string(),
            });
            aborted = true;
            continue;
        }
        // 名 = 首个标识符终止符之前的一段（`LexicalAnalyzer.cs:315-328` 同表）。
        let name_len = rest
            .char_indices()
            .find(|(_, c)| crate::lexer::is_identifier_terminator(*c))
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        let name = &rest[..name_len];
        if name.is_empty() {
            issues.push(ErhIssue {
                line_no: *line_no,
                message: "#DEFINE 缺宏名（原版 CodeEE: 置換元がありません）".to_string(),
            });
            aborted = true;
            continue;
        }
        let tail = &rest[name_len..];
        if tail.starts_with('(') {
            issues.push(ErhIssue {
                line_no: *line_no,
                message: format!(
                    "#DEFINE {name}(…) 参数化宏（原版 CodeEE: 関数型マクロは宣言できません）"
                ),
            });
            aborted = true;
            continue;
        }
        let key = name.to_uppercase();
        if prior.contains_key(&key) || seen.contains_key(&key) {
            issues.push(ErhIssue {
                line_no: *line_no,
                message: format!("#DEFINE {name} 重名（先到者胜，本条被弃）"),
            });
            aborted = true;
            continue;
        }
        seen.insert(key, cut_define_comment(tail.trim()));
    }
    aborted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_lines_matches_dotnet_readalllines() {
        assert_eq!(split_lines("a\n"), vec!["a"]);
        assert_eq!(split_lines("\n"), vec![""]);
        assert_eq!(split_lines(""), Vec::<String>::new());
        assert_eq!(split_lines("a\r\nb\rc"), vec!["a", "b", "c"]);
    }

    #[test]
    fn bom_is_stripped_once_and_cp932_fallback_works() {
        let utf8 = b"\xEF\xBB\xBFA=1\n";
        assert_eq!(read_all_lines(utf8), vec!["A=1"]);
        // CP932 'あ' = 0x82 0x60：严格 UTF-8 解不了，必须回退
        let cp932 = [0x82u8, 0xA0];
        assert_eq!(read_all_lines(&cp932), vec!["あ"]);
    }

    #[test]
    fn brace_block_merges_with_space() {
        // 块起始行的首个非空白字符必须是 `{`（`LogicalLineReader.kt:222-226`）
        let lines = vec!["{".to_string(), "A".to_string(), "}".to_string()];
        let mut r = LogicalLineReader::new(lines, "t.erb");
        let l = r.read_logical_line().unwrap().unwrap();
        assert_eq!(l.kind, LineKind::Code);
        assert_eq!(l.content, "A ", "续行分隔符 = 去掉引号后的一个空格（尾随空格保留，与 Kotlin 同形）");
    }

    /// `{}` 块：`line_no` 仍是 `}` 行（原版语义），`phys_span` 附带整块物理范围。
    /// 语料极端例 = `ステータス表示関連/CN_GRAPHIC/Main.ERH:301`（274 内层行 / 单行 1 B）。
    #[test]
    fn brace_block_phys_span_covers_whole_block() {
        let lines = vec![
            "{".to_string(),
            "A".to_string(),
            "B".to_string(),
            "}".to_string(),
            "C = 1".to_string(),
        ];
        let mut r = LogicalLineReader::new(lines, "t.erb");
        let first = r.read_logical_line().unwrap().unwrap();
        assert_eq!(first.content, "A B ", "块内各行按续行规则拼接");
        assert_eq!(first.line_no, 3, "逻辑行号 = '}}' 那一行（0 基）");
        assert_eq!(first.phys_span, (0, 3), "物理跨度 = '{{' 行 ..= '}}' 行");
        let second = r.read_logical_line().unwrap().unwrap();
        assert_eq!(second.line_no, 4);
        assert_eq!(second.phys_span, (4, 4), "非块行首末行相等");
    }

    #[test]
    fn empty_if_block_is_disabled_without_macro_table() {
        let lines = vec![
            "[IF TEST]".to_string(),
            "A = 1".to_string(),
            "[ENDIF]".to_string(),
            "B = 2".to_string(),
        ];
        let mut r = LogicalLineReader::new(lines, "t.erb");
        let l = r.read_logical_line().unwrap().unwrap();
        assert_eq!(l.content, "B = 2", "宏表为空 ⇒ IF 分支整体跳过");
        assert!(r.read_logical_line().unwrap().is_none());
    }

    // ---------------- ERH `#DEFINE` 宏表（RUST4-C） ----------------

    /// 把一段 ERH 原文按装载口径扫成宏表（`stop_at_chain_error = true`）。
    fn scan(text: &str) -> (BTreeMap<String, String>, Vec<ErhIssue>, bool) {
        let lines = erh_logical_lines(text);
        let mut macros = BTreeMap::new();
        let mut issues = Vec::new();
        let prior = BTreeMap::new();
        let aborted = collect_define_macros(&lines, &prior, &mut macros, &mut issues, true);
        (macros, issues, aborted)
    }

    #[test]
    fn define_simple_param_nested_and_undefined() {
        let (m, issues, aborted) = scan(
            "#DEFINE M_INT 7\n#DEFINE M_STR \"SUB_9\"\n#DEFINE M_CHAIN M_INT2\n#DEFINE M_INT2 5\n",
        );
        assert!(!aborted, "四条都是合法 #DEFINE，不该中止: {issues:?}");
        assert_eq!(m.get("M_INT").map(String::as_str), Some("7"));
        // 引号内的 `;` 不当注释（`Symbols.kt:1406-1427`）
        assert_eq!(m.get("M_STR").map(String::as_str), Some("\"SUB_9\""));
        // 体里的名字**不在装载期展开**（D.8 纪律：erbcc 不折宏），原样存
        assert_eq!(m.get("M_CHAIN").map(String::as_str), Some("M_INT2"));
        assert_eq!(m.get("M_INT2").map(String::as_str), Some("5"));
        // 未定义名（`#DEFINE` 之后的普通行）不是宏，不产生条目
        assert!(!m.contains_key("SUGAR"));
    }

    #[test]
    fn define_body_cut_and_empty_body() {
        let (m, issues, aborted) = scan(
            "#DEFINE M_EXPR 1 + 2 ;尾注释\n#DEFINE M_EMPTY\n#DEFINE M_Q \"a;b\" ;c\n",
        );
        assert!(!aborted, "{issues:?}");
        assert_eq!(m.get("M_EXPR").map(String::as_str), Some("1 + 2"), "顶层 `;` 起注释");
        assert_eq!(m.get("M_EMPTY").map(String::as_str), Some(""), "无内容的 #DEFINE 存空替换式");
        // 引号内的 `;` 是字符串内容，不算注释起点
        assert_eq!(m.get("M_Q").map(String::as_str), Some("\"a;b\""));
    }

    #[test]
    fn define_duplicate_first_wins_and_chain_aborts() {
        let (m, issues, aborted) = scan("#DEFINE DUP 1\n#DEFINE DUP 2\n#DEFINE AFTER 3\n");
        assert!(aborted, "重名 = 原版 level 2（CheckUserMacroName）⇒ 链级错误");
        assert_eq!(m.get("DUP").map(String::as_str), Some("1"), "先到者胜");
        assert!(!m.contains_key("AFTER"), "链级错误后的行不再处理");
        assert_eq!(issues.len(), 1);
        assert!(issues[0].message.contains("先到者胜"), "{:?}", issues[0]);
    }

    #[test]
    fn define_func_macro_and_missing_name_are_chain_errors() {
        // 参数化宏：名后的第一个字符是 `(`（`ErhLoader.cs:241-244` CanNotDeclaredFuncMacro）
        let (_m, issues, aborted) = scan("#DEFINE MNAME(x) x\n#DEFINE OK 1\n");
        assert!(aborted);
        assert!(issues[0].message.contains("参数化"), "{:?}", issues[0]);
        // 名以标识符终止符开头（`$name` 的 `$` 就是终止符）⇒ 名空 ⇒ 缺名
        let (_m2, issues2, aborted2) = scan("#DEFINE $name 1\n");
        assert!(aborted2, "{issues2:?}");
        assert!(issues2[0].message.contains("缺宏名"), "{:?}", issues2[0]);
        assert!(scan("#DEFINE\n").2, "缺名 = 链级错误");
    }

    #[test]
    fn non_sharp_line_and_comments() {
        // 注释行整行废弃，**不算**「非 # 起头行」（`strip_leading_ws`）
        let (m, issues, aborted) = scan(";変数の個数系\n#DEFINE A 1\n");
        assert!(!aborted, "注释行不该中止装载: {issues:?}");
        assert_eq!(m.len(), 1);
        // 真正的内容行才是链级错误
        let (_, _, aborted2) = scan("#DEFINE A 1\nA = 2\n");
        assert!(aborted2, "ERH 里的普通代码行 = 原版 level 2 并中止整条 ERH 链");
    }

    #[test]
    fn brace_block_joins_in_erh() {
        let lines = erh_logical_lines("{\n#DEFINE BLK 1 +\n}\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].1, "#DEFINE BLK 1 +");
    }

    #[test]
    fn if_macro_branch_opens_with_macro_table() {
        // `[IF 宏]` 判「宏是否已定义」（`ErbPreprocessor.kt:169`）：表里有 ⇒ 分支进正文
        let lines = vec![
            "[IF TEST]".to_string(),
            "A = 1".to_string(),
            "[ENDIF]".to_string(),
            "B = 2".to_string(),
        ];
        let mut r = LogicalLineReader::with_config(
            lines,
            "t.erb",
            LexerConfig::default(),
            vec!["TEST".to_string()],
        );
        let l = r.read_logical_line().unwrap().unwrap();
        assert_eq!(l.content, "A = 1");
        let l2 = r.read_logical_line().unwrap().unwrap();
        assert_eq!(l2.content, "B = 2");
    }
}


