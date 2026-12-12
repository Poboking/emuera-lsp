//! 词表的**编译期嵌入**（本 crate 第二个、也是最后一个非上游文件）。
//!
//! 上游把词表 TSV 放在 `tests/data/` 下，只有 `stmt.rs` 的**测试**用 `include_str!` 取它；
//! 生产路径（`erbcc` 二进制）由 CLI 参数指定路径。语言服务没有 CLI，需要把表打进二进制，
//! 于是这里做一次 `include_str!` + `OnceLock`：
//!
//! - 零手抄：表就是 `sync.py` 从上游逐字节拷来的那四份 TSV（`upstream.lock` 有 sha256）；
//! - 零 IO：进程内解析一次，之后全是借用；
//! - 找不到文件是**编译期**错误（`include_str!` 语义），不会静默降级成空表。
//!
//! 为什么放 `tests/data/` 而不另建 `data/`：上游测试用 `../tests/data/…` 相对路径，改目录就要
//! 改上游文件，那就不再是「逐字节副本」了。宁可让数据目录名丑一点，也别让副本开始漂。

use std::sync::OnceLock;

use crate::stmt::FunctionTables;
use crate::tables::{BuiltinTable, OpcodeTable};

/// 内建函数表（`builtins.tsv`，单源 = core-vm `Builtins.registry`）。
pub fn builtins() -> &'static BuiltinTable {
    static T: OnceLock<BuiltinTable> = OnceLock::new();
    T.get_or_init(|| {
        BuiltinTable::from_tsv(include_str!("../tests/data/builtins.tsv"))
            .expect("builtins.tsv 随 crate 提供，必须可解析")
    })
}

/// 指令表（`opcodes.tsv`，单源 = `Opcode.NAMES` + `StatementAliases.ALL`）。
pub fn opcodes() -> &'static OpcodeTable {
    static T: OnceLock<OpcodeTable> = OnceLock::new();
    T.get_or_init(|| {
        OpcodeTable::from_tsv(include_str!("../tests/data/opcodes.tsv"))
            .expect("opcodes.tsv 随 crate 提供，必须可解析")
    })
}

/// 语句码 / 变量族 / 内建方法 / 内建函数返回类型（`funcodes.tsv`）。
pub fn functables() -> &'static FunctionTables {
    static T: OnceLock<FunctionTables> = OnceLock::new();
    T.get_or_init(|| {
        FunctionTables::from_tsv(include_str!("../tests/data/funcodes.tsv"))
            .expect("funcodes.tsv 随 crate 提供，必须可解析")
    })
}

/// 内建函数形参区间文案：`2` / `1..3` / `≥1`。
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
    fn tables_are_embedded_and_parse() {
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
