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
        Self { families, by_var }
    }

    pub fn is_empty(&self) -> bool {
        self.families.is_empty()
    }

    /// 该族的关键字（找不到 → `None`，调用方据此决定「不猜」）。
    pub fn entries(&self, var: &str) -> Option<&[(String, i32)]> {
        let up = var.to_ascii_uppercase();
        let idx = *self.by_var.get(up.as_str())?;
        Some(&self.families[idx].entries)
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

    #[test]
    fn missing_dir_yields_empty_index() {
        let idx = KeywordIndex::load(Path::new("/definitely/not/a/dir"));
        assert!(idx.is_empty());
        assert_eq!(idx.total(), 0);
    }
}
