# 对标清单与路线（对照 rust-analyzer / gopls / clangd / Zed）

图例：`[x]` 已完成 · `[~]` 本轮已做 · `[ ]` 待做 · `[-]` 明确不做（附理由）

## A. 协议与生命周期

| 项 | 状态 | 说明 |
|---|---|---|
| `initialize` / capabilities / `initialized` | [x] | 17 项能力（含 pull 诊断、call hierarchy、语义区间） |
| 增量同步（`TextDocumentSyncKind::INCREMENTAL`） | [x] | 单行编辑走行索引平移快路径 |
| `didOpen/didChange/didClose/didSave` | [x] | 关闭清诊断、保存并入索引 |
| pull 诊断（`textDocument/diagnostic`） | [x] | 与 push 双轨 |
| `workspace/didChangeWatchedFiles` / `didChangeConfiguration` | [x] | 前者触发重建索引，后者改 debounce |
| 索引进度上报（`$/progress` + `workDoneProgress`） | [ ] | 现在只发 `window/logMessage` 文本；下轮改成标准进度条 |
| 请求取消（`$/cancelRequest`） | [ ] | 现在忽略；长请求（workspace/symbol、call hierarchy）应支持丢弃过期结果 |
| `shutdown` / `exit` | [x] | — |
| 位置编码协商 | [x] | 只声明 UTF-16（VS Code/Neovim/Zed 全支持） |

## B. 诊断

| 项 | 状态 | 说明 |
|---|---|---|
| 语句/词法（编译器 `StmtParser`） | [x] | 语料 400 文件 0 误报 |
| 结构性（`{}` 连续块、`[IF]/[SKIPSTART]`） | [x] | 逻辑行读取器权威 |
| FORM 串（未闭合 `{`/`%`） | [x] | 覆盖 83,911 条语句，0 误报 |
| 同文件重复 `@` 定义 | [x] | 只算启用行（24 处假重复全在 SKIPSTART） |
| 未定义调用 | [-] | 实测 62/10,933 命中，成因含悬挂 `#FUNCTION` 与真实死代码 ⇒ 误报面不可接受 |
| `relatedInformation`（把「首次定义」链到重复定义） | [ ] | 下轮：重复标签告警附 related info 可一键跳转 |
| `tags`（unnecessary/deprecated） | [-] | ERB 无「废弃」语义 |
| `codeDescription`（链到解释文档） | [ ] | 低成本：把 diagnostics.md 的锚点带上 |

## C. 补全

| 项 | 状态 | 说明 |
|---|---|---|
| 语句位/表达式位/`#`/`@`/`FAMILY:` 五档 | [x] | 服务端前缀过滤 + 前缀二分 |
| 空前缀不倾倒（上限 400 / 全局 200 / 关键字 500） | [x] | 52k 行文件 1,165 ms→164 ms |
| `completionItem/resolve`（延后 detail/documentation） | [ ] | 下轮：大候选集时减少首包体积 |
| Snippet（`IF … ENDIF` 之类模板） | [-] | 会与「只给编译器口径」的克制冲突，收益低 |
| `commitCharacters` | [ ] | 可选：`.`/`:` 之后自动接受 |

## D. 导航与符号

| 项 | 状态 | 说明 |
|---|---|---|
| 定义跳转（跨文件） | [x] | 含全局 `#DIM` |
| 引用 / 重命名（含 prepareRename） | [x] | 索引 + 当前文档兜底 |
| 文档符号 / 工作区符号 | [x] | 工作区符号上限 200（分页待做） |
| **调用层级（prepare/incoming/outgoing）** | [~] | 本轮新增；调用点改用编译器语句分类（原文本启发式误捞显示文本） |
| 文档高亮 / 选择范围 / 折叠 | [x] | — |
| 工作区符号分页（`partialResult` 流式） | [ ] | 下轮：12 万函数只回 200 条是妥协 |
| `typeDefinition` / `implementation` | [-] | ERB 无类型系统与接口实现 |

## E. 展示

| 项 | 状态 | 说明 |
|---|---|---|
| 悬停 / 签名帮助 | [x] | 内建元数、用户原型形参、CSV/ERD 关键字下标 |
| 语义高亮 full + range | [x] | 缓存 + 区间（大文件滚动 2 ms） |
| 语义高亮 delta | [~] | 本次：ull 带 esult_id，未改动时 delta 回空 dits（52k 行文件省掉整篇 10 MB 传输）；改动后回整篇（协议允许） |
| code lens（引用计数） | [ ] | 下轮：`editor.action.showReferences` 兼容 VS Code；其他客户端降级为无 lens |
| inlay hints（形参名） | [-] | ERB 实参普遍是位置值，形参名提示噪声大于收益 |
| document link（`#INCLUDE` 跳文件） | [ ] | 下轮：ERB 的 `#INCLUDE` 目前完全没被利用 |
| `workspaceSymbol/resolve` | [-] | 无额外信息可补 |

## F. 编辑

| 项 | 状态 | 说明 |
|---|---|---|
| 快速修复（缺函数/标签存根、拼错改到相近定义） | [x] | 编辑距离阈值 2 |
| 格式化 / 范围格式化 | [-] | ERB 无权威格式化口径，宁可不做也不猜 |
| `codeAction.kind` 细分（quickfix/refactor） | [ ] | 现在全标 quickfix，够用 |

## G. 性能与资源

| 项 | 状态 | 说明 |
|---|---|---|
| 按文件分析缓存（版本+项目代数+方法表） | [x] | 命中即 0 重算 |
| 语义高亮缓存 | [x] | 52k 行 189→119 ms |
| 跨文件 range 内容缓存（mtime，容量 96） | [x] | 查引用不再全量读盘 |
| 索引并行 + 用户方法表引用计数 | [x] | 5,089 文件 2.2–5.5 s（后台） |
| 按行增量诊断 | [ ] | 需重建预处理状态机；当前 41 ms/52k 行已够 |
| 内存足迹测量（RSS/索引占用） | [ ] | 下轮：`vmmap`/任务管理器读数写进 docs |

## H. 兼容性

| 项 | 状态 | 说明 |
|---|---|---|
| VS Code 扩展（languageclient + 语法 + 编码教程） | [x] | 含 Shift-JIS 提示 |
| Zed 扩展外壳 | [x] | 未在真机验证 ABI |
| Neovim / 通用客户端配置 | [x] | README §接入 |
| 未知请求回 `null`（不刷错误） | [x] | 客户端会主动问 inlayHint/codeLens 等 |
| VS Code 扩展真机验证（F5/打包） | [ ] | 本机无 VS Code；下轮补 `launch.json`/`products.json` |

## I. 工程

| 项 | 状态 | 说明 |
|---|---|---|
| CI（前端自测 + 单测/线协议 + release + 产物） | [x] | 8 步全绿 |
| 语料回归闸（零诊断） | [x] | 300 文件抽样 |
| 语言前端可发布（`cargo publish --dry-run`） | [x] | 按用户要求暂不发布 |
| 发布产物（GitHub Release） | [ ] | tag + 三平台二进制；等发版决定 |
| Issue/PR 模板 | [ ] | 低优先 |

## 已修复的真 bug（端到端审计抓到）

| 现象 | 根因 | 修法 | 回归 |
|---|---|---|---|
| code lens 在真语料文件上 panic：`end byte index 17 is not a char boundary; it is inside '写'` | 定义/调用点的偏移量算在「逻辑行内容」上，`{}` 连续块会把多行拼成一条逻辑行，偏移量因此可能超出物理首行、落在多字节字符中间；`&line[..byte]` 直接 panic | `text::clamp_boundary` 夹到字符边界 + `range_in_line` 保证非反序；`byte_to_utf16_col` 永不 panic | `text::tests::out_of_boundary_offsets_never_panic` |
| `emuera-lsp --version` 在终端里挂住 | 所有参数被忽略，直接进 LSP 协议循环等 stdin；而排障说明第一条就是让用户跑它 | `--version/--help/--doctor` 打完即退；未知参数打印用法并退出码 2 | `wire.rs::cli_self_checks_do_not_hang` |
| `cargo test` 里跨文件跳转偶发「等到超时」 | 测试手搓的 URI 没做百分号编码，与服务端回包的编码形式不等 | `tests/e2e_real.py::path_uri` 用 `urllib.parse.quote`；`tests/audit.py` 同口径 | 审计脚本本身 |

## VS Code 真机验证发现并修掉的问题（第四轮）

| 现象 | 根因 | 修法 |
|---|---|---|
| 打包安装后在真 VS Code 里「装了但什么也没发生」 | ① 扩展只按 `language: 'erb'` 过滤，而社区 `erabasic-emee` 把 `.erb` 注册成 `erabasic`；② 自定义 profile 下工作区未信任（Restricted Mode）会直接不运行第三方扩展 | 文档 `<documentSelector>` 改为**文件模式** `**/*.{erb,ERB,erh,ERH,erd,ERD}`（与语言 id 无关）+ `onStartupFinished` 激活 + 「工作区有 `ERB/` 或已开 ERB 文件」闸；README 写明工作区信任与编码两个前置条件 |
| `Pending response rejected since connection got disposed` | `ServerOptions` 的**对象**形式在本机 VS Code 1.150 上子进程没起来，且 stderr 被吞 | 改成**工厂函数**形式 spawn，把 spawn 错误与 stderr 写进 `%TEMP%\emuera-lsp-ext.log` |
| 语言服务起不来时无从排查 | 编辑器拉起进程，stderr 通常没人接 | 服务端支持 `EMUERA_LSP_LOG=<路径>` 追加启动/退出日志；扩展自动指向同一文件 |

验证记录：`npm install` → `tsc` 零错误；`vsce package` 产出 323 文件 / 474 KB；安装注册表与目录结构正确；
信任工作区启动后扩展激活 → 拉起子进程（日志有 `start pid=…`）→ `client started`。

## 三轮打磨后的剩余项

已完成（三轮）：调用层级、权威调用点抽取、索引进度条、语义 delta、code lens、
工作区符号流式分页、字节预算的文件缓存、pull 诊断、区间高亮、VS Code 扩展、三篇 docs。

仍未做，附理由：

| 项 | 为什么现在不做 |
|---|---|
| `completionItem/resolve` | 候选按前缀收窄到 ≤400 条，首包已经很小；没有真实体积痛点 |
| `relatedInformation`（重复定义链到首次定义） | 消息里已带行号，客户端点击跳转的收益小于实现与协议面 |
| `$/cancelRequest` | 请求同步处理、耗时多在 1–130 ms；真取消要工作线程 + 快照，成本大于收益 |
| 按行增量诊断 | 需重建预处理状态机；52k 行文件全量 41 ms 已在 1 帧内 |
| 字符串 interning（省几十 MB RSS） | 295 MB 对桌面 LSP 可接受，收益与改动面不成比例 |
| `workspace/diagnostic` | 语义上要求「对没打开的文件也诊断」，与零诊断语料无差别 |
| 格式化 | ERB 无权威口径 |
| GitHub Release 产物 | 等发版决定（当前 CI 已在跑 release 构建并上传 artifact） |
| Zed 扩展真机验证 | 本机无 Zed；ABI 假设已列在 `zed-extension/README.md` |
| crates.io 发布 | 用户明确「先不发」；`cargo publish --dry-run` 通过 |