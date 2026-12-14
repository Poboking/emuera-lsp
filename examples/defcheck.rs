//! 诊断「定义偏移量的坐标系」问题：把 analyze 给出的 `(decl_line, start, end)` 拿去切文档物理行，
//! 凡是切不开（不是字符边界）就是逻辑行合并（`{}` 块）与物理行不一致导致的坐标错位。
use std::collections::BTreeSet;
fn main() {
    let root = std::path::PathBuf::from("C:/DSH/eratw-安卓移植计划/eraTW4.981-261116-EAGLOV3");
    let host = emuera_lsp::lang::LangHost::with_project(&root);
    let p = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    let bytes = std::fs::read(&p).unwrap();
    let text = erbcc_lang::logical::decode_bytes(&bytes);
    let a = emuera_lsp::lang::lex::analyze(&host, &BTreeSet::new(), &p.to_string_lossy(), &text);
    let lines: Vec<&str> = text.lines().collect();
    let mut bad = 0;
    for d in &a.defs {
        let Some(line) = lines.get(d.decl_line as usize) else { continue };
        let ok = line.is_char_boundary(d.start.min(line.len())) && line.is_char_boundary(d.end.min(line.len()));
        if !ok {
            bad += 1;
            if bad <= 5 {
                println!(
                    "L{} {:?} 定义 {:?} [{},{}) 物理行长度 {} → {:?}",
                    d.decl_line + 1,
                    d.kind,
                    d.name,
                    d.start,
                    d.end,
                    line.len(),
                    &line[..line.len().min(40)]
                );
            }
        }
    }
    println!("总定义 {} · 坐标错位 {} 处", a.defs.len(), bad);
}
