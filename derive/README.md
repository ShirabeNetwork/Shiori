![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](../assets/shiori.png)

**English** ｜ [中文](readme_zh.md)

# par-toml-derive

The derive macros for [Shiori's parallel TOML parser](https://crates.io/crates/par-toml). Import both macros from `par_toml`. Cargo selects the matching version of this crate automatically.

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

- To consume rows directly with `Parser::rows` or `Parser::stream`, derive `TomlRow` and `Deserialize` on the record. No root struct is needed. Add `#[parallel(serde)]` to the record for nested tables or custom Serde behavior.
- For a complete document, derive `TomlDecode` and Serde's `Deserialize` on a root struct with named fields. Mark one large field with `#[parallel(rows)]`, `#[parallel(serde_rows)]`, `#[parallel(array)]` or `#[parallel(tables)]`.
- For `rows`, derive `TomlRow` and `Deserialize` on each row type. The generated decoder matches bare keys and their quoted spellings. String escapes are decoded directly into supported fields.
- For custom Serde behavior or nested rows, use `serde_rows` and derive only `Deserialize` on the row. The parser then invokes Serde for each block.

See the [parser guide](https://docs.rs/par-toml/latest/par_toml/) for borrowing, fallback behavior and examples.

## License

Copyright (c) 2026 ShirabeNetwork. Distributed under [MIT + No Capture 1.1](https://github.com/ShirabeNetwork/Shiori/blob/main/LICENSE) (`LicenseRef-MITNC-1.1`), a [source-available license](https://github.com/the-shop/mitnc/tree/v1.1) with additional restrictions.
