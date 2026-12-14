# emuera-lsp

Emuera ERB 的语言服务器。

诊断判据取自 Emuera 编译器本身（语句解析器 + 逻辑行读取器），不是「看起来像不像 ERB」的启发式。
在 4517 个真实语料文件上等距抽样 400 个，逐行词法会给 356 个文件报 25810 条错；本实现报 **0** 条。

```text
协议   LSP over stdio · 位置口径 UTF-16 · 增量同步 · 诊断支持 push 与 pull
实现   Rust workspace：emuera-lsp（服务端）+ crates/erbcc-lang（语言前端）
构建   git clone && cargo build --release —— 不需要其它仓库，不需要网络
```

## 功能

- **诊断**：`{}` 连续块与 `[IF]/[SKIPSTART]` 预处理、BOM 与 Shift-JIS、FORM 串未闭合、同文件重复 `@` 定义
- **补全**：语句位、表达式位、`#` 指令、`@` 函数、`FAMILY:` 关键字（CSV/ERD 表）
- **导航**：跨文件定义跳转、引用、重命名、文档符号、工作区符号、调用层级（谁在调我 / 我调了谁）
- **悬停与签名帮助**：内建函数返回型与参数个数、用户函数原型形参、CSV 关键字下标
- **语义高亮**：指令 / 内建 / 用户函数 / 变量族 / CSV 与 ERD 关键字 / 局部与全局变量 / 宏 / 字符串 / 数字 / 注释；
  支持全文、按区间（大文件滚动只传可见区）与 delta
- **其它**：折叠、选择范围、文档高亮、快速修复（缺函数/标签存根、拼错改到相近定义）、索引进度、code lens

## 安装

```bash
git clone https://github.com/Poboking/emuera-lsp
cd emuera-lsp
cargo build --release          # 产物 target/release/emuera-lsp[.exe]
cargo install --path .         # 可选：装进 PATH
```

## 编辑器

### VS Code

```bash
cd vscode-extension
npm install && npm run compile
npx @vscode/vsce package
code --install-extension emuera-erb-0.1.0.vsix
```

打开项目前请确认两件事：

1. **信任工作区** —— Restricted Mode 下 VS Code 不运行第三方扩展，表现是「装了但没反应」。
2. **文件编码** —— eraTW 语料是 Shift-JIS，按 UTF-8 打开会乱码，语言服务收到乱码文本后诊断全错：

```jsonc
// .vscode/settings.json
{ "files.encoding": "shiftjis", "files.autoGuessEncoding": true }
```

| 设置 | 默认 | 说明 |
|---|---|---|
| `emueraLsp.serverPath` | `emuera-lsp` | 二进制路径，默认从 PATH 查找 |
| `emueraLsp.debounceMs` | `120` | 停止输入后多久跑诊断 |
| `emueraLsp.trace.server` | `off` | LSP 报文跟踪 |

### Zed

`zed-extension/` 是最小外壳（wasm cdylib，`zed_extension_api = "0.2"`，可 `cargo build --target wasm32-wasip2 --release`）。
`zed: install dev extension` → 选该目录。Zed 要求 LSP 由扩展注册，二进制从 PATH 解析。

### Neovim

```lua
vim.filetype.add({ extension = { erb = "erb", ERB = "erb", erh = "erb", ERH = "erb" } })
vim.lsp.config("emuera_lsp", {
  cmd = { "/path/to/emuera-lsp" }, filetypes = { "erb" },
  root_markers = { "emuera.config", "CSV", "ERB" }, init_options = { debounceMs = 120 },
})
vim.lsp.enable("emuera_lsp")
```

其它客户端同理：命令指向 `emuera-lsp`，后缀 `.erb/.ERB/.erh/.ERH/.erd`。服务端自己向上找项目根
（含 `ERB/`，或 `CSV/` + `emuera.config` 的目录）。

## 命令行

```bash
emuera-lsp --version
emuera-lsp --help
emuera-lsp --doctor [根]     # 项目根 / 源文件数 / 装载耗时 / 宏表 / 改名表 / 关键字
```

这些参数不会进入协议循环。正常使用由编辑器拉起，手动运行会等待 stdin。

## 性能

在本机 release 构建、5,089 个文件的真实项目上：

| 项目 | 读数 |
|---|---|
| 项目上下文装载（宏表、改名表、关键字表） | 120–448 ms，一次性 |
| 全项目符号索引 | 2.2–5.0 s，后台线程，期间编辑器可用 |
| 单文件分析 | 472 行约 0.2 ms；52,709 行 / 2.3 MB 约 41 ms |
| 补全 / 悬停 | 4 ms（698 项） / 微秒级 |
| 语义高亮 | 52k 行全文 130–190 ms（缓存后 60–120 ms）；可见区 100 行 1–3 ms |
| 常驻内存 | 约 300 MB |

## 开发

```bash
cargo test -p emuera-lsp                                        # 单测 + 线协议
cargo test -p erbcc-lang -- --skip erbcc_version_reads_from_core_vm_source
ERATW_GAMEDIR=<游戏根> cargo test -p emuera-lsp --test corpus   # 真语料零诊断闸
python tests/audit.py target/release/emuera-lsp <游戏根>         # 真语料 31 项操作审计
```

`crates/erbcc-lang` 是从 `eratw-android-port` 的 `tools/erbcc-rs` 逐字节抽取的语言前端，不要手改：

```bash
python crates/erbcc-lang/sync.py --upstream <上游仓>/tools/erbcc-rs          # 重新抽取
python crates/erbcc-lang/sync.py --upstream <上游仓>/tools/erbcc-rs --check  # 只报漂移
```

## 许可证

MIT。语言前端来自 `eratw-android-port` 的 `tools/erbcc-rs`（同许可）；语义改进请提到上游再同步。
