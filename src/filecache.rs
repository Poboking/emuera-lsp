//! 跨文件内容的**小型缓存** —— 只服务「跳转/引用要给另一个文件的 range」这一条路径。
//!
//! 为什么需要：`goto_definition` / `references` 对跨文件命中要把「行号 + 行内字节区间」换算成
//! LSP `Range`，而 LSP 的列是 UTF-16，必须拿到那一行的原文。原实现每次命中都 `std::fs::read`
//! 整个文件（口上文件动辄 200 KB ~ 2 MB），一次「查引用」可能连读十几个文件。
//!
//! 策略：按 `(路径, mtime)` 缓存解码后的全文，容量小（默认 96 份）、满了整表清空（简单、无锁竞争
//! 之外的额外状态）。文件在编辑器里改动时 mtime 变 ⇒ 自然失效，不需要额外的失效广播。
//!
//! 注意：这里缓存的是**磁盘上的内容**，不是编辑器里的缓冲区。已打开文档的 range 走
//! [`crate::doc::DocStore`]，两者不混。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// 预算按**字节**而不是条数：早前按 96 条上限整表清空，在 200+ 文件的工作区里刚好造成
/// 「刚放进去就被清」的抖动（实测 2,000 条跨文件 range 命中几乎每次都是 miss，占掉整个请求 90%）。
const BUDGET_BYTES: usize = 64 * 1024 * 1024;

struct Entry {
    mtime: Option<SystemTime>,
    text: Arc<str>,
    /// 行索引一并缓存：`target_range_for` 每条命中都要用它把「行号 + 字节区间」换成 UTF-16 列。
    /// 早前只缓存正文，跨文件查 2,000 条命中就要重建 2,000 次行索引（实测占掉整个请求的 90%）。
    lines: Arc<crate::text::LineIndex>,
    /// 单调递增的访问/写入序号，用来近似 LRU 淘汰最旧的一半。
    stamp: u64,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, Entry>> {
    static C: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_stamp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

fn entry_bytes(e: &Entry) -> usize {
    e.text.len() + e.lines.line_count() as usize * 4
}

/// 读一个文件的解码文本（带缓存）。文件不存在/读失败 ⇒ `None`。
pub fn read_text(path: &Path) -> Option<Arc<str>> {
    load(path).map(|e| e.0)
}

/// 文本 + 行索引一起给（跨文件 range 计算的快路径）。
pub fn read_text_and_index(path: &Path) -> Option<(Arc<str>, Arc<crate::text::LineIndex>)> {
    load(path)
}

fn load(path: &Path) -> Option<(Arc<str>, Arc<crate::text::LineIndex>)> {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    {
        let map = cache().lock().ok()?;
        if let Some(e) = map.get(path) {
            if e.mtime == mtime {
                return Some((e.text.clone(), e.lines.clone()));
            }
        }
    }
    let bytes = std::fs::read(path).ok()?;
    let text: Arc<str> = Arc::from(erbcc_lang::logical::decode_bytes(&bytes));
    let lines: Arc<crate::text::LineIndex> = Arc::new(crate::text::LineIndex::new(&text));
    if let Ok(mut map) = cache().lock() {
        map.insert(
            path.to_path_buf(),
            Entry { mtime, text: text.clone(), lines: lines.clone(), stamp: next_stamp() },
        );
        let mut total: usize = map.values().map(entry_bytes).sum();
        if total > BUDGET_BYTES {
            // 近似 LRU：按 stamp 排序，丢掉最旧的一半（不做精确 LRU，跨文件跳转是低频路径）。
            let mut keys: Vec<(u64, PathBuf)> = map.iter().map(|(k, v)| (v.stamp, k.clone())).collect();
            keys.sort_unstable();
            for (_, k) in keys.into_iter().take(map.len() / 2) {
                if let Some(old) = map.remove(&k) {
                    total = total.saturating_sub(entry_bytes(&old));
                }
                if total <= BUDGET_BYTES / 2 {
                    break;
                }
            }
        }
    }
    Some((text, lines))
}

/// 清空缓存（配置/工作区切换时调用）。
pub fn clear() {
    if let Ok(mut map) = cache().lock() {
        map.clear();
    }
}

/// 当前缓存条数（测试用）。
pub fn len() -> usize {
    cache().lock().map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_and_invalidates_by_mtime() {
        let dir = std::env::temp_dir().join(format!("emuera-lsp-filecache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.erb");
        std::fs::write(&f, b"PRINT 1\n").unwrap();

        let t1 = read_text(&f).expect("读得到");
        assert_eq!(&*t1, "PRINT 1\n");
        let t2 = read_text(&f).expect("第二次");
        assert!(Arc::ptr_eq(&t1, &t2), "同 mtime 应命中缓存");

        // 改内容（mtime 变）后必须拿到新内容
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&f, b"PRINT 2\n").unwrap();
        let t3 = read_text(&f).expect("第三次");
        assert_eq!(&*t3, "PRINT 2\n", "内容变了要失效");

        assert!(read_text(&dir.join("nope.erb")).is_none());
        clear();
        assert_eq!(len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
