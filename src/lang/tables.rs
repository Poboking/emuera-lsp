//! 词表门面 —— 直接转手 `erbcc-lang` 的编译期嵌入表。
//!
//! 上一版这里用 `include_str!` 指向兄弟仓的 `tests/data/*.tsv`，导致「本仓 clone 后编不过」。
//! 现在词表属于 `erbcc-lang` crate 自己（由 `sync.py` 从上游逐字节抽取，`upstream.lock` 记 sha），
//! 本模块只做一层转发，调用方签名保持不变。

pub use erbcc_lang::embedded::{arity_text, builtins, functables, opcodes};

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
