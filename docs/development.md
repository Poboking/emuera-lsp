# 开发：测试矩阵、语言前端的抽取与同步

## 测试矩阵

```bash
cargo test -p emuera-lsp --lib            # 判据层单测（位置换算 / 词表 / 分析 / 能力 / 索引）
cargo test -p emuera-lsp --test wire      # 线协议：起真进程，手写 Content-Length 帧
cargo test -p erbcc-lang -- --skip erbcc_version_reads_from_core_vm_source
ERATW_GAMEDIR=<游戏根> cargo test -p emuera-lsp --test corpus -- --nocapture
```

| 套件 | 覆盖什么 | 环境依赖 |
|---|---|---|
| lib 单测 | UTF-16 换算、词表前缀二分、诊断判据（含 FORM/重复标签）、能力纯函数、索引、缓存 | 无 |
| wire | 初始化能力表、didOpen 诊断、增量编辑后刷新、pull 诊断、悬停/语义/文档符号、未知方法回 null | 无 |
| corpus | 语料抽样 300 文件**零诊断**（真值闸） | `ERATW_GAMEDIR` |
| erbcc-lang | 语言前端的上游自测（51 条） | 无 |

`erbcc_version_reads_from_core_vm_source` 断言的是**上游仓目录布局**（要找 `core-vm` 标记文件），
抽取后不适用，因此显式 `--skip` 并在 CI 里留痕，而不是删测试。

## 语言前端（`crates/erbcc-lang`）怎么来的

它不是一个静态副本，而是**可机检的抽取产物**：

```bash
python crates/erbcc-lang/sync.py --upstream <...>/tools/erbcc-rs          # 重新抽取 + 写 upstream.lock
python crates/erbcc-lang/sync.py --upstream <...>/tools/erbcc-rs --check  # 只报漂移（exit 1）
```

- 抽取的是**依赖闭包**：`{lexer, logical, stmt, config, keywords, tables, scan, types, java_unicode_upper}`
  = 5,457 行 + 4 份词表 TSV。`sync.py` 会扫 `crate::X` 引用，发现闭包外模块立即报错退出 ——
  上游新增耦合时这里是第一道红线。
- `upstream.lock` 记录上游 git rev 与逐文件 sha256。
- 只有两个非上游文件：
  - `corpus_cache.rs`：IO shim（上游那份依赖整套构建编排 `pipeline`，对语言前端是纯负担；
    shim 保持「命中走快路径 / 未命中走全量 walk」的控制流语义，只是不缓存）；
  - `embedded.rs`：把词表编译期嵌进二进制（上游生产路径由 CLI 传路径，语言服务没有 CLI）。
- 上游改了前端之后的标准动作：`sync.py` → `cargo test -p erbcc-lang` → `cargo test -p emuera-lsp`
  → 语料闸（若手上有语料）→ 提交。**不要**手改 `crates/erbcc-lang/src/*.rs`（会破坏 sha 校验）。

## 端到端审计（`tests/audit.py`）

`tests/wire.rs` 用合成小文件钉协议**形状**；`tests/audit.py` 反过来：用真项目真语料跑 31 项
**组合操作**，找「形状对但内容胡来」的问题 —— 列算错、跳到错位置、rename 改错范围、
legend 对不上、无项目根时崩。

```bash
python tests/audit.py target/release/emuera-lsp <游戏根>
```

它抓到过两个真 bug（都已修，见 `docs/roadmap.md` 的「已修复」小节）：

1. **code lens 在多字节字符上 panic**：定义/调用点的偏移量是在「逻辑行内容」上算的，而
   `{}` 连续块会把多行拼成一条逻辑行，偏移量因此可能落在物理首行之外、甚至落在某个多字节
   字符中间 —— `&line[..byte]` 直接 panic。修法：`text::clamp_boundary` 把所有偏移量夹到字符
   边界，`range_in_line` 保证 range 非反序，并加回归单测（`out_of_boundary_offsets_never_panic`）。
2. **`--version` 挂住**：早前所有参数都被忽略直接进协议循环；现在 `--version/--help/--doctor`
   打完就退出，未知参数退出码 2（`wire.rs::cli_self_checks_do_not_hang` 钉住）。

写这类测试的一个坑：**URI 必须百分号编码**。VS Code 发的是编码形式，服务端回的也是编码形式；
测试里手搓 `file:///C:/含中文/...` 不带编码，按 URI 匹配的等待就永远等不到 —— 表现是「测试挂起」
而不是断言失败。

## CI

`.github/workflows/ci.yml`：语言前端自测 → 服务单测 + 线协议 → release 构建 → 上传二进制。
语料闸在 CI 上自动跳过（没有游戏数据），要跑就在本机带 `ERATW_GAMEDIR`。

## 编辑器扩展

- `vscode-extension/`：薄客户端（`vscode-languageclient`）+ 词法级 TextMate 语法；含 Shift-JIS 编码说明。
- `zed-extension/`：wasm 外壳，只做「把二进制挂到 ERB 语言上」；未在真机 Zed 验证 ABI。
