//! 关键字名表：CSV / `.als` 别名 → 整数（`ConstantData` 的折叠语义）。
//!
//! 语义权威：`reference/emuera-cs/MinorShift.Emuera.Runtime.Script.Data/ConstantData.cs`
//!
//! - `:672-756 LoadData`：29 个槽位 `loadDataTo(<CSV>, slot, …)`，随后**按槽位号**建
//!   `nameToIntDics`（`:711-737`）：空名跳过、`j == 10`（STR.CSV）跳过、同名**先到先得**；
//!   再把同基名 `.als` 的别名补进「尚不存在」的键。
//! - `:1747-1839 loadDataTo`：逐行 `Split(',')`；第 0 段 int（坏行跳过）；第 1 段**不 trim**
//!   直接作为名字；同一 index 重复时后者覆盖。
//! - `:1841-1903 loadAliases`：`array[0]` int、`array[1].Trim()` 为名；别名表内同名**先到先得**。
//! - `:914-1204 GetKeywordDictionary`：变量码 → 槽位（详见本文件 `SPEC`）；`CDFLAG` 按
//!   `index` 选 CDFLAG1/CDFLAG2。
//!
//! Kotlin 对偶：`core-vm/src/jvmMain/kotlin/com/eratw/port/core/compile/ConstantKeywordResolver.kt:59-88`
//! （空关键字不折、RELATION 不折、其余按 `SystemLayout.keywords` 查系统表）。
//! 调用点：`core-vm/.../expr/Parser.kt:687-695` —— 字符串下标位在装载期折成 `IntLiteral`，
//! 折不到才保留 `KeywordIndexArg`（运行期查表）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 槽位顺序 = `ConstantData.cs:672-756` 的 `loadDataTo` 调用序（下标即槽位号）。
const SLOTS: [&str; 29] = [
    "ABL", "EXP", "TALENT", "PALAM", "TRAIN", "MARK", "ITEM", "BASE", "SOURCE", "EX", "STR",
    "EQUIP", "TEQUIP", "FLAG", "TFLAG", "CFLAG", "TCVAR", "CSTR", "STAIN", "CDFLAG1", "CDFLAG2",
    "STRNAME", "TSTR", "SAVESTR", "GLOBAL", "GLOBALS", "DAY", "TIME", "MONEY",
];

/// 变量名（大写）→（槽位名, 关键字所在下标的期望值, 是否按 dim 切槽）。
///
/// 照抄 `core-vm/.../vars/SystemLayout.kt:233-276` 的 `keywords` 表，与
/// `ConstantData.cs:914-1204 GetKeywordDictionary` 的 `num` 逐项一致。
const SPEC: &[(&str, &str, i32, bool)] = &[
    ("ABL", "ABL", 1, false),
    ("EXP", "EXP", 1, false),
    ("TALENT", "TALENT", 1, false),
    ("UP", "PALAM", 0, false),
    ("DOWN", "PALAM", 0, false),
    ("PALAM", "PALAM", 1, false),
    ("JUEL", "PALAM", 1, false),
    ("GOTJUEL", "PALAM", 1, false),
    ("CUP", "PALAM", 1, false),
    ("CDOWN", "PALAM", 1, false),
    ("TRAINNAME", "TRAIN", 0, false),
    ("MARK", "MARK", 1, false),
    ("ITEM", "ITEM", 0, false),
    ("ITEMSALES", "ITEM", 0, false),
    ("ITEMPRICE", "ITEM", 0, false),
    ("LOSEBASE", "BASE", 0, false),
    ("BASE", "BASE", 1, false),
    ("MAXBASE", "BASE", 1, false),
    ("DOWNBASE", "BASE", 1, false),
    ("SOURCE", "SOURCE", 1, false),
    ("EX", "EX", 1, false),
    ("NOWEX", "EX", 1, false),
    ("EQUIP", "EQUIP", 1, false),
    ("TEQUIP", "TEQUIP", 1, false),
    ("FLAG", "FLAG", 0, false),
    ("TFLAG", "TFLAG", 0, false),
    ("CFLAG", "CFLAG", 1, false),
    ("TCVAR", "TCVAR", 1, false),
    ("CSTR", "CSTR", 1, false),
    ("STAIN", "STAIN", 1, false),
    ("CDFLAGNAME1", "CDFLAG1", 0, false),
    ("CDFLAGNAME2", "CDFLAG2", 0, false),
    ("CDFLAG", "CDFLAG1", 1, true),
    ("STR", "STRNAME", 0, false),
    ("TSTR", "TSTR", 0, false),
    ("SAVESTR", "SAVESTR", 0, false),
    ("GLOBAL", "GLOBAL", 0, false),
    ("GLOBALS", "GLOBALS", 0, false),
    ("RELATION", "RELATION", 1, false),
    ("DAY", "DAY", 0, false),
    ("TIME", "TIME", 0, false),
    ("MONEY", "MONEY", 0, false),
];

/// 名字表键（大写槽位名）→（关键字 → 整数）。
pub struct KeywordTables {
    tables: HashMap<&'static str, HashMap<String, i32>>,
    /// ERD 用户变量关键字表（`ConstantData.cs:758-793 UserDefineLoadData` +
    /// `:1113-1128` 的 `erdNameToIntDics`）：键 = `NAME` / `NAME@n`（n 从 1 起），
    /// 值 = 关键字 → 下标。装载口径照 `UserKeywordTables.kt:146-251`。
    erd: HashMap<String, HashMap<String, i32>>,
}

impl KeywordTables {
    /// 读 `<csv_dir>/*.csv` 与同基名 `*.als`。目录不存在 ⇒ 空表（全部不折，等价于旧行为）。
    pub fn load(csv_dir: &Path) -> KeywordTables {
        let mut tables: HashMap<&'static str, HashMap<String, i32>> = HashMap::new();
        for (slot, file) in SLOTS.iter().enumerate() {
            if slot == 10 {
                // `ConstantData.cs:711-737`：STR.CSV（槽 10）只装字符串常量表本身，
                // 不进 `nameToIntDics`（`j == 10` 跳过）。
                continue;
            }
            let csv = csv_dir.join(format!("{file}.csv"));
            let names: Vec<(i32, String)> = read_pairs(&csv, false);
            // `loadDataTo`（ConstantData.cs:1796-1802）：同 index 行**后写覆盖** array 槽位
            // （重复 index 仅告警、不跳过）；随后按 index 升序建 nameToIntDics，同名先到者胜
            // （ConstantData.cs:711-737）。旧实现先按 index 排序再按 name `or_insert`，
            // 同 index 不同名会让两个名字都进 dict（F-A-07），与 C# 最终只留最后写入名不符。
            let mut index_name: std::collections::BTreeMap<i32, String> =
                std::collections::BTreeMap::new();
            for (n, name) in &names {
                if name.is_empty() {
                    continue;
                }
                index_name.insert(*n, name.clone());
            }
            let mut dict: HashMap<String, i32> = HashMap::new();
            for (n, name) in &index_name {
                dict.entry(name.clone()).or_insert(*n);
            }
            let als_dir = csv.with_extension("als");
            for (n, name) in read_pairs(&als_dir, true) {
                if name.is_empty() || dict.contains_key(&name) {
                    continue;
                }
                dict.insert(name, n);
            }
            tables.insert(SLOTS[slot], dict);
        }
        KeywordTables { tables, erd: HashMap::new() }
    }

    /// 装载 ERD 用户变量关键字表（`ConstantData.cs:758-793`：`<root>/ERB` 递归 `*.erd` +
    /// `<root>/CSV` 顶层 `*.csv`；文件名去扩展名大写即变量名，`NAME@n` 为多维逐维表）。
    ///
    /// 与 Kotlin `UserKeywordTables.foldSnapshot`（`:222-251`）同口径：
    /// - `_` 前缀的引擎内部 csv（`_Rename` / `_Replace`）不是下标表，跳过；
    /// - 系统变量名（`SPEC` 里有的）不可能是用户 `#DIM`，跳过（否则会折出原版没有的形态）；
    /// - 同一关键字落在两个下标（同文件或跨文件）⇒ 原版 `DuplicateErdKey`，整张表**不折**
    ///   （`:180` 抛错 → `foldSnapshot` 的 `runCatching` 返回 null）；
    /// - 空关键字不占位（`:178`）、`< 0` 或非整数行跳过（`:150-154`）。
    pub fn load_erd(&mut self, erb_roots: &[PathBuf], csv_dirs: &[PathBuf]) {
        // PERF-13 第四轮（2026-12-09）：ERD 表内容寻址缓存。
        //
        // `load_erd` 每次都要把 `CSV/` 目录重读一遍（本机 0.6–0.8 s，全量启动第三大单点）：
        // 目录里 `.erd` 是 0 份（直方图已证），命中的全是 `*属性*.csv` 一组一组的
        // `erd_names_by_index` 行解析。产物只取决于 CSV 目录的**文件集合与内容**
        //（键 = 文件名的 size+mtime 指纹，与语料 pack 同口径：改一份只需重算一次），
        // 因此整张 `erd` 表可以按指纹缓存，命中即反序列化（≈10–20 ms）。
        let stamp = erd_stamp(erb_roots, csv_dirs);
        let cache_root = erb_roots.first().map(|r| crate::corpus_cache::cache_dir(r));
        if let Some(dir) = cache_root.as_deref() {
            if let Some(map) = read_erd_cache(dir, &stamp) {
                self.erd = map;
                return;
            }
        }
        let mut groups: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for root in erb_roots {
            // 语料缓存已 walk 过同一棵树并记了扩展名直方图：没有 `.erd` 就不必再走一遍
            // （全量语料实测 2.8 s 扫 0 个文件）。缓存未开 / 根不匹配时照旧 walk。
            if crate::corpus_cache::root_matches(root)
                && crate::corpus_cache::has_extension("erd") == Some(false)
            {
                continue;
            }
            let mut files: Vec<PathBuf> = Vec::new();
            walk_ext(root, &mut files, "erd");
            for f in files {
                if let Some(k) = erd_base_key(&f, "erd") {
                    groups.entry(k).or_default().push(f);
                }
            }
        }
        for dir in csv_dirs {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            for ent in rd.flatten() {
                let f = ent.path();
                if !f.is_file() {
                    continue;
                }
                if let Some(k) = erd_base_key(&f, "csv") {
                    groups.entry(k).or_default().push(f);
                }
            }
        }
        for (name, mut files) in groups {
            if name.starts_with('_') {
                continue;
            }
            if SPEC.iter().any(|(v, _, _, _)| *v == name) {
                continue;
            }
            files.sort();
            let mut by_index: Vec<HashMap<i32, String>> = Vec::with_capacity(files.len());
            let mut extent = 0i32;
            for f in &files {
                let m = erd_names_by_index(f);
                if let Some(max) = m.keys().max() {
                    extent = extent.max(max + 1);
                }
                by_index.push(m);
            }
            if extent <= 0 {
                continue;
            }
            let mut table: HashMap<String, i32> = HashMap::new();
            let mut dup = false;
            'outer: for i in 0..extent {
                for m in &by_index {
                    let Some(kw) = m.get(&i) else { continue };
                    if kw.is_empty() {
                        continue;
                    }
                    if table.contains_key(kw) {
                        dup = true;
                        break 'outer;
                    }
                    table.insert(kw.clone(), i);
                }
            }
            if dup || table.is_empty() {
                continue;
            }
            self.erd.insert(name, table);
        }
        if let Some(dir) = cache_root.as_deref() {
            write_erd_cache(dir, &stamp, &self.erd);
        }
    }

    /// `ConstantKeywordResolver.resolve` 的对偶：`pos` 是**0 基**下标位
    /// （`Parser.kt:687-695` 的 `mapIndexed` 下标，与 C# `GetKeywordDictionary` 的
    /// `index` 同口径）。
    pub fn fold(&self, var_name: &str, pos: i32, keyword: &str) -> Option<i64> {
        if keyword.is_empty() {
            return None;
        }
        let up = crate::java_unicode_upper::uppercase_str(var_name);
        // `ConstantKeywordResolver.kt:59-88`：RELATION 走 chara 表，编译器不折。
        if up == "RELATION" {
            return None;
        }
        if let Some((_, table, expect, by_dim)) = SPEC.iter().find(|(v, _, _, _)| *v == up).copied() {
            let slot = if by_dim {
                match pos {
                    1 => "CDFLAG1",
                    2 => "CDFLAG2",
                    _ => return None,
                }
            } else if expect == pos {
                table
            } else {
                return None;
            };
            // 系统变量走系统表，**不回落** ERD（`ConstantKeywordResolver.kt:59-88`：系统表查不到
            // 就返回 null，不会去用户表里猜）。
            return self.tables.get(slot)?.get(keyword).map(|v| *v as i64);
        }
        // ERD 用户变量：`candidateTableKeys`（`UserKeywordTables.kt:271-275`）——
        // `NAME` / `NAME@dim` / `NAME@(dim+1)`；多候选命中值唯一才折，绝不猜。
        let mut hit: Option<i32> = None;
        for key in erd_candidate_keys(&up, pos) {
            let Some(dict) = self.erd.get(&key) else { continue };
            let Some(v) = dict.get(keyword) else { continue };
            match hit {
                None => hit = Some(*v),
                Some(prev) if prev == *v => {}
                Some(_) => return None,
            }
        }
        hit.map(|v| v as i64)
    }

    /// 已装载的 ERD 表张数（启动行读数用）。
    pub fn erd_len(&self) -> usize {
        self.erd.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tables.values().all(|t| t.is_empty())
    }
}

/// 一个 CSV / .als 文件的 `(index, 名字)` 序列。
///
/// `trim_name` 区分两种口径：`loadDataTo` **不 trim**（`:1747-1839`），
/// `loadAliases` 对 `array[1].Trim()` 取名字（`:1841-1903`）。
fn read_pairs(path: &Path, trim_name: bool) -> Vec<(i32, String)> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in crate::logical::read_all_lines(&bytes) {
        if line.starts_with(';') || line.trim().is_empty() {
            continue;
        }
        let mut it = line.split(',');
        let (Some(idx), Some(name)) = (it.next(), it.next()) else {
            continue;
        };
        let Ok(idx) = idx.trim().parse::<i32>() else {
            continue;
        };
        out.push((idx, if trim_name { name.trim().to_string() } else { name.to_string() }));
    }
    out
}


/// ERD 表文件名 → 变量名（去扩展名大写；`M_SPELL@1.csv` ⇒ `M_SPELL@1`）。
fn erd_base_key(path: &Path, want: &str) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if !name.to_lowercase().ends_with(&format!(".{want}")) {
        return None;
    }
    Some(name[..name.len() - want.len() - 1].to_uppercase())
}

/// 一张 ERD 表文件 → 「下标 → 关键字」（`UserKeywordTables.kt:146-157` `namesByIndex`）。
///
/// 每行 `下标,关键字[,…]`：列数 < 2 / 首列非整数 / 下标为负 ⇒ 丢行；关键字**不 trim**
/// （`ConstantData.cs:1802` 的 `array[num2] = ...` 原样写）。
fn erd_names_by_index(path: &Path) -> HashMap<i32, String> {
    let Ok(bytes) = std::fs::read(path) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for line in crate::logical::read_all_lines(&bytes) {
        let mut it = line.split(',');
        let (Some(idx), Some(name)) = (it.next(), it.next()) else {
            continue;
        };
        let Ok(idx) = idx.trim().parse::<i32>() else {
            continue;
        };
        if idx < 0 {
            continue;
        }
        out.insert(idx, name.to_string());
    }
    out
}

/// `candidateTableKeys`（`UserKeywordTables.kt:271-275`）：`NAME` / `NAME@dim` / `NAME@(dim+1)`。
fn erd_candidate_keys(var_upper: &str, dim: i32) -> Vec<String> {
    let mut out = vec![var_upper.to_string()];
    if dim >= 1 {
        out.push(format!("{var_upper}@{dim}"));
    }
    out.push(format!("{var_upper}@{}", dim + 1));
    out.dedup();
    out
}


fn walk_ext(dir: &Path, out: &mut Vec<PathBuf>, want: &str) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        // `entry.file_type()`（Windows 上随 `read_dir` 一并取回）替代 `path.is_dir()`
        // 的逐条 stat。符号链接目录仍按「跟随」处理，语义与旧版一致。
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() || (ft.is_symlink() && p.is_dir()) {
            walk_ext(&p, out, want);
        } else if p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case(want)).unwrap_or(false) {
            out.push(p);
        }
    }
}

/// CSV/ERD 目录的**内容指纹**：文件名 + size + mtime（纳秒），按文件名字典序拼串后 sha256。
///
/// 与语料 pack 的失效判据同口径 —— 文件名/大小/时间三者全等都算「没变」，任何一份 CSV 被
/// 改写或增删都会换指纹。不做内容 sha 是刻意的：CSV 目录有几百份、总量不大，读一遍内容反而
/// 比 stat 慢（本机 stat 0.01 ms vs 读 0.2+ ms）。
fn erd_stamp(erb_roots: &[PathBuf], csv_dirs: &[PathBuf]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut rows: Vec<(String, u64, u128)> = Vec::new();
    for dir in csv_dirs {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for ent in rd.flatten() {
            let f = ent.path();
            let Ok(md) = ent.metadata() else { continue };
            if !md.is_file() {
                continue;
            }
            let name = match f.file_name().and_then(|n| n.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            rows.push((name, md.len(), mtime));
        }
    }
    // `.erd` 与 CSV 同基名会进同一组（`ErbLoader` 口径）；语料里通常 0 份，但真有时必须进指纹。
    for root in erb_roots {
        if crate::corpus_cache::root_matches(root)
            && crate::corpus_cache::has_extension("erd") == Some(false)
        {
            continue;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        walk_ext(root, &mut files, "erd");
        for f in files {
            let Ok(md) = std::fs::metadata(&f) else { continue };
            let name = f.to_string_lossy().to_string();
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            rows.push((name, md.len(), mtime));
        }
    }
    rows.sort();
    for (name, len, mtime) in rows {
        h.update(name.as_bytes());
        h.update(b"\0");
        h.update(len.to_le_bytes());
        h.update(mtime.to_le_bytes());
    }
    let digest = h.finalize();
    let bytes: &[u8] = digest.as_ref();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("erd-v1:{hex}")
}

fn erd_cache_path(dir: &Path) -> PathBuf {
    dir.join("kw-erd.bin")
}

type ErdMap = HashMap<String, HashMap<String, i32>>;

/// 读缓存：指纹不一致、文件缺失、解码失败一律 `None`（回落重算，绝不拿旧表凑合）。
fn read_erd_cache(dir: &Path, stamp: &str) -> Option<ErdMap> {
    let bytes = std::fs::read(erd_cache_path(dir)).ok()?;
    let (fp, map): (String, ErdMap) = bincode::deserialize(&bytes).ok()?;
    if fp != stamp {
        return None;
    }
    Some(map)
}

/// 落盘（原子换名；失败只影响下次变慢，绝不影响本次结果）。
fn write_erd_cache(dir: &Path, stamp: &str, map: &ErdMap) {
    let Ok(bytes) = bincode::serialize(&(stamp.to_string(), map)) else { return };
    let path = erd_cache_path(dir);
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &bytes).is_err() {
        return;
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::rename(&tmp, &path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_tables() -> (PathBuf, KeywordTables) {
        let dir = std::env::temp_dir().join(format!("erbcc-kw-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("SOURCE.csv"), "20,欢乐\n10,情爱\n").unwrap();
        std::fs::write(dir.join("SOURCE.als"), "20, 歓楽\n10,情愛\n").unwrap();
        std::fs::write(dir.join("FLAG.csv"), "836,￥流通\n").unwrap();
        std::fs::write(dir.join("CFLAG.csv"), "322,心情不快\n").unwrap();
        (dir.clone(), KeywordTables::load(&dir))
    }

    #[test]
    fn fold_system_tables() {
        let (dir, t) = tmp_tables();
        // SOURCE 的关键字位在 1（`ConstantData.cs:914-1204` SOURCE→num 1）。
        assert_eq!(t.fold("SOURCE", 1, "歓楽"), Some(20));
        assert_eq!(t.fold("SOURCE", 1, "情愛"), Some(10));
        assert_eq!(t.fold("FLAG", 0, "￥流通"), Some(836));
        assert_eq!(t.fold("CFLAG", 1, "心情不快"), Some(322));
        // 下标位不符 ⇒ 不折（`keywordIndex` 的 dim 校验）。
        assert_eq!(t.fold("SOURCE", 0, "歓楽"), None);
        // 空关键字 / 未知名 ⇒ 不折。
        assert_eq!(t.fold("SOURCE", 1, ""), None);
        assert_eq!(t.fold("SOURCE", 1, "不存在"), None);
        // 非系统变量（用户 #DIM）⇒ 系统表不折（ERD 表才有份）。
        assert_eq!(t.fold("MYVAR", 0, "歓楽"), None);
        // RELATION 走 chara 表，编译器不折（`ConstantKeywordResolver.kt:59-88`）。
        assert_eq!(t.fold("RELATION", 1, "歓楽"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ERD 用户变量表（`ConstantData.cs:758-793`）：`M_TFLAG` 这类用户 `#DIM` 的字符串下标
    /// 在装载期折成 `IntLiteral`（基线 `VM_TFLAG/.../L17` vs 构造 `KM_TFLAG#0:S"时间因子类型"`）。
    #[test]
    fn fold_erd_user_tables() {
        let root = std::env::temp_dir().join(format!("erbcc-kw3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let csv = root.join("CSV");
        let erb = root.join("ERB");
        std::fs::create_dir_all(&csv).unwrap();
        std::fs::create_dir_all(&erb).unwrap();
        std::fs::write(erb.join("M_TFLAG.erd"), "17,时间因子类型\n14,成功\n").unwrap();
        // 同名 1 维 + `@2` 两张表：`pos=0` 只该命中无后缀那张。
        std::fs::write(csv.join("M_SPELL@1.csv"), "14,避孕符咒\n").unwrap();
        std::fs::write(csv.join("M_SPELL@2.csv"), "0,符咒数量\n").unwrap();
        // 重键表（两行同一关键字）⇒ 原版 DuplicateErdKey，整张表不折。
        std::fs::write(erb.join("M_DUP.erd"), "1,甲\n2,甲\n").unwrap();
        let mut t = KeywordTables::load(&csv);
        t.load_erd(&[erb.clone()], &[csv.clone()]);
        assert_eq!(t.erd_len(), 3, "M_TFLAG / M_SPELL@1 / M_SPELL@2 三张，M_DUP 重键表必须被丢弃");
        assert_eq!(t.fold("M_TFLAG", 0, "时间因子类型"), Some(17));
        assert_eq!(t.fold("m_tflag", 0, "成功"), Some(14));
        assert_eq!(t.fold("M_TFLAG", 0, "不存在"), None);
        assert_eq!(t.fold("M_DUP", 0, "甲"), None);
        // 系统变量名不进 ERD（`foldSnapshot` 的 systemNames 排除）。
        assert_eq!(t.fold("FLAG", 0, "时间因子类型"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn placeholder_files_are_ignored() {
        // `.als` 里已在 `.csv` 定义的名字不覆盖；里先到先得。
        let dir = std::env::temp_dir().join(format!("erbcc-kw2-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("DAY.csv"), "1,朝\n").unwrap();
        std::fs::write(dir.join("DAY.als"), "1,朝\n2,朝\n").unwrap();
        let t = KeywordTables::load(&dir);
        assert_eq!(t.fold("DAY", 0, "朝"), Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
