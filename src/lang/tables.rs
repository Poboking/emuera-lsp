//! 词表装载 —— 编译期嵌入 `erbcc-rs` 随仓的 TSV，进程内一次解析。
//!
//! 为什么不复制一份到本仓：那正是上一版「两份词表漂移」的病根。这里 `include_str!` 直接读
//! 兄弟仓的 TSV 文件，编译器改了表，LSP 下次编译自动跟上（找不到文件是**编译期**错误，
//! 不会静默降级）。

use std::sync::OnceLock;

use erbcc_rs::stmt::FunctionTables;
use erbcc_rs::tables::{BuiltinTable, OpcodeTable};

const DATA: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../eratw-安卓移植计划/eratw-android/tools/erbcc-rs/tests/data/"
);

/// 内建函数表（`builtins.tsv`，单源 = core-vm `Builtins.registry`）。
pub fn builtins() -> &'static BuiltinTable {
    static T: OnceLock<BuiltinTable> = OnceLock::new();
    T.get_or_init(|| {
        BuiltinTable::from_tsv(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../eratw-安卓移植计划/eratw-android/tools/erbcc-rs/tests/data/builtins.tsv"
        )))
        .expect("builtins.tsv 必须可解析")
    })
}

/// 指令表（`opcodes.tsv`，单源 = `Opcode.NAMES` + `StatementAliases.ALL`）。
pub fn opcodes() -> &'static OpcodeTable {
    static T: OnceLock<OpcodeTable> = OnceLock::new();
    T.get_or_init(|| {
        OpcodeTable::from_tsv(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../eratw-安卓移植计划/eratw-android/tools/erbcc-rs/tests/data/opcodes.tsv"
        )))
        .expect("opcodes.tsv 必须可解析")
    })
}

/// 语句码表（`funcodes.tsv`：语句码 + 变量族 + 内建方法 + 内建函数返回类型）。
pub fn functables() -> &'static FunctionTables {
    static T: OnceLock<FunctionTables> = OnceLock::new();
    T.get_or_init(|| {
        FunctionTables::from_tsv(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../eratw-安卓移植计划/eratw-android/tools/erbcc-rs/tests/data/funcodes.tsv"
        )))
        .expect("funcodes.tsv 必须可解析")
    })
}

/// 数据目录（测试夹具与 `erbcc` 对拍用；生产路径不读盘）。
pub fn data_dir() -> &'static str {
    DATA
}

/// 内建函数的形参区间文案：`2` / `1..3` / `≥1`。
pub fn arity_text(min: i32, max: i32) -> String {
    if max < 0 {
        format!("≥{min}")
    } else if min == max {
        format!("{min}")
    } else {
        format!("{min}..{max}")
    }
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
}
