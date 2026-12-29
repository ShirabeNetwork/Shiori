# Shiori · par-toml-derive

[English](#english) ｜ [中文](#中文)

## English

`TomlDecode` selects the large field to decode in parallel. `TomlRow` generates the decoder for one row of a TOML array of tables. Import both macros from [par-toml](https://crates.io/crates/par-toml), which selects the matching version automatically.

```sh
cargo add par-toml
cargo add serde --features derive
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

[English guide](https://docs.rs/crate/par-toml-derive/latest/source/README.md) · [Parser guide](https://docs.rs/par-toml/latest/par_toml/) · [Macro reference](https://docs.rs/par-toml-derive/latest/par_toml_derive/)

## 中文

`TomlDecode` 选择需要并行解析的主要字段，`TomlRow` 为表数组的每条记录生成解码器。直接从 [par-toml](https://crates.io/crates/par-toml) 导入这两个宏，Cargo 会自动选择匹配版本。需要自定义 Serde 行为时使用 `#[parallel(serde_rows)]`，记录类型只需派生 `Deserialize`。

[中文使用说明](https://docs.rs/crate/par-toml-derive/latest/source/readme_zh.md) · [解析 API](https://docs.rs/par-toml/latest/par_toml/)

[MIT + No Capture 1.1](https://docs.rs/crate/par-toml-derive/latest/source/LICENSE) · `LicenseRef-MITNC-1.1` · Copyright (c) 2026 ShirabeNetwork
