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
