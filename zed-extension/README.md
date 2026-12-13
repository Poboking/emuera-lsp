# Zed 扩展（外壳）

Zed 要求语言服务由扩展注册，所以这里是一个最小外壳：**只负责把 `emuera-lsp` 二进制挂到 ERB 上**，
语言能力全在服务端。

```text
zed-extension/
  extension.toml                 扩展元数据（id = emuera-erb）
  languages/erb/config.toml      语言声明（后缀 .erb/.ERB/.erh/.ERH、行注释 `; `、括号对）
  src/lib.rs                     language_server_command → PATH 上的 emuera-lsp
  Cargo.toml                     wasm cdylib，`[workspace]` 空表 ⇒ 不属于本仓 workspace
```

## 安装（dev extension）

1. 先装服务端二进制：

   ```bash
   cargo install --path .            # 或 cargo build --release 后把 emuera-lsp 放进 PATH
   ```

2. Zed → `zed: install dev extension` → 选本目录（`zed-extension/`）。

3. 打开任意含 `ERB/` 或 `CSV/` + `emuera.config` 的项目根，`.ERB` 文件即获得诊断/补全/跳转。

## 状态

- 语言声明与命令挂接是标准写法；`zed_extension_api = "0.2"` 的 `Extension` trait 形状按该版本。
- **未在真机 Zed 上验证**：本仓的开发机没有 Zed。要发布到 Zed 扩展市场前，需要按
  [Zed 扩展文档](https://zed.dev/docs/extensions/languages) 走一遍 `zed: install dev extension`，
  确认 ABI 版本与 `register_extension!` 宏的形状；若 API 有变，改的是本目录三个文件，服务端不动。
- 高亮依赖 LSP 的 `textDocument/semanticTokens`。Zed 若不消费语义 token，退化成纯文本 +
  LSP 功能（诊断/补全/跳转照常）。
## 未在真机验证的 ABI 假设（本机无 Zed）

| 假设 | 依据 | 风险 |
|---|---|---|
| `zed_extension_api = "0.2"` 与当前 Zed 的 `language_server` 接口一致 | Zed 官方示例扩展现用 0.2 | 若 Zed 升级到 0.3/0.4，需改 Cargo.toml 与 `language_server_command` 签名 |
| `language_server_command` 返回 `Command { command, args, env }`，命令名靠 **PATH** 解析 | 官方 Rust 扩展（rust-analyzer）同写法 | 用户没把 `emuera-lsp` 放进 PATH 时启动失败；建议后续加配置项读 `settings` |
| 语言名 `erb` 与 `languages/erb/config.toml` 的 `name` 一致 | Zed 按目录名注册语言 | 不一致则 server 不会被挂到 .ERB 上 |
| wasm 目标为 `wasm32-wasip2`（由 `cargo build` 由 Zed 侧拉起） | Zed 扩展编译流程 | 本仓 CI 不构建 zed-extension（独立 workspace），只保证源码结构正确 |

要验证：在装有 Zed 的机器上 `zed: install dev extension` → 选 `zed-extension/` 目录 →
打开一个含 `ERB/` 的目录 → 看 `/lsp` 面板里 `emuera-lsp` 是否 attached。失败时先查
`emuera-lsp --version` 是否能在终端直接跑（PATH 问题占绝大多数）。