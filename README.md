# emuera-lsp

[![crates.io](https://img.shields.io/crates/v/emuera-lsp.svg)](https://crates.io/crates/emuera-lsp)
[![docs.rs](https://docs.rs/emuera-lsp/badge.svg)](https://docs.rs/emuera-lsp)

Emuera ERB 的语言服务器。

诊断判据取自 Emuera 编译器本身（语句解析器 + 逻辑行读取器），不是「看起来像不像 ERB」的启发式。
在 4517 个真实语料文件上等距抽样 400 个，逐行词法会给 356 个文件报 25810 条错；本实现报 **0** 条。

```text
协议   LSP over stdio · 位置口径 UTF-16 · 增量同步 · 诊断支持 push 与 pull
实现   Rust workspace：emuera-lsp（服务端）+ crates/erbcc-lang（语言前端）
构建   cargo install emuera-lsp --version 0.2.0，或 git clone && cargo build --release
```

## 功能

- **诊断**：`{}` 连续块与 `[IF]/[SKIPSTART]` 预处理、BOM 与 Shift-JIS、FORM 串未闭合、同文件重复 `@` 定义；
  支持 push 与 pull，pull 的 `resultId` 含内容指纹与两代际（未变只回 `unchanged`），并支持工作区级
  `workspace/diagnostic`（已修好/删除的已关闭文件会明确回空 full 报告清掉客户端旧诊断）
- **补全**：语句位、表达式位、`#` 指令、`@` 函数、`FAMILY:` 关键字（CSV/ERD 表）
- **导航**：跨文件定义跳转、引用、重命名、文档符号、工作区符号、调用层级（谁在调我 / 我调了谁）
- **悬停与签名帮助**：内建函数返回型与参数个数、用户函数原型形参、CSV 关键字下标
- **变量**：`#DIM` / `#DIMS` / `#DIMF` 与修饰符（`CONST` / `SAVEDATA` / `GLOBAL` / `CHARADATA` / `REF` / `DYNAMIC` / `STATIC`）
  在补全与悬停里带结构化视图；作用域按装载器口径（`.ERH` 首个 `@` 之前 = 全局）
- **语义高亮**：指令 / 内建 / 用户函数 / 变量族 / CSV 与 ERD 关键字 / 局部与全局变量 / 宏 / 字符串 / 数字 / 注释；
  支持全文、按区间（大文件滚动只传可见区）与 delta
- **其它**：折叠、选择范围、文档高亮、快速修复（缺函数/标签存根、拼错改到相近定义）、索引进度、code lens

## 安装

从 crates.io 安装（已发布 `0.2.0`）：

```bash
cargo install emuera-lsp --version 0.2.0
# 产物：~/.cargo/bin/emuera-lsp（Windows 为 %USERPROFILE%\.cargo\bin\emuera-lsp.exe）
```

从源码构建：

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

排障：`EMUERA_LSP_LOG=<文件>` 会把**消息级** trace 追加到该文件（收到的每条 req/note、
索引就绪、诊断冲发的每条文档）。它默认关闭，开启后无热路径开销；报 bug 时带上这个文件比贴
编辑器日志有用得多。

## 位置与缓存的不变量

四条硬约定，改任何一层都要守住（单测/语料闸各钉一条）：

1. **位置只有一个坐标系，块边界只有一个来源**。编译器给的是「逻辑行内容内的 offset」，它既不是
   物理列、也不是物理行（行首空白会被剥掉；`{}` 连续块还会把多行拼成一条）。分析期一次性折成
   **(物理行, UTF-16 列)**，之后的诊断/符号/调用点/跳转/改名全都只搬折好的坐标。
   块的首末行**只取上游读取器的 `LogicalLine.phys_span`**：内容行 = `(span.0, span.1)` 开区间，
   拼接式与读取器自己的 `sb` + `skip_ws_fast` 逐字对齐 —— 不再「向前扫找 `{` 再后缀校验」。
   `FileAnalysis::unmapped_lines` 是这条折算的「降级计数」，语料闸断言它为 0。
2. **一个文件的位置只有一个来源**：当前文档 = 缓冲区，其它文件 = 索引（该文件最近一次分析）。
   索引在 didOpen / didSave / 每次去抖诊断后都从缓冲区刷新；didClose 不保存时切回磁盘内容。
   因此不会出现「索引行号 + 缓冲区文本」混算 —— 那会让未保存编辑后的改名写坏文件。
3. **索引键唯一**：所有 map 键都是归一 URI（Windows 盘符小写、`%3A` ↔ `:`）。回包用客户端拼写。
   语义高亮缓存的清理/命中同样按归一键；`%70` 之类的客户端拼写与 canon 必须共享一条记录。
4. **缓存键看内容，不看规模**：分析缓存与语义高亮的键是 `文档版本 × 内容指纹 × 索引方法表代际
   × 项目上下文代际`。已关闭文件版本恒为 0，重新打开也可能复用版本号，所以内容指纹必带；
   pull 诊断的 `resultId` 同样含内容指纹。改名（集合变了、个数没变）或改 `*.erd`（关键字表）
   会推进代际；改 `_Rename.csv` / `*.erh` / `*.csv` / `*.erd` / `emuera.config` 会重载
   `LangHost` 并全量重建 —— 都不需要重启进程。`.erd` 只进关键字表，绝不作为 ERB 源文件进符号索引。

## 性能

在本机 release 构建、4,517 个 ERB 的真实项目上（游戏根下另有 570 份 readme/教程/历史补丁副本，
**不进索引** —— Emuera 装载器只读 `ERB/`）：

| 项目 | 读数 |
|---|---|
| 项目上下文装载（宏表、改名表、关键字表） | 120–448 ms，一次性 |
| 全项目符号索引 | 2.2–5.0 s，后台线程，期间编辑器可用 |
| 单文件变更（watched files 增量） | 只重扫该文件；改 `*.erh` / `*.csv` 才全量重建（约 3.3 s） |
| 单文件分析 | 472 行约 0.2 ms；52,709 行 / 2.3 MB 约 41–80 ms |
| 补全 / 悬停 | 4 ms（698 项） / 微秒级 |
| 语义高亮 | 52k 行全文 130–190 ms（缓存后 60–120 ms）；可见区 100 行 1–3 ms |
| 语义高亮增量（改一行后） | 1 条 edit、传 3 个 token（整篇是 128,222 个；2.29 MB 语料实测），算量约 390 ms |
| code lens（126 个函数） | 约 10 ms（引用走倒排表；旧实现 1.48 s） |
| 常驻内存 | 约 300 MB |

## 开发

```bash
cargo test -p emuera-lsp                                        # 单测 + 线协议
cargo test -p erbcc-lang -- --skip erbcc_version_reads_from_core_vm_source
ERATW_GAMEDIR=<游戏根> cargo test -p emuera-lsp --test corpus   # 真语料双闸：0 诊断 + 位置模型不降级
python tests/audit.py target/release/emuera-lsp <游戏根>         # 真语料 37 项操作审计

本机当前读数（4,517 文件语料）：`cargo test` = **107 lib + 27 wire + 2 corpus + 2 dim_parity**，
`audit.py` = **37/37**。

# 声明面与上游对拍（把编译期真口径当 oracle，而不是自己写测试自证）
<上游>/tools/erbcc-rs/target/release/dim-dump <游戏根>/ERB --out target/dims.tsv
ERATW_GAMEDIR=<游戏根> ERATW_DIM_DUMP_TSV=target/dims.tsv cargo test --test dim_parity
```

### 发布 crate

当前已发布：`erbcc-lang 0.1.0`（<https://crates.io/crates/erbcc-lang>）与
`emuera-lsp 0.2.0`（<https://crates.io/crates/emuera-lsp>）；docs.rs 构建均已通过。

两个包按依赖顺序发：`erbcc-lang` 先，`emuera-lsp` 后。根 `Cargo.toml` 对语言前端的依赖同时写
`path` 与 `version`（仓库内编译走 path，打包上传时 Cargo 会换成 crates.io 上的版本），两处版本必须一致；
只写 `path` 时 `cargo publish` 会在解析依赖阶段失败。升级版本时同步修改
`crates/erbcc-lang/Cargo.toml` 的 `version`、根 `Cargo.toml` 的 `version` 以及这个依赖的 `version`。

```bash
cargo login                 # 写入本机 credentials；CI 环境改用 CARGO_REGISTRY_TOKEN
cargo publish -p erbcc-lang
# 等 crates.io 索引能查到刚上传的 erbcc-lang 版本后再发主包（新版本有短暂传播延迟）
cargo publish -p emuera-lsp

# 未上传前做本地打包预检（erbcc-lang 还没上架时用 patch 让主包也能完成 package 验证）
cargo package -p erbcc-lang
cargo package -p emuera-lsp --config 'patch.crates-io.erbcc-lang.path="crates/erbcc-lang"'
```

`crates/erbcc-lang` 是从 `eratw-android-port` 的 `tools/erbcc-rs` 逐字节抽取的语言前端，不要手改：

```bash
python crates/erbcc-lang/sync.py --upstream <上游仓>/tools/erbcc-rs          # 重新抽取
python crates/erbcc-lang/sync.py --upstream <上游仓>/tools/erbcc-rs --check  # 只报漂移
```

## 许可证

MIT。语言前端来自 `eratw-android-port` 的 `tools/erbcc-rs`（同许可）；语义改进请提到上游再同步。
