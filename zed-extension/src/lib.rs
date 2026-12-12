//! Zed 扩展外壳 —— 只做一件事：把 `emuera-lsp` 二进制挂到 ERB 语言上。
//!
//! Zed 的 LSP 必须由扩展注册（不能像 Neovim 那样直接在设置里指一个命令），所以这里是一个
//! 最小外壳：语言声明在 `languages/erb/config.toml`，二进制路径在下面这个 `Command` 里。
//!
//! 为什么不在扩展里下载二进制：`emuera-lsp` 的语义判据与 eraTW 语料版本绑定（`_Rename.csv`、
//! ERH 宏表、CSV 关键字表都是项目侧的），把某个构建产物塞进扩展只会制造「版本对不上」的
//! 静默错判。这里要求二进制在 `PATH` 上（`cargo install --path .` 或直接放进 PATH），
//! 找不到就明确报错 —— 失败要看得见。

use zed_extension_api as zed;

struct EmueraErbExtension;

impl zed::Extension for EmueraErbExtension {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        _language_server_id: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> zed::Result<zed::Command> {
        // 先看工作区（`which` 会搜 PATH 与 worktree 的 shell 环境），再退到约定名。
        let command = worktree
            .which("emuera-lsp")
            .ok_or_else(|| {
                "未在 PATH 上找到 `emuera-lsp`：请先 `cargo install --path .`，\
                 或把 target/release/emuera-lsp 放进 PATH"
                    .to_string()
            })?;

        Ok(zed::Command {
            command,
            args: Vec::new(),
            // 语言服务自己找项目根（`ERB/` 或 `CSV/` + `emuera.config`），不需要额外环境变量。
            env: Default::default(),
        })
    }
}

zed::register_extension!(EmueraErbExtension);
