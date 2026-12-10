# emuera-lsp

**A language server for Emuera ERB** — diagnostics, completion, hover and go-to-definition, in pure Rust.

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![LSP](https://img.shields.io/badge/Protocol-LSP%200.20-purple.svg)](https://microsoft.github.io/language-server-protocol/)

`emuera-lsp` gives the Emuera BASIC (ERB) language the editing experience it never had:
real-time syntax diagnostics as you type, completion for built-in functions and opcodes,
hover docs straight from the Emuera tables, and jump-to-definition for `@LABEL`s.
It speaks the standard [Language Server Protocol](https://microsoft.github.io/language-server-protocol/)
over stdio, so it works with any LSP-capable editor.

This is a community tool, not a game engine and not a game distribution. It edits ERB source
for Emuera-based engines (including the eraTW 4.981 Skia line); it does not bundle any game assets.

## Why

Writing ERB has meant a text editor, a Windows-only executable, and finding out about a typo
only at runtime. A language server changes that: errors show up on the offending line, names
complete themselves, and you can navigate a million-line script with go-to-definition.

The implementation is pure Rust. The lexer and the built-in/opcode tables are vendored from
`erbcc-rs` (the Rust compiler toolchain of the eraTW Android port), so the language semantics
are the same ones the engine actually uses — there is no second, drifting copy of the word list.

## Features

| Capability | What it does |
|---|---|
| **Diagnostics** | Lexical errors reported on the exact physical line as you type (`textDocument/publishDiagnostics`). |
| **Completion** | Built-in functions, opcodes and variable-family heads at line start; suppressed inside string literals. |
| **Hover** | Shows a function's return type and arity, or an opcode's opcode/variant, sourced from the embedded tables. |
| **Go-to-definition** | `CALL @LABEL` / `GOTO @LABEL` jumps to the matching `@LABEL` in the open document. |

All language decisions live in a pure, LSP-free analysis layer (`src/analysis.rs`) that can be
unit-tested independently; `src/backend.rs` only translates those decisions into LSP types.

## Build

```bash
cargo build --release
# binary: target/release/emuera-lsp
```

The vendored language frontend (`vendor/erbcc-lang`) is included in this repository —
no private dependencies, `cargo build` works right after `git clone`.

## Editor setup

The server communicates over stdio. Point your editor's LSP client at the `emuera-lsp`
binary with language id `erb` and file pattern `*.erb` / `*.ERB`.

For example, with a generic LSP client config:

```json
{
  "command": "/path/to/emuera-lsp",
  "languageId": "erb",
  "extensions": [".erb", ".ERB"]
}
```

Neovim (`nvim-lspconfig`) example:

```lua
vim.filetype.add({ extension = { erb = "erb", ERB = "erb" } })
vim.lsp.config("emuera_lsp", {
  cmd = { "/path/to/emuera-lsp" },
  filetypes = { "erb" },
  root_markers = { ".git" },
})
vim.lsp.enable("emuera_lsp")
```

## Scope and limitations (v1)

Be honest about what this is — a working prototype, not a full compiler frontend:

- **Lexical diagnostics only.** Undefined functions, argument-count mismatches and type
  errors need the full erbcc compile chain and are not reported yet.
- **Full-document sync.** `didChange` resends the whole document; no incremental sync.
- **Project keywords not injected.** Variable names defined in a project's `CSV`/`.als`
  files are not known without the project context. Completion offers only
  project-independent family heads, and never guesses a variable name.
- **Single-document definition.** Go-to-definition resolves `@LABEL`s in the open document;
  cross-file navigation is not implemented.

## Testing

```bash
cargo test --lib                                   # pure analysis unit tests
python tests/smoke_stdio.py target/release/emuera-lsp.exe
```

The smoke test speaks the real LSP wire protocol (Content-Length framing) over stdio:
initialize → initialized → didOpen → publishDiagnostics. It verifies the server can actually
talk to an editor, not just that the Rust functions compile.

## Provenance

The vendored lexer and tables in `vendor/erbcc-lang/` come from
[`eratw-android-port`](https://github.com/Poboking/eratw-android-port)'s
`tools/erbcc-rs`, whose tables in turn derive from the Emuera 1.824 / Skia 4.981 semantics.
See `vendor/erbcc-lang/src/lib.rs` for the sync policy. Contributions that improve the
language frontend should be made upstream and vendored back, so the engine and the editor
keep speaking the same dialect.

## License

MIT — see [LICENSE](LICENSE).

`emuera-lsp` is an independent community project. Emuera and eraTW are works of their
respective authors; this project is not affiliated with them and ships no game content.
