//! 词表门面 —— 直接转手 `erbcc-lang` 的编译期嵌入表，并预构建**补全候选**。
//!
//! 为什么要预构建：补全每个按键都会问一次「有哪些指令/内建函数/变量族」。原始写法是每次遍历
//! 669 条记录 + 逐条格式化 detail 字符串（每次按键上百次 `format!`），然后在 12 万用户函数里
//! 线性挑前缀。这里把「与项目无关、永不变化」的那部分算一次：
//!
//! - [`alias_items`] / [`builtin_items`] / [`family_items`]：按名字升序的 `(label, detail)`，
//!   配合 [`prefix_slice`] 做**二分定位前缀区间**（O(log n + 命中数)）；
//! - 用户函数（项目相关）在 [`crate::lang::index::SymbolIndex`] 里用 `BTreeSet::range` 取前缀区间。
//!
//! detail 里刻意不带「项目相关」信息（如定义位置），那类信息由调用方追加。

use std::sync::OnceLock;

pub use erbcc_lang::embedded::{arity_text, builtins, functables, opcodes};

/// `(label, detail)`，按 `label` 升序（用 `partition_point` 二分的前提）。
pub type Item = (String, String);

fn sorted(mut v: Vec<Item>) -> Vec<Item> {
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup_by(|a, b| a.0 == b.0);
    v
}

/// 指令/别名候选（带 opcode 与规范名）。
pub fn alias_items() -> &'static [Item] {
    static T: OnceLock<Vec<Item>> = OnceLock::new();
    T.get_or_init(|| {
        sorted(
            opcodes()
                .aliases()
                .iter()
                .map(|a| {
                    (
                        a.name.clone(),
                        format!("指令 · opcode {} · variant {}（规范名 {}）", a.opcode, a.variant, a.canonical),
                    )
                })
                .collect(),
        )
    })
}

/// 内建函数候选（带返回型与元数）。未落地的 placeholder 不进候选。
pub fn builtin_items() -> &'static [Item] {
    static T: OnceLock<Vec<Item>> = OnceLock::new();
    T.get_or_init(|| {
        sorted(
            builtins()
                .rows()
                .iter()
                .filter(|r| !r.placeholder)
                .map(|r| {
                    (
                        r.name.clone(),
                        format!(
                            "内建函数 · → {} · {} 参{}",
                            r.ret_type,
                            arity_text(r.min_args, r.max_args),
                            if r.needs_expr_args { " · 需未求值实参" } else { "" }
                        ),
                    )
                })
                .collect(),
        )
    })
}

/// 变量族头候选（`(名字, 说明)`，与具体项目无关）。
pub fn family_items() -> &'static [(&'static str, &'static str)] {
    static T: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    T.get_or_init(|| {
        let mut v: Vec<(&'static str, &'static str)> = vec![
            ("FLAG", "整数标记"),
            ("TFLAG", "临时标记"),
            ("CFLAG", "角色标记（可用 CSV 关键字）"),
            ("CSTR", "角色字符串（可用 CSV 关键字）"),
            ("TALENT", "才能（可用 CSV 关键字）"),
            ("ABL", "能力（可用 CSV 关键字）"),
            ("EXP", "经验（可用 CSV 关键字）"),
            ("MARK", "刻印（可用 CSV 关键字）"),
            ("PALAM", "调教参数（可用 CSV 关键字）"),
            ("BASE", "基础值（可用 CSV 关键字）"),
            ("MAXBASE", "基础值上限"),
            ("ITEM", "所持物品（可用 CSV 关键字）"),
            ("SOURCE", "源（可用 CSV 关键字）"),
            ("EX", "经验值（可用 CSV 关键字）"),
            ("EQUIP", "装备栏"),
            ("TEQUIP", "临时装备栏"),
            ("TCVAR", "临时角色变量"),
            ("STAIN", "污渍（可用 CSV 关键字）"),
            ("SAVESTR", "存档字符串"),
            ("GLOBAL", "全局变量"),
            ("GLOBALS", "全局字符串"),
            ("LOCAL", "局部整数"),
            ("LOCALS", "局部字符串"),
            ("RESULT", "返回值"),
            ("RESULTS", "字符串返回值"),
            ("ARG", "实参"),
            ("ARGS", "字符串实参"),
            ("DAY", "日"),
            ("TIME", "时间"),
            ("MONEY", "所持金"),
        ];
        v.sort_by(|a, b| a.0.cmp(b.0));
        v
    })
}

/// `#` 指令（声明行）候选。
pub fn sharp_directives() -> &'static [(&'static str, &'static str)] {
    static T: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    T.get_or_init(|| {
        let mut v: Vec<(&'static str, &'static str)> = vec![
            ("#DIM", "整数变量声明"),
            ("#DIMS", "字符串变量声明"),
            ("#DIMR", "整数系列变量（自动成长）"),
            ("#DIMSR", "字符串系列变量（自动成长）"),
            ("#FUNCTION", "函数原型（带形参名）"),
            ("#FUNCTIONS", "字符串返回函数原型"),
            ("#FUNCTIONR", "系列返回值函数原型"),
            ("#FUNCTIONSR", "字符串系列返回函数原型"),
            ("#DEFINE", "编译期宏"),
            ("#GLOBAL", "全局变量声明"),
            ("#GLOBALS", "全局字符串变量声明"),
            ("#SAVEDATA", "存档变量声明"),
            ("#SAVEDATAS", "存档字符串变量声明"),
            ("#LOCALSIZE", "局部变量容量"),
            ("#LOCALSSIZE", "局部字符串变量容量"),
            ("#SINGLE", "单精度浮点"),
            ("#LATER", "延后解析"),
            ("#PRIOR", "提前解析"),
            ("#ONLY", "仅本函数"),
        ];
        v.sort_by(|a, b| a.0.cmp(b.0));
        v
    })
}

/// 在按名字升序的候选表里取 `prefix` 前缀区间（空前缀 = 全表）。
///
/// 调用方保证 `prefix` 已是大写（表里的名字全大写）。
pub fn prefix_slice<'a>(items: &'a [Item], prefix: &str) -> &'a [Item] {
    if prefix.is_empty() {
        return items;
    }
    let start = items.partition_point(|(name, _)| name.as_str() < prefix);
    let rest = &items[start..];
    let len = rest.partition_point(|(name, _)| name.starts_with(prefix));
    &rest[..len]
}

/// `&'static str` 名字表的同款前缀区间。
pub fn prefix_pairs<'a>(
    items: &'a [(&'static str, &'static str)],
    prefix: &str,
) -> &'a [(&'static str, &'static str)] {
    if prefix.is_empty() {
        return items;
    }
    let start = items.partition_point(|(name, _)| *name < prefix);
    let rest = &items[start..];
    let len = rest.partition_point(|(name, _)| name.starts_with(prefix));
    &rest[..len]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_load_and_are_non_empty() {
        assert!(builtins().len() > 200, "内建函数表过小：{}", builtins().len());
        assert!(opcodes().aliases().len() > 100);
        assert!(functables().codes().len() > 200);
        assert!(functables().var_rows().len() > 100);
        assert!(functables().method_names().len() > 100);
    }

    #[test]
    fn arity_text_shapes() {
        assert_eq!(arity_text(2, 2), "2");
        assert_eq!(arity_text(1, 3), "1..3");
        assert_eq!(arity_text(1, -1), "≥1");
    }

    #[test]
    fn prefix_slice_narrows_and_is_sorted() {
        let all = alias_items();
        assert!(all.len() > 100);
        let pr = prefix_slice(all, "PRINT");
        assert!(!pr.is_empty());
        assert!(pr.iter().all(|(n, _)| n.starts_with("PRINT")));
        // 空前缀 = 全表
        assert_eq!(prefix_slice(all, "").len(), all.len());
        // 不存在的名字 = 空
        assert!(prefix_slice(all, "ZZZZ").is_empty());
        // 排序不变式（二分的前提）
        assert!(all.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    #[test]
    fn builtin_items_skip_placeholders() {
        let items = builtin_items();
        assert!(items.iter().any(|(n, _)| n == "ABS"));
        assert!(items.iter().all(|(_, d)| !d.contains("尚未落地")));
    }

    #[test]
    fn family_and_sharp_tables_are_sorted() {
        assert!(family_items().windows(2).all(|w| w[0].0 <= w[1].0));
        assert!(sharp_directives().windows(2).all(|w| w[0].0 <= w[1].0));
        let pr = prefix_pairs(sharp_directives(), "#DI");
        assert_eq!(pr.len(), 4, "{pr:?}");
    }
}
