# emuera-lsp

Emuera ERB 的语言服务器：**诊断判据直接来自编译器**（`erbcc-rs` 的语句解析器），不是「像不像 ERB」
的启发式。补全、悬停、跳转、引用、重命名、文档/工作区符号、语义高亮、折叠、签名帮助、
选择范围、快速修复全部可用。

```text
协议：LSP over stdio · 位置口径 UTF-16 · 增量同步
实现：Rust（workspace：emuera-lsp + crates/erbcc-lang）
构建：clone 即可 cargo build（无需其它仓库、无需网络）
```

为什么值得换：上一版（逐行词法）在真实语料上把**每一条赋值语句**都标红（400 文件抽样 25,810 条误报）；
本版同一批文件 **0 条**。判据换成了编译器的，编辑器里红的就是编译器真会拒的。

---

## 安装

**从源码（推荐）**

```bash
git clone https://github.com/Poboking/emuera-lsp
cd emuera-lsp
cargo build --release        # 产物：target/release/emuera-lsp
# 可选：装进 PATH
cargo install --path .
```

外网依赖首次拉取需要代理时：

```bash
http_proxy=http://127.0.0.1:7890 https_proxy=http://127.0.0.1:7890 cargo build --release
```

Windows 上产物是 `emuera-lsp.exe`，放哪都行，只要编辑器能指到它。

---

## 编辑器接入

### VS Code（本仓带扩展）

```bash
cd vscode-extension
npm install && npm run compile
npx @vscode/vsce package --no-dependencies
code --install-extension emuera-erb-0.1.0.vsix
```

扩展已在本机 VS Code 1.150 上装过、跑过（激活 → 拉起服务端 → 连上）。两个前置条件：
**信任工作区**（Restricted Mode 下第三方扩展不会运行）、**先设编码**。

**.ERB 多是 Shift-JIS，先设编码再打开项目**（否则乱码，诊断会全错）：

```jsonc
// .vscode/settings.json
{ "files.encoding": "shiftjis", "files.autoGuessEncoding": true }
```

设置项：`emueraLsp.serverPath`（默认 `emuera-lsp`，从 PATH 找）、`emueraLsp.debounceMs`（默认 120）。

### Neovim

```lua
vim.filetype.add({ extension = { erb = "erb", ERB = "erb", erh = "erb", ERH = "erb" } })
vim.lsp.config("emuera_lsp", {
  cmd = { "/path/to/emuera-lsp" },
  filetypes = { "erb" },
  root_markers = { "emuera.config", "CSV", "ERB" },
  init_options = { debounceMs = 120 },
})
vim.lsp.enable("emuera_lsp")
```

### Zed

用本仓的 `zed-extension/`：`zed: install dev extension` → 选该目录。细节见
[`zed-extension/README.md`](zed-extension/README.md)。

### 其它客户端

任何标准 LSP 客户端即可：命令指向 `emuera-lsp`，`languageId` 用 `erb`，文件后缀
`.erb/.ERB/.erh/.ERH`。服务端自己找项目根（向上找含 `ERB/` 或 `CSV/` + `emuera.config` 的目录）。

---

## 能力

| 能力 | 说明 |
|---|---|
| 诊断 | 编译器同源：逻辑行读取器（`{}` 连续块、`[IF]/[SKIPSTART]`、BOM/CP932）+ 语句解析 + FORM 串校验 + 同文件重复标签告警 |
| 补全 | 语句位 / 表达式位 / `#` 指令 / `@` 函数 / `FAMILY:` 关键字五档，服务端按前缀过滤 |
| 悬停 / 签名帮助 | 内建函数返回型与元数、用户函数原型形参、CSV/ERD 关键字下标 |
| 导航 | 跨文件定义跳转、引用、重命名、文档符号、工作区符号（13 万条定义）、**调用层级**（谁在调我 / 我调了谁） |
| 语义高亮 | 指令 / 内建 / 用户函数 / 变量族 / CSV 与 ERD 关键字 / 局部与全局变量 / 宏 / 字符串 / 数字 / 注释；支持全文与按区间（大文件滚动只传可见区） |
| 其它 | 折叠、选择范围、快速修复（缺函数/标签生成存根、拼错改到相近定义）、文档高亮、引索进度条、code lens（引用计数，VS Code） |

诊断走 **push + pull 两条路**：支持 `textDocument/diagnostic` 的客户端（VS Code）按需拉取，
老客户端继续收 `publishDiagnostics`。未实现的可选请求一律回 `null`，不会在客户端刷错误。

---

## 常见问题

**打开文件没反应 / 全乱码？** 九成是编码。`.ERB` 多为 Shift-JIS，先按上面设 `files.encoding`。

**没有补全、跳转只在本文件内？** 说明没识别到项目根。确认打开的目录里含 `ERB/` 或
`CSV/` + `emuera.config`；识别成功时日志会打印项目路径、宏表条数、改名表条数与关键字条数。

**启动要多久？** 项目上下文（config + ERH 宏表 + 改名表 + 关键字表）约 120 ms；
全项目符号索引在后台线程跑，实测 5,089 文件 / 2 秒级，期间编辑器照常可用。

**诊断会不会太吵？** 不会：判据等于编译器。若某条诊断确实不该出现，那是我们要修的真 bug
（见 [`docs/diagnostics.md`](docs/diagnostics.md) 的误报对照实验）。

---

## 命令行自检

```bash
emuera-lsp --version        # 版本
emuera-lsp --help           # 用法（VS Code / Neovim / Zed 接入提示）
emuera-lsp --doctor [根]    # 项目上下文自检：根目录 / 源文件数 / 装载耗时 / 宏表 / 改名表 / 关键字
```

`--doctor` 是排障第一条命令：它把「有没有识别到项目根、宏表与改名表装了多少、关键字符号表多大」
一次打全。**这些参数不会进协议循环**（早前 `--version` 会被当成无参数直接跑 LSP，终端里表现为挂住）。

---

## 开发

```bash
cargo test -p emuera-lsp --lib            # 判据层单测
cargo test -p emuera-lsp --test wire      # 线协议（真进程 + 真帧）
ERATW_GAMEDIR=<游戏根> cargo test -p emuera-lsp --test corpus -- --nocapture   # 语料零诊断闸
cargo test -p erbcc-lang -- --skip erbcc_version_reads_from_core_vm_source      # 语言前端
```

- 端到端审计（真项目 + 真语料的 31 项操作检查）：`python tests/audit.py target/release/emuera-lsp <游戏根>`
- 架构与模块分工：[`docs/architecture.md`](docs/architecture.md)
- 性能读数与基准方法：[`docs/performance.md`](docs/performance.md)
- 诊断判据、误报实验与已知边界：[`docs/diagnostics.md`](docs/diagnostics.md)
- 语言前端的抽取/同步（`crates/erbcc-lang`）：[`docs/development.md`](docs/development.md)

许可 MIT。语言前端来自 `eratw-android-port` 的 `tools/erbcc-rs`；改进语义请提到上游再用
`crates/erbcc-lang/sync.py` 同步。
