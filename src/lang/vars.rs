//! `#DIM` / `#DIMS` / `#DIMF` 声明解析 —— **唯一一份**实现。
//!
//! 上游把它公开成 `meta_build::parse_dim_decl`（并配 `dim-dump` 导出），就是为了让单文件消费方
//! （LSP、侧车工具）不必各自写一套切分。这里逐条镜像它，规则只有四条：
//!
//! 1. 去掉 BOM 与前导空白，`;` 起注释（引号内不算，`\` 可转义）；
//! 2. 第一个空白分隔的词是指令名（必须是 `DIM` / `DIMS` / `DIMF`），其余是 body；
//! 3. body 在**顶层** `=` 处切成「左值 / 初始化表达式」；
//! 4. 左值在**顶层** `,` 处切成若干段：**第一段的最后一个词是名字**，同一段里它前面的词是修饰符
//!    （`CONST` / `SAVEDATA` / …，不设白名单，原样保留），**其余段是维度表达式**。
//!
//! 第 4 条最容易写错：旧实现把每个逗号段的第一个词都当名字（`#DIM X, Y` 于是额外产出变量 `Y`），
//! 而 Emuera 的逗号后面是**尺寸/维度**。`tests/dim_parity.rs` 拿上游 `dim-dump` 的 TSV 当口径对拍。

/// `#DIM` 家族指令。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DimKind {
    /// `#DIM`：整数
    #[default]
    Int,
    /// `#DIMS`：字符串
    Str,
    /// `#DIMF`：浮点
    Float,
}

impl DimKind {
    pub fn from_keyword(kw: &str) -> Option<Self> {
        match kw.to_ascii_uppercase().as_str() {
            "DIM" => Some(Self::Int),
            "DIMS" => Some(Self::Str),
            "DIMF" => Some(Self::Float),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Int => "DIM",
            Self::Str => "DIMS",
            Self::Float => "DIMF",
        }
    }
}

/// 变量修饰符位集。用位而不是 `Vec<String>`：`Definition` 每个文件要克隆上百次，
/// 一个 `String` 就是一次堆分配。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct VarFlags(u16);

impl VarFlags {
    pub const CONST: u16 = 1 << 0;
    pub const REF: u16 = 1 << 1;
    pub const DYNAMIC: u16 = 1 << 2;
    pub const STATIC: u16 = 1 << 3;
    pub const GLOBAL: u16 = 1 << 4;
    pub const SAVEDATA: u16 = 1 << 5;
    pub const CHARADATA: u16 = 1 << 6;

    /// 认识的修饰符（按输出顺序）。表外的词上游照样收进 `keywords` 列，我们只保留位集，
    /// 所以额外词由 [`DimDecl::extra_keywords`] 承载，不丢信息。
    const KNOWN: [(&'static str, u16); 7] = [
        ("CONST", Self::CONST),
        ("REF", Self::REF),
        ("DYNAMIC", Self::DYNAMIC),
        ("STATIC", Self::STATIC),
        ("GLOBAL", Self::GLOBAL),
        ("SAVEDATA", Self::SAVEDATA),
        ("CHARADATA", Self::CHARADATA),
    ];

    pub fn bits(self) -> u16 {
        self.0
    }

    pub fn contains(self, bit: u16) -> bool {
        self.0 & bit != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// 修饰符词 → 位集（不认识的忽略，由调用方另行保留）。
    pub fn from_keywords(words: &[String]) -> Self {
        let mut bits = 0u16;
        for w in words {
            let up = w.to_ascii_uppercase();
            if let Some((_, bit)) = Self::KNOWN.iter().find(|(k, _)| *k == up) {
                bits |= bit;
            }
        }
        Self(bits)
    }

    /// 人类可读的修饰符列表（固定顺序，供补全 detail / 悬停用）。
    pub fn labels(self) -> Vec<&'static str> {
        Self::KNOWN
            .iter()
            .filter(|(_, bit)| self.0 & bit != 0)
            .map(|(k, _)| *k)
            .collect()
    }

    /// 交叉文件可见的变量（`GLOBAL` / `SAVEDATA` / `CHARADATA` 之一）—— 仅供展示，
    /// 真正的可见性判据是 [`crate::lang::VarScope`]（由所在文件的扩展名与位置决定）。
    pub fn is_cross_file_hint(self) -> bool {
        self.contains(Self::GLOBAL) || self.contains(Self::SAVEDATA) || self.contains(Self::CHARADATA)
    }
}

/// 一条 `#DIM` 声明。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DimDecl {
    pub kind: DimKind,
    /// 变量名（原文大小写）。
    pub name: String,
    /// 名字在原始行内的**字节**偏移（给 LSP 列换算用）。
    pub name_at: usize,
    /// 认识的修饰符位集。
    pub flags: VarFlags,
    /// 修饰符里表外的词（原样，大写）—— 上游 `keywords` 列减去 [`VarFlags::KNOWN`]。
    pub extra_keywords: Vec<String>,
    /// 维度/尺寸表达式（第一段之后的每一段，已 trim）。
    pub dims: Vec<String>,
    /// `=` 之后的初始化表达式（已 trim）。
    pub initializer: Option<String>,
    /// 名字长度（引导缓存：等于 `name.len()`，单独留着方便调用方少算一次）。
    pub name_len: usize,
}

impl DimDecl {
    /// 修饰符的展示串（`CONST DYNAMIC` 这样的固定顺序），空串表示无修饰符。
    pub fn flags_label(&self) -> String {
        let mut parts: Vec<String> = self.flags.labels().iter().map(|s| s.to_string()).collect();
        parts.extend(self.extra_keywords.iter().cloned());
        parts.join(" ")
    }
}

/// 解析一条 `#DIM` 家族声明行。不是该家族（或没有名字）返回 `None`。
pub fn parse_dim_decl(raw: &str) -> Option<DimDecl> {
    // 1) 去 BOM、去注释（引号内不算）
    let body_off = raw.trim_start_matches('\u{feff}').len();
    let body_off = raw.len() - body_off;
    let comment_end = strip_comment_end(raw, body_off);
    let line = &raw[body_off..comment_end];
    let lead = line.len() - line.trim_start().len();
    let line = line.trim_start();

    // 2) 指令名
    let rest = line.strip_prefix('#')?.trim_start();
    let hash_to_rest = body_off + lead + 1;
    let rest_at = hash_to_rest + (line[1..].len() - rest.len());
    let kw_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let kind = DimKind::from_keyword(&rest[..kw_end])?;
    let body_at = rest_at + kw_end;

    // 3) 顶层 `=` → (左值, 初始化)
    let abs_end = body_off + lead + line.len();
    let eq = find_top_level(raw, body_at, abs_end, '=');
    let init = eq.map(|i| raw[i + 1..abs_end].trim().to_string());
    let left_end = eq.unwrap_or(abs_end);

    // 4) 左值顶层 `,` 分段；第一段最后一个词是名字
    let first_seg_end = find_top_level(raw, body_at, left_end, ',').unwrap_or(left_end);
    let (name_at, name_end) = last_word_span(raw, body_at, first_seg_end)?;
    let name = raw[name_at..name_end].to_string();

    let mut keywords: Vec<String> = raw[body_at..name_at]
        .split_whitespace()
        .map(|w| w.to_ascii_uppercase())
        .collect();
    let flags = VarFlags::from_keywords(&keywords);
    keywords.retain(|w| !VarFlags::KNOWN.iter().any(|(k, _)| k == w));

    let mut dims = Vec::new();
    let mut cursor = first_seg_end;
    while let Some(comma) = find_top_level(raw, cursor, left_end, ',') {
        let seg_end = find_top_level(raw, comma + 1, left_end, ',').unwrap_or(left_end);
        let seg = raw[comma + 1..seg_end].trim();
        if !seg.is_empty() {
            dims.push(seg.to_string());
        }
        cursor = seg_end;
    }

    Some(DimDecl {
        kind,
        name_len: name.len(),
        name,
        name_at,
        flags,
        extra_keywords: keywords,
        dims,
        initializer: init,
    })
}

/// 注释起点（`;` 在引号外即开始注释）；返回截断位置。
fn strip_comment_end(s: &str, from: usize) -> usize {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut prev = 0u8;
    for (i, &b) in bytes.iter().enumerate().skip(from) {
        if let Some(q) = quote {
            if b == q && prev != b'\\' {
                quote = None;
            }
            prev = b;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b';' => return i,
            _ => {}
        }
        prev = b;
    }
    s.len()
}

/// 在 `[from, to)` 内找**顶层**（不在引号/括号里）的 `target`。
fn find_top_level(s: &str, from: usize, to: usize, target: char) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut prev = '\0';
    for (off, c) in s[from..to].char_indices() {
        if let Some(q) = quote {
            if c == q && prev != '\\' {
                quote = None;
            }
            prev = c;
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            c if c == target && depth == 0 => return Some(from + off),
            _ => {}
        }
        prev = c;
    }
    None
}

/// `[from, to)` 内最后一个空白分隔词的字节区间。
fn last_word_span(s: &str, from: usize, to: usize) -> Option<(usize, usize)> {
    let seg = &s[from..to];
    let mut last = None;
    let mut start = None;
    for (off, c) in seg.char_indices() {
        if c.is_whitespace() {
            if let Some(st) = start.take() {
                last = Some((from + st, from + off));
            }
        } else if start.is_none() {
            start = Some(off);
        }
    }
    if let Some(st) = start {
        last = Some((from + st, to));
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(raw: &str) -> DimDecl {
        parse_dim_decl(raw).unwrap_or_else(|| panic!("应能解析：{raw}"))
    }

    #[test]
    fn simple_and_modifiers() {
        let d = p("#DIM X");
        assert_eq!((d.kind, d.name.as_str(), d.name_at), (DimKind::Int, "X", 5));
        assert!(d.flags.is_empty() && d.dims.is_empty() && d.initializer.is_none());

        let d = p("  #DIM CONST SAVEDATA 神签TOID");
        assert_eq!(d.name, "神签TOID");
        assert!(d.flags.contains(VarFlags::CONST) && d.flags.contains(VarFlags::SAVEDATA));
        assert_eq!(d.flags_label(), "CONST SAVEDATA");
    }

    #[test]
    fn comma_segments_are_dims_not_names() {
        // 这是旧实现最大的偏差：`#DIM X, Y` 里 Y 是**维度表达式**，不是第二个变量。
        let d = p("#DIM X, 100");
        assert_eq!(d.name, "X");
        assert_eq!(d.dims, vec!["100"]);

        let d = p("#DIM SAVEDATA ADD_TEMPTOUCH_RESET");
        assert_eq!(d.name, "ADD_TEMPTOUCH_RESET");
        assert_eq!(d.flags.labels(), vec!["SAVEDATA"]);

        let d = p("#DIMS NAMES, 8");
        assert_eq!((d.kind, d.name.as_str()), (DimKind::Str, "NAMES"));
        assert_eq!(d.dims, vec!["8"]);
    }

    #[test]
    fn initializer_stops_name_scan() {
        let d = p("#DIM COLOR = GETCOLOR()");
        assert_eq!(d.name, "COLOR");
        assert_eq!(d.initializer.as_deref(), Some("GETCOLOR()"));

        // 初始化里的逗号/等号不进名字区
        let d = p("#DIM TBL = 0, 1, 2");
        assert_eq!((d.name.as_str(), d.dims.len()), ("TBL", 0));
        assert_eq!(d.initializer.as_deref(), Some("0, 1, 2"));
    }

    #[test]
    fn comments_and_quotes() {
        let d = p("#DIM X ; 注释");
        assert_eq!(d.name, "X");
        // 引号里的 `;` 不算注释起符
        let d = p("#DIMS S = \"a;b\"");
        assert_eq!(d.name, "S");
        assert_eq!(d.initializer.as_deref(), Some("\"a;b\""));
    }

    #[test]
    fn non_dim_or_nameless_is_rejected() {
        assert!(parse_dim_decl("#FUNCTION FOO(a)").is_none());
        assert!(parse_dim_decl("#DIM").is_none());
        assert!(parse_dim_decl("#DIM   ; only comment").is_none());
        assert!(parse_dim_decl("PRINTL X").is_none());
    }

    #[test]
    fn nested_parens_do_not_split() {
        let d = p("#DIM X, GETNUM(CFLAG, 1)");
        assert_eq!(d.name, "X");
        assert_eq!(d.dims, vec!["GETNUM(CFLAG, 1)"], "括号内的逗号不是分段点");
    }
}

/// 一行「声明原文」风格的摘要：`#DIM SAVEDATA X, 5`。
///
/// 补全 detail 与悬停共用同一份渲染（避免两处各写一套格式，慢慢漂）。
pub fn headline(kind: DimKind, flags: VarFlags, name: &str, dims: &[String]) -> String {
    let mut s = String::with_capacity(32);
    s.push('#');
    s.push_str(kind.label());
    for label in flags.labels() {
        s.push(' ');
        s.push_str(label);
    }
    s.push(' ');
    s.push_str(name);
    for d in dims {
        s.push_str(", ");
        s.push_str(d);
    }
    s
}