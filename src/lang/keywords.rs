//! CSV 关键字表的**可枚举投影** —— 补全 `CFLAG:夢子` 这类下标时要的是「名字列表」，
//! 而 `erbcc_lang::keywords::KeywordTables` 只提供单点折叠 `fold(var, pos, keyword) -> Option<i64>`，
//! 拿不出枚举。
//!
//! 因此这里按 `ConstantData.cs:1747-1839` 的同一条装载规则（`split(',')`、第 0 段 int、
//! 第 1 段不 trim、同 index 后者覆盖、空名跳过）自建一份**列表面**，并用单测与
//! `KeywordTables::fold` 逐条对拍：抽到的每条 `(关键字 → 下标)` 都必须与编译器折出同一个值。
//! 对拍红了说明两边口径漂了，立刻能被看见 —— 这是「不手抄语义」的可执行版本。

use std::collections::HashMap;
use std::path::Path;

/// 一族关键字：代码里怎么写（`CFLAG`）、CSV 文件名、`fold` 期望的下标位。
#[derive(Clone, Copy, Debug)]
pub struct FamilySpec {
    /// 源码里的变量族名（大写）。
    pub var: &'static str,
    /// CSV 基名（不含扩展名）。
    pub file: &'static str,
    /// `KeywordTables::fold(var, pos, ..)` 的 `pos`（本仓只用于对拍与说明）。
    pub fold_pos: i32,
}

/// 暴露给补全的族表 —— 顺序即补全排序用的语义顺序（常写的在前）。
pub const FAMILIES: &[FamilySpec] = &[
    FamilySpec { var: "CFLAG", file: "CFLAG", fold_pos: 1 },
    FamilySpec { var: "TFLAG", file: "TFLAG", fold_pos: 0 },
    FamilySpec { var: "FLAG", file: "FLAG", fold_pos: 0 },
    FamilySpec { var: "TALENT", file: "TALENT", fold_pos: 1 },
    FamilySpec { var: "ABL", file: "ABL", fold_pos: 1 },
    FamilySpec { var: "EXP", file: "EXP", fold_pos: 1 },
    FamilySpec { var: "MARK", file: "MARK", fold_pos: 1 },
    FamilySpec { var: "PALAM", file: "PALAM", fold_pos: 1 },
    FamilySpec { var: "BASE", file: "BASE", fold_pos: 1 },
    FamilySpec { var: "MAXBASE", file: "BASE", fold_pos: 1 },
    FamilySpec { var: "ITEM", file: "ITEM", fold_pos: 0 },
    FamilySpec { var: "SOURCE", file: "SOURCE", fold_pos: 1 },
    FamilySpec { var: "EX", file: "EX", fold_pos: 1 },
    FamilySpec { var: "EQUIP", file: "EQUIP", fold_pos: 1 },
    FamilySpec { var: "TEQUIP", file: "TEQUIP", fold_pos: 1 },
    FamilySpec { var: "TCVAR", file: "TCVAR", fold_pos: 1 },
    FamilySpec { var: "CSTR", file: "CSTR", fold_pos: 1 },
    FamilySpec { var: "STAIN", file: "STAIN", fold_pos: 1 },
    FamilySpec { var: "SAVESTR", file: "SAVESTR", fold_pos: 0 },
    FamilySpec { var: "GLOBAL", file: "GLOBAL", fold_pos: 0 },
    FamilySpec { var: "GLOBALS", file: "GLOBALS", fold_pos: 0 },
    FamilySpec { var: "TRAINNAME", file: "TRAIN", fold_pos: 0 },
];

#[derive(Clone, Debug, Default)]
pub struct Family {
    pub var: &'static str,
    pub fold_pos: i32,
    /// 按下标升序的 `(名字, 下标)`。
    pub entries: Vec<(String, i32)>,
}

/// 各族关键字表。空表 = 无项目上下文（补全退化到「只给族头」）。
#[derive(Clone, Debug, Default)]
pub struct KeywordIndex {
    families: Vec<Family>,
    by_var: HashMap<&'static str, usize>,
    /// ERD 用户变量关键字表：`(变量名, 维)` → 按下标升序的 `(关键字, 下标)`。
    ///
    /// 来源 = `<root>/ERB` 递归 `*.erd`（文件名去扩展名即变量名，`NAME@n` 为第 n 维）
    /// 与 `<root>/CSV` 顶层 `*.csv`（上游 `KeywordTables::load_erd` 的同口径）。
    erd_dims: HashMap<(String, i32), Vec<(String, i32)>>,
    /// 各维合并后的视图（补全用；`entries()` 走它）。
    erd_merged: HashMap<String, Vec<(String, i32)>>,
}

impl KeywordIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    /// 读 `<csv_dir>/<FILE>.csv` 与同基名 `.als`。
    pub fn load(csv_dir: &Path) -> Self {
        let mut families = Vec::new();
        let mut by_var = HashMap::new();
        for spec in FAMILIES {
            let entries = read_family(csv_dir, spec.file);
            if entries.is_empty() {
                continue;
            }
            by_var.insert(spec.var, families.len());
            families.push(Family { var: spec.var, fold_pos: spec.fold_pos, entries });
        }
        Self { families, by_var, erd_dims: HashMap::new(), erd_merged: HashMap::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.families.is_empty()
    }

    /// 关键字总条数（`--doctor` 自检与测试用）。
    pub fn len(&self) -> usize {
        self.families.iter().map(|f| f.entries.len()).sum()
    }

    /// 该族的关键字（找不到 → `None`，调用方据此决定「不猜」）。
    ///
    /// 顺序：CSV 系统族（`CFLAG` 这类）优先；否则查 ERD 用户变量表，把同一变量各维的关键字
    /// 合并去重（补全时只知道变量名、不知道维，合并是唯一不猜的做法）。
    pub fn entries(&self, var: &str) -> Option<&[(String, i32)]> {
        let up = var.to_ascii_uppercase();
        if let Some(idx) = self.by_var.get(up.as_str()) {
            return Some(&self.families[*idx].entries);
        }
        self.erd_merged.get(&up).map(|v| v.as_slice())
    }

    /// ERD 各维原始表（补全之外的用途：对拍与诊断）。
    pub fn erd_dim(&self, var: &str, dim: i32) -> Option<&[(String, i32)]> {
        self.erd_dims.get(&(var.to_ascii_uppercase(), dim)).map(|v| v.as_slice())
    }

    pub fn erd_len(&self) -> usize {
        self.erd_dims.len()
    }

    /// 逐 `(变量名, 维)` 遍历 ERD 表（对拍与诊断用）。
    pub fn erd_dims_iter(&self) -> impl Iterator<Item = (&(String, i32), &Vec<(String, i32)>)> {
        self.erd_dims.iter()
    }

    /// 装载 ERD 用户变量关键字表（`<erb_root>` 递归 `*.erd` + `<csv_dir>` 顶层 `*.csv`）。
    ///
    /// 口径照上游 `KeywordTables::load_erd`（`ConstantData.cs:758-793` / `UserKeywordTables.kt`）：
    /// - 文件名去扩展名、大写即变量名；`NAME@n` 为第 n 维（`n` 从 1 起）；
    /// - `_` 前缀的引擎内部 csv 跳过（`_Rename` / `_Replace` 不是下标表）；
    /// - 系统变量名跳过（它们不可能是用户 `#DIM`）；
    /// - 行格式 `下标,关键字`，`;` 开头为注释，下标非整数或 < 0 跳过；同下标后者覆盖。
    pub fn load_erd(&mut self, erb_root: &Path, csv_dir: &Path) {
        let mut dims: HashMap<(String, i32), Vec<(i32, String)>> = HashMap::new();
        for path in collect_erd_files(erb_root, csv_dir) {
            let Some((name, dim)) = erd_name_and_dim(&path) else { continue };
            if is_system_var(&name) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            let rows = dims.entry((name, dim)).or_default();
            for raw in text.split(['\n', '\r']) {
                let line = raw.trim_start_matches('\u{FEFF}');
                if line.is_empty() || line.starts_with(';') {
                    continue;
                }
                let mut it = line.split(',');
                let (Some(a), Some(b)) = (it.next(), it.next()) else { continue };
                let Ok(idx) = a.trim().parse::<i32>() else { continue };
                if idx < 0 {
                    continue;
                }
                let keyword = b.trim().to_string();
                if keyword.is_empty() {
                    continue;
                }
                // 同下标后者覆盖（`loadDataTo` 语义）
                if let Some(slot) = rows.iter_mut().find(|(i, _)| *i == idx) {
                    slot.1 = keyword;
                } else {
                    rows.push((idx, keyword));
                }
            }
        }
        let mut erd_dims: HashMap<(String, i32), Vec<(String, i32)>> = HashMap::new();
        for (key, mut rows) in dims {
            rows.sort_by_key(|(i, _)| *i);
            erd_dims.insert(key, rows.into_iter().map(|(i, k)| (k, i)).collect());
        }
        // 合并各维（补全用）：同关键字保留首个下标，按名排序便于二分。
        let mut merged: HashMap<String, Vec<(String, i32)>> = HashMap::new();
        for ((name, _dim), rows) in &erd_dims {
            let slot = merged.entry(name.clone()).or_default();
            for (kw, idx) in rows {
                if !slot.iter().any(|(k, _)| k == kw) {
                    slot.push((kw.clone(), *idx));
                }
            }
        }
        for v in merged.values_mut() {
            v.sort_by(|a, b| a.0.cmp(&b.0));
        }
        self.erd_dims = erd_dims;
        self.erd_merged = merged;
    }

    /// 单点折叠（补全筛选用；与 `fold` 同向：名字必须精确命中）。
    pub fn index_of(&self, var: &str, keyword: &str) -> Option<i32> {
        let entries = self.entries(var)?;
        entries.binary_search_by(|(n, _)| n.as_str().cmp(keyword)).ok().map(|i| entries[i].1)
    }

    /// 所有族名（补全 `CFLAG` 这类族头时用）。
    pub fn family_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.families.iter().map(|f| f.var)
    }

    /// 装载了哪些族、各多少条（日志与测试读数）。
    pub fn summary(&self) -> Vec<(&'static str, usize)> {
        self.families.iter().map(|f| (f.var, f.entries.len())).collect()
    }

    pub fn total(&self) -> usize {
        self.families.iter().map(|f| f.entries.len()).sum()
    }
}

/// 与 `erbcc_lang::keywords::KeywordTables` 对拍完全相同的那套装载规则。
fn read_family(csv_dir: &Path, base: &str) -> Vec<(String, i32)> {
    let mut rows = read_pairs(&csv_dir.join(format!("{base}.csv")));
    // `loadDataTo`：同 index 后者覆盖，最终按下标升序。
    rows.sort_by_key(|(n, _)| *n);
    let mut out: Vec<(String, i32)> = Vec::new();
    for (idx, name) in rows {
        if name.is_empty() {
            continue;
        }
        match out.binary_search_by(|(n, _)| n.as_str().cmp(&name)) {
            Ok(_) => {} // 同名先到先得（`loadDataTo` 的 `or_insert` 语义）
            Err(pos) => out.insert(pos, (name, idx)),
        }
    }
    // `.als` 别名：只补「表里还没有」的名字。
    for (idx, name) in read_pairs(&csv_dir.join(format!("{base}.als"))) {
        if name.is_empty() {
            continue;
        }
        if out.binary_search_by(|(n, _)| n.as_str().cmp(&name)).is_err() {
            out.push((name, idx));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// 收集 ERD 源：只扫 `<erb_root>` 递归 `*.erd`。
///
/// **与上游的一处刻意差异**：上游 `KeywordTables::load_erd` 还把 `<csv_dir>` 顶层的 `*.csv`
/// 当 ERD 表（`*属性*.csv` 那种 `erd_names_by_index` 写法）。本仓不接这条：
/// - 本语料实测 `erd_names_by_index` 出现 **0** 次，接进来没有可验证的对象；
/// - 那条路径会把 `TRAIN.CSV` / `PALAM.CSV` 这类**系统关键字表**当成用户变量表，
///   而它们的名字在编译器侧不是 `#DIM` 变量（`fold("TRAIN", …)` 折不出），
///   接进来必然产生与编译器不一致的候选 —— 与「不猜」纪律冲突。
///
/// 若将来某语料真的用 CSV 形式声明 ERD 表，再接，并且用同一套 `fold` 对拍验收。
fn collect_erd_files(erb_root: &Path, _csv_dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![erb_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("erd")).unwrap_or(false) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// `SEMEN_MATRIX@2.ERD` → `("SEMEN_MATRIX", 2)`；无 `@n` ⇒ 第 1 维。
fn erd_name_and_dim(path: &Path) -> Option<(String, i32)> {
    let stem = path.file_stem()?.to_str()?;
    match stem.rsplit_once('@') {
        Some((base, dim)) if dim.chars().all(|c| c.is_ascii_digit()) && !dim.is_empty() => {
            Some((base.to_ascii_uppercase(), dim.parse().ok()?))
        }
        _ => Some((stem.to_ascii_uppercase(), 1)),
    }
}

/// 系统变量名不可能是用户 `#DIM`（上游 `load_erd` 同样跳过）。
fn is_system_var(name: &str) -> bool {
    super::tables::functables().var_of(name).is_some()
}

fn read_pairs(path: &Path) -> Vec<(i32, String)> {
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    let text = String::from_utf8_lossy(&bytes);
    let mut out = Vec::new();
    for raw in text.split(['\n', '\r']) {
        let line = raw.trim_start_matches('\u{FEFF}');
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let mut it = line.split(',');
        let (Some(a), Some(b)) = (it.next(), it.next()) else { continue };
        let Ok(idx) = a.trim().parse::<i32>() else { continue };
        out.push((idx, b.to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn corpus() -> Option<PathBuf> {
        let root = PathBuf::from(std::env::var("ERATW_GAMEDIR").ok()?);
        root.join("CSV").is_dir().then_some(root)
    }

    /// 与编译器折叠器逐条对拍：本仓的 `(关键字 → 下标)` 必须与 `KeywordTables::fold` 同值。
    #[test]
    fn entries_agree_with_compiler_fold() {
        let Some(root) = corpus() else { return };
        let idx = KeywordIndex::load(&root.join("CSV"));
        let tables = erbcc_lang::keywords::KeywordTables::load(&root.join("CSV"));
        assert!(idx.total() > 1000, "关键字总数过少：{}", idx.total());

        let mut checked = 0usize;
        for spec in FAMILIES {
            let Some(entries) = idx.entries(spec.var) else { continue };
            // 每个族抽头/中/尾三条即可（全量 3 万条 × 折叠不值得占测试时间）。
            let picks = [0usize, entries.len() / 2, entries.len().saturating_sub(1)];
            for i in picks {
                let Some((name, want)) = entries.get(i) else { continue };
                let got = tables.fold(spec.var, spec.fold_pos, name);
                assert_eq!(
                    got,
                    Some(*want as i64),
                    "族 {} 关键字 {:?}：本仓 {} vs 编译器 {:?}",
                    spec.var,
                    name,
                    want,
                    got
                );
                checked += 1;
            }
        }
        assert!(checked > 30, "对拍样本太少：{checked}");
    }

    /// ERD 用户变量表与编译器折叠器对拍：本仓 `(变量, 关键字 → 下标)` 必须能在编译器的
    /// `KeywordTables::fold` 里折出同一个值（维的下标位取 0..=3，任一命中即算一致 ——
    /// 维到 `pos` 的换算属上游 `erd_candidate_keys` 的职责，本仓只保证三元组不错）。
    #[test]
    fn erd_entries_agree_with_compiler_fold() {
        let Some(root) = corpus() else { return };
        let mut idx = KeywordIndex::empty();
        idx.load_erd(&root.join("ERB"), &root.join("CSV"));
        if idx.erd_len() == 0 {
            return;
        }
        let mut tables = erbcc_lang::keywords::KeywordTables::load(&root.join("CSV"));
        tables.load_erd(&[root.join("ERB")], &[root.join("CSV")]);

        let mut checked = 0usize;
        for ((name, _dim), rows) in idx.erd_dims_iter() {
            for (kw, want) in rows.iter().take(3) {
                let hit = (0..=3).any(|p| tables.fold(name, p, kw) == Some(*want as i64));
                assert!(
                    hit,
                    "ERD 表 {name} 的关键字 {kw:?} 期望下标 {want}，编译器各维都折不出"
                );
                checked += 1;
            }
        }
        assert!(checked > 0, "ERD 表非空却没对拍任何条目");
    }

    #[test]
    fn erd_files_are_listed_by_name_and_dim() {
        let dir = std::env::temp_dir().join(format!("emuera-erd-{}", std::process::id()));
        let erb = dir.join("ERB");
        let csv = dir.join("CSV");
        std::fs::create_dir_all(&erb).unwrap();
        std::fs::create_dir_all(&csv).unwrap();
        std::fs::write(erb.join("MY_TABLE@2.ERD"), "0,甲\n1,乙\n;2,注释\n3,丙\n").unwrap();
        std::fs::write(csv.join("_Rename.csv"), "0,x\n").unwrap();

        let mut idx = KeywordIndex::empty();
        idx.load_erd(&erb, &csv);
        assert_eq!(idx.erd_len(), 1, "只该装 1 张 ERD 表");
        let rows = idx.erd_dim("MY_TABLE", 2).expect("MY_TABLE@2");
        assert_eq!(rows.len(), 3, "注释行不该进表：{rows:?}");
        assert_eq!(rows[0].0, "甲");
        assert_eq!(rows[2], ("丙".to_string(), 3));
        assert!(idx.entries("MY_TABLE").is_some(), "补全视图应可查到");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_dir_yields_empty_index() {
        let idx = KeywordIndex::load(Path::new("/definitely/not/a/dir"));
        assert!(idx.is_empty());
        assert_eq!(idx.total(), 0);
    }
}
