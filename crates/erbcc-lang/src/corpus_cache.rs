//! 语料读取 shim —— 本 crate 里**唯一**不是上游逐字节副本的文件。
//!
//! 上游 `erbcc-rs/src/corpus_cache.rs`（586 行）是一层「按语料根缓存文件内容」的 IO 缓存，
//! 它服务的是编译器的多趟流水线（同一批文件被 probe / emit / meta 反复读）。它只为一处并行映射
//! 就 `use crate::pipeline::…`，而 `pipeline` 是整套构建编排 —— 抽进语言前端等于把编译器搬过来。
//!
//! 因此这里保留**上游被调用到的五个函数与它们的控制流语义**，去掉缓存层：
//!
//! | 函数 | 上游 | 本 shim |
//! |---|---|---|
//! | [`root_matches`] | 缓存根 == 入参 | 恒 `false` ⇒ 调用方走「未命中」分支（上游的兜底路径） |
//! | [`paths_with_extension`] | 命中则给文件清单 | 恒 `None` ⇒ 调用方自己 walk（同上） |
//! | [`has_extension`] | 命中则给布尔 | 恒 `None` ⇒ 同上 |
//! | [`read_cow`] | 命中返回借用 | 直接 `std::fs::read` 返回 `Cow::Owned` |
//! | [`cache_dir`] | 缓存目录 | 仅作路径拼接，语言前端不落盘 |
//!
//! **语义为什么不变**：上游调用方（[`crate::config::load_erh_macros`] 与
//! [`crate::keywords::KeywordTables::load_erd`]）都是「命中走快路径、未命中走全量 walk」，
//! 两条路径的**结果**相同，差别只在耗时。语言服务本身有文档缓存，不需要第二层文件缓存；
//! 实测项目装载（含 217 份 ERH）174 ms，够用。

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// 缓存目录（上游按语料根算一个目录；本 shim 不落盘，仅保留签名）。
pub fn cache_dir(root: &Path) -> PathBuf {
    root.join(".erbcc-cache")
}

/// 缓存是否属于这个语料根。恒 `false` ⇒ 调用方走全量 walk。
pub fn root_matches(_root: &Path) -> bool {
    false
}

/// 缓存里某扩展名的文件清单。恒 `None` ⇒ 调用方自己遍历目录。
pub fn paths_with_extension(_ext: &str) -> Option<Vec<PathBuf>> {
    None
}

/// 缓存是否含该扩展名。恒 `None` ⇒ 未知。
pub fn has_extension(_ext: &str) -> Option<bool> {
    None
}

/// 读文件（无缓存，直接 `std::fs`）。签名与上游一致，`Cow::Owned` 走同一分支。
pub fn read_cow(p: &Path) -> std::io::Result<Cow<'static, [u8]>> {
    std::fs::read(p).map(Cow::Owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_cow_reads_real_file() {
        let dir = std::env::temp_dir().join(format!("erbcc-lang-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.erb");
        std::fs::write(&f, b"PRINT 1\n").unwrap();
        assert_eq!(&*read_cow(&f).unwrap(), b"PRINT 1\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn miss_path_is_always_taken() {
        // 这两个恒 miss 是「语义不变」的前提：调用方必须落到全量 walk 分支。
        assert!(!root_matches(Path::new("/")));
        assert!(paths_with_extension("erh").is_none());
        assert!(has_extension("erh").is_none());
    }
}
