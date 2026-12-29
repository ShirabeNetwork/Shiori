![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](https://raw.githubusercontent.com/ShirabeNetwork/Shiori/main/assets/shiori.png)

# Shiori · shiori-edit

[English](#english) ｜ [中文](#中文)

## English

Edit large TOML files by logical path, key, line number or byte range. The editor keeps untouched comments and formatting. It can stage typed changes without constructing a document tree and publish the result with an atomic rename.

```sh
cargo add shiori-edit
```

```rust
use shiori_edit::{Date, Editor};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let src = b"[a.b]\nc = 2000-01-01 # date\n";
    let mut ed = Editor::from_source(src.as_slice());
    ed.batch(|b| {
        b.section("a").section("b").key("c").value::<Date>("1970-1-1");
    })?;
    let plan = ed.plan()?;
    let mut out = vec![0; usize::try_from(plan.len())?];
    plan.write_into(&mut out, 512 * 1024)?;
    assert_eq!(out, b"[a.b]\nc = 1970-01-01 # date\n");
    Ok(())
}
```

Use `Document::open(path)?.batch_write(...)` to commit edits to an existing file. `STREAM` reads on demand by default. Choose `FULL` for a contiguous input buffer. Raw range edits require valid boundaries. Use `Plan::save_checked` if you need to validate the entire result before saving.

In 0.2, `editor.reader()` exposes the original snapshot through `std::io::Read`. To migrate from `for_each_row_batch`, pass this reader to `shiori_parse::Parser::stream` and choose the order of your row callback explicitly. The editor works independently of the parser.

[English guide](https://docs.rs/crate/shiori-edit/latest/source/README.md) · [Editor API](https://docs.rs/shiori-edit/latest/shiori_edit/) · [Parallel parser](https://crates.io/crates/shiori-parse)

## 中文

按逻辑路径、键、行号或字节范围修改大型 TOML，保留没有改动的注释和格式。上例直接借用原文，将日期写到另一个缓冲区。编辑无需构建整份文档树。

用 `Document::open(path)?.batch_write(...)` 提交对现有文件的一批修改，最后原子替换。默认 `STREAM` 按需读取，`FULL` 在打开时完整读入。直接操作字节范围时请自行选择边界。需要在保存前校验整份结果时，使用 `Plan::save_checked`。

从 0.2 起，`editor.reader()` 通过 `std::io::Read` 提供原始快照。原来使用 `for_each_row_batch` 的代码可以将这个读取器交给 `shiori_parse::Parser::stream`，并显式选择行回调的执行顺序。编辑器仍可独立使用。

[中文使用说明](https://docs.rs/crate/shiori-edit/latest/source/readme_zh.md) · [编辑 API](https://docs.rs/shiori-edit/latest/shiori_edit/)

[MIT + No Capture 1.1](https://docs.rs/crate/shiori-edit/latest/source/LICENSE) · `LicenseRef-MITNC-1.1` · Copyright (c) 2026 ShirabeNetwork
