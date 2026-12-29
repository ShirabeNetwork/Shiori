# Shiori · par-toml

[English](#english) ｜ [中文](#中文)

## English

Decode large TOML arrays and tables in parallel on the CPU. Shiori generates a decoder for a known record type. It can borrow unescaped strings, keep worker allocations in source order and fall back to the full TOML parser when record boundaries are ambiguous.

```toml
[dependencies]
par-toml = "0.1"
serde = { version = "1", features = ["derive"] }
```

```rust
use par_toml::{TomlDecode, TomlRow};
use serde::Deserialize;

#[derive(Deserialize, TomlRow)]
struct Item {
    id: u64,
}

#[derive(Deserialize, TomlDecode)]
struct Catalog {
    #[parallel(rows)]
    item: Vec<Item>,
}

fn main() -> Result<(), par_toml::Error> {
    let catalog: Catalog = par_toml::from_str("[[item]]\nid = 7\n")?;
    assert_eq!(catalog.item[0].id, 7);
    Ok(())
}
```

Use `Chunks<T>` to iterate over ordered blocks without merging them into a single `Vec<T>`. Use `#[parallel(serde_rows)]` for rows with custom Serde behavior. For bounded input windows, incremental edits or parallel file output, pair the parser with [shiori-edit](https://crates.io/crates/shiori-edit).

[English guide](https://docs.rs/crate/par-toml/latest/source/README.md) · [Parser API](https://docs.rs/par-toml/latest/par_toml/) · [Examples and benchmarks](https://docs.rs/crate/par-toml/latest/source/examples/)

## 中文

Shiori 在 CPU 上并行解码大型 TOML 数组和表。上例在根结构体上派生 `TomlDecode`，用 `#[parallel(rows)]` 指定主要字段，再通过 `TomlRow` 直接构造记录。无转义字符串可以借用原文。分块边界存在歧义时，解析器可以回退到完整 TOML 解析。

用 `Chunks<T>` 可以按原文顺序迭代，省去合并到连续 `Vec<T>` 的开销。需要自定义 Serde 行为时使用 `#[parallel(serde_rows)]`。要分批读取、局部编辑或并行输出文件，可配合 [shiori-edit](https://crates.io/crates/shiori-edit) 使用。

[中文使用说明](https://docs.rs/crate/par-toml/latest/source/readme_zh.md) · [解析 API](https://docs.rs/par-toml/latest/par_toml/)

[MIT + No Capture 1.1](https://docs.rs/crate/par-toml/latest/source/LICENSE) · `LicenseRef-MITNC-1.1` · Copyright (c) 2026 ShirabeNetwork
