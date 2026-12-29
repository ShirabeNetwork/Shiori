![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](https://raw.githubusercontent.com/ShirabeNetwork/Shiori/main/assets/shiori.png)

# Shiori · shiori-parse

[English](#english) ｜ [中文](#中文)

## English

Decode large TOML arrays and tables in parallel on the CPU. Shiori generates a decoder for a known record type. It can borrow unescaped strings and keep worker allocations in source order.

```toml
[dependencies]
shiori-parse = "0.3"
serde = { version = "1", features = ["derive"] }
```

```rust
use shiori_parse::{Parser, TomlRow};
use serde::Deserialize;

#[derive(Deserialize, TomlRow)]
struct Item {
    id: u64,
}

fn main() -> Result<(), shiori_parse::RowsError> {
    let data = "[[item]]\nid = 7\n[[item]]\nid = 23\n";
    let threshold = 10;
    let count = Parser::default()
        .rows::<Item>("item", data)
        .filter(|item| item.id >= threshold)
        .count()?;
    assert_eq!(count, 1);
    Ok(())
}
```

For files and other readers, use `Parser::default().stream::<Item>("item", reader)`. Choose `for_each_ordered` for ordered output, `par_for_each` for independent work and `fold(...).reduce(...)` for block-local aggregation. Use `#[parallel(serde)]` on a row with custom Serde behavior.

For string fields, `String` owns the decoded text. Use `#[serde(borrow)]` with `std::borrow::Cow<'a, str>` to borrow plain text and own escaped values. All four TOML string forms are decoded directly.

To keep a complete document, derive `TomlDecode` on the root and mark its large field with `#[parallel(rows)]`. Use `Chunks<T>` for ordered blocks or `Vec<T>` for a contiguous result. For incremental edits or parallel file output, pair the parser with [shiori-edit](https://crates.io/crates/shiori-edit).

For `[Rule]` with `rules = [{ ... }, ...]`, use `parser.inline_rows::<Rule>("Rule.rules", bytes)` or `parser.inline_stream::<Rule>("Rule.rules", reader)`. To keep the document, mark its section with `#[parallel(section)]` and the array inside with `#[parallel(inline)]`. In 0.3, direct decoders return errors for unsupported input without retrying through Serde.

[English guide](https://docs.rs/crate/shiori-parse/latest/source/README.md) · [Parser API](https://docs.rs/shiori-parse/latest/shiori_parse/) · [Examples and benchmarks](https://docs.rs/crate/shiori-parse/latest/source/examples/)

## 中文

Shiori 在 CPU 上并行解码大型 TOML 数组和表。上例对内存中的 `[[item]]` 记录筛选计数。文件等输入可以直接用 `Parser::default().stream::<Item>("item", reader)`。按序输出用 `for_each_ordered`，独立任务用 `par_for_each`，分块聚合用 `fold(...).reduce(...)`。需要自定义 Serde 行为时，在行类型上标注 `#[parallel(serde)]`。

字符串字段可用 `String` 持有解码结果，也可在 `std::borrow::Cow<'a, str>` 上标注 `#[serde(borrow)]` 借用普通文本，按需分配转义后的内容。四种 TOML 字符串都可以直接解码。

需要完整文档时，在根结构体派生 `TomlDecode`，用 `#[parallel(rows)]` 指定主要字段。`Chunks<T>` 保留有序分块，`Vec<T>` 提供连续的结果。要局部编辑或并行输出文件，可配合 [shiori-edit](https://crates.io/crates/shiori-edit) 使用。

当 `[Rule]` 中有 `rules = [{ ... }, ...]` 时，用 `parser.inline_rows::<Rule>("Rule.rules", bytes)` 或 `parser.inline_stream::<Rule>("Rule.rules", reader)`。要保留完整文档，在表字段上标注 `#[parallel(section)]`，在表内数组字段上标注 `#[parallel(inline)]`。从 0.3 开始，直接解码器遇到不支持的输入就报错，不会再调用 Serde 重试。

[中文使用说明](https://docs.rs/crate/shiori-parse/latest/source/readme_zh.md) · [解析 API](https://docs.rs/shiori-parse/latest/shiori_parse/)

[MIT + No Capture 1.1](https://docs.rs/crate/shiori-parse/latest/source/LICENSE) · `LicenseRef-MITNC-1.1` · Copyright (c) 2026 ShirabeNetwork
