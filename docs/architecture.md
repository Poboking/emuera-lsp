# 架构

```text
Cargo.toml                 workspace（根包 emuera-lsp）+ 成员 crates/erbcc-lang
crates/erbcc-lang/         语言前端（真 crate，可独立发布）
  src/{lexer,logical,stmt,config,keywords,tables,scan,types,java_unicode_upper}.rs
                            从上游 erbcc-rs 逐字节抽取（sync.py 生成，upstream.lock 记 sha）
  src/corpus_cache.rs      唯一的 IO shim（上游那份依赖整套构建编排 pipeline）
  src/embedded.rs          词表的编译期嵌入（第二个、也是最后一个非上游文件）
  tests/data/*.tsv         4 份词表（funcodes / builtins / opcodes / fold）
src/
  text.rs        UTF-16 ↔ 字节 ↔ 行索引（全仓唯一的位置换算入口）
  doc.rs         文档表：增量编辑、版本号
  filecache.rs   跨文件 range 计算用的小型内容缓存（按 mtime 失效，容量 96）
  analyze.rs     按文件的分析缓存（版本 + 项目代数双键）
  lang/
    tables.rs    词表门面 + 补全候选预构建（按名字升序，配前缀二分）
    config.rs    项目上下文：emuera.config 开关 / ERH 宏表 / _Rename.csv（含按名查表）
    keywords.rs  CSV 与 ERD 关键字的可枚举投影（单测与 KeywordTables::fold 逐条对拍）
    lex.rs       逻辑行 → 语句解析 → 诊断/符号/调用点（+ 轻量分词 + 作用域判定）
    index.rs     项目级符号索引（rayon 并行；函数与全局变量分表；用户方法表引用计数）
  features/      能力实现（纯函数：(Ctx, Position) → 协议类型）
  server.rs      lsp-server 主循环：去抖、后台索引、pull/push 诊断、语义高亮缓存
zed-extension/   Zed 扩展外壳（wasm cdylib，独立 workspace，不影响 cargo build）
vscode-extension/ VS Code 薄客户端（languageclient + 词法级 TextMate 语法）
```

## 线程模型

```text
主线程（lsp-server 主循环）── 收消息 / 派发能力 / 发布诊断
  ├─ lsp-reader 线程：把 stdin 解帧投进事件通道
  ├─ indexer 线程：rayon 并行扫全项目，建完把索引回灌主线程（期间编辑器照常可用）
  └─ 去抖：didChange 后 debounceMs（默认 120 ms）才跑诊断；版本号即取消令牌
```

## 三条纪律

1. **位置一律 UTF-16 code unit**，换算只走 `text.rs`。列的单位混用是上一版最阴的一类 bug
   （把字节长度当列宽，跳转 range 会越过标签 3 倍长度）。
2. **不手抄词表、不复刻判据**：诊断是编译器的结论；CSV/ERD 关键字表自带「与
   `KeywordTables::fold` 逐条对拍」的单测，漂了立刻红。
3. **一个语义只落一处**：能力层只消费 `FileAnalysis` 与 `SymbolIndex`，不自己再算一遍。

## 符号模型

| 实体 | 作用域 | 进不进全局索引 |
|---|---|---|
| `@函数` | 全项目 | 是（函数名表 + 定义表） |
| `#FUNCTION` 原型 | 全项目 | 是（形参名/元数来源） |
| 文件级 `#DIM`（第一个 `@` 之前） | 全项目 | 是（独立的全局变量表，不污染函数名表） |
| 函数体内 `#DIM` | 本函数 | 否 |
| `$跳转标签` | 本文件 | 否 |
| `#DEFINE` 宏 | 本文件 / ERH 装载期 | 否（但进语义高亮的 macro 类） |
| CSV / ERD 关键字 | 项目 | 按族查表（不逐个进索引） |
