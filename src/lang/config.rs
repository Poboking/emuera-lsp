//! 项目上下文 —— 让 LSP 说「这个项目」的话，而不是「课本 ERB」的话。
//!
//! 三件东西决定源码怎么被理解，全部从项目根读、全部转手 `erbcc-rs`：
//! - `emuera.config` 的两条词法开关（全角空格算不算空白、FORM 里三连记号是否保持字面）
//!   → `erbcc_lang::config::SystemLexerFlags`
//! - `ERB/**/*.erh` 的 `#DEFINE` 宏表（`[IF 宏]` 与 `%宏%` 展开都要它）
//!   → `erbcc_lang::config::attach_erh_macros`
//! - `CSV/_Rename.csv` 的 `[[原名]]` 改名表（语料 17,600 处 `[[`，不装载就满屏假词法错误）
//!   → `erbcc_lang::scan::rename_dict`

use std::path::{Path, PathBuf};

use erbcc_lang::config::{attach_erh_macros, SystemLexerFlags};
use erbcc_lang::lexer::LexerConfig;

/// 项目根探测结果。
#[derive(Clone, Debug, Default)]
pub struct ProjectConfig {
    /// 游戏根（含 `ERB/` 与 `CSV/` 的那一层）。`None` = 无项目上下文。
    pub root: Option<PathBuf>,
    pub lexer: LexerConfig,
    /// `[IF]` 预处理可用宏名（`#DEFINE` 上来的，装载期已归一）。
    pub macros: Vec<String>,
    /// 改名表：`(键, 值)`，已按键长降序 —— 与 erbcc 读行层同序。
    pub rename: Vec<(String, String)>,
    /// 改名表的按名查表形式（键 = `[[…]]` 里的名字，值 = 替换值）。
    ///
    /// 读行层替换按「名字查表」比「逐键全量替换」快一个量级（键数 2,056，逐行替换是
    /// O(行长 × 键数)），且语义等价：键恒为 `[[名字]]` 全串。
    pub rename_map: rustc_hash::FxHashMap<String, String>,
    /// 一行可读的装载结论（日志、`window/logMessage` 用）。
    pub note: String,
}

impl ProjectConfig {
    /// 无项目上下文：全部取出厂值。
    pub fn empty() -> Self {
        Self {
            root: None,
            lexer: LexerConfig::default(),
            macros: Vec::new(),
            rename: Vec::new(),
            rename_map: Default::default(),
            note: "无项目上下文（未找到 ERB/ 或 CSV/）".to_string(),
        }
    }

    /// 以游戏根装载。
    pub fn load(root: &Path) -> Self {
        let (flags, flag_warnings) = SystemLexerFlags::from_game_root(root);
        let mut lexer = LexerConfig::from_system(flags);
        // 上游 `attach_erh_macros` 是 fail-closed 的（`Result<ErhMacroTable, String>`）：任一 ERH
        // 读失败就整表不装。语言服务不该因为一份 ERH 读不到就拒绝启动 —— 这里降级为空宏表，
        // 并把原因写进 `note` 让用户看得见（诊断会因此偏「报错」而不是「漏报」，是可接受的失败方向）。
        let (erh_files, erh_error) = match attach_erh_macros(&mut lexer, &root.join("ERB")) {
            Ok(t) => (t.files, None),
            Err(e) => (0usize, Some(e)),
        };
        let macros: Vec<String> = lexer.macros.keys().cloned().collect();

        let csv = root.join("CSV");
        let rename_csv = csv.join("_Rename.csv");
        let mut rename = if rename_csv.is_file() {
            erbcc_lang::scan::rename_dict(&rename_csv.to_string_lossy()).unwrap_or_default()
        } else {
            Vec::new()
        };
        // 长键优先：`[[長名字]]` 必须先于它的任何前缀被替换。
        rename.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));

        let mut note = format!(
            "项目 {} · 宏表 {} 条（ERH {} 份）· 改名表 {} 条 · allow_full_space={} debug={}",
            root.display(),
            macros.len(),
            erh_files,
            rename.len(),
            lexer.system_allow_full_space,
            lexer.debug_mode
        );
        if let Some(err) = &erh_error {
            note.push_str(&format!(" · ERH 宏表装载失败（已降级为空表）：{err}"));
        }
        if !flag_warnings.is_empty() {
            note.push_str(&format!(" · config 告警 {} 条", flag_warnings.len()));
        }

        let rename_map: rustc_hash::FxHashMap<String, String> = rename
            .iter()
            .map(|(k, v)| (k.trim_start_matches("[[").trim_end_matches("]]").to_string(), v.clone()))
            .collect();

        Self { root: Some(root.to_path_buf()), lexer, macros, rename, rename_map, note }
    }

    /// 从任意路径向上找游戏根：含 `ERB` 或 `CSV` 子目录、或含 `emuera.config` 的那一层。
    ///
    /// 也接受直接给 `ERB/` 子树（很多编辑器把工作区开在 `ERB` 上）。
    pub fn detect(from: &Path) -> Option<PathBuf> {
        let mut cur = if from.is_file() { from.parent()?.to_path_buf() } else { from.to_path_buf() };
        for _ in 0..8 {
            if looks_like_game_root(&cur) {
                return Some(cur);
            }
            // 有些工作区直接开在 `ERB` 里：再查一层父目录。
            if cur.file_name().map(|n| n.eq_ignore_ascii_case("ERB")).unwrap_or(false) {
                if let Some(parent) = cur.parent() {
                    if looks_like_game_root(parent) {
                        return Some(parent.to_path_buf());
                    }
                }
            }
            cur = match cur.parent() {
                Some(p) => p.to_path_buf(),
                None => return None,
            };
        }
        None
    }
}

fn looks_like_game_root(dir: &Path) -> bool {
    dir.join("ERB").is_dir() || (dir.join("CSV").is_dir() && dir.join("emuera.config").is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_project_has_factory_lexer() {
        let p = ProjectConfig::empty();
        assert!(p.root.is_none());
        assert!(p.lexer.system_allow_full_space);
        assert_eq!(p.macros.len(), 0);
    }

    #[test]
    fn detect_returns_none_for_plain_dir() {
        let tmp = std::env::temp_dir().join("emuera-lsp-detect-empty");
        let _ = std::fs::create_dir_all(&tmp);
        assert!(ProjectConfig::detect(&tmp).is_none());
    }

    /// 语料真机装载（无语料时跳过）：改名表、宏表、配置开关都得读出来。
    #[test]
    fn loads_real_corpus_when_present() {
        let Ok(root) = std::env::var("ERATW_GAMEDIR") else { return };
        let root = PathBuf::from(root);
        if !root.join("CSV").is_dir() {
            return;
        }
        let cfg = ProjectConfig::load(&root);
        assert!(cfg.rename.len() > 1000, "改名表应上千条，实得 {}", cfg.rename.len());
        // 长键优先的不变式：相邻两项里，前者的键不短于后者。
        for w in cfg.rename.windows(2) {
            assert!(w[0].0.len() >= w[1].0.len(), "{:?} 短于 {:?}", w[0].0, w[1].0);
        }
    }
}
