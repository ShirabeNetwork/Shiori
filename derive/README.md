![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](../assets/shiori.png)

**English** ｜ [中文](readme_zh.md)

# shiori-parse-derive

The derive macros for [Shiori's parallel TOML parser](https://crates.io/crates/shiori-parse). Import both macros from `shiori_parse`. Cargo selects the matching version of this crate automatically.

```sh
cargo add shiori-parse
cargo add serde --features derive
```

```rust
use shiori_parse::{TomlDecode, TomlRow};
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

fn main() -> Result<(), shiori_parse::Error> {
    let catalog: Catalog = shiori_parse::from_str("[[item]]\nid = 7\n")?;
    assert_eq!(catalog.item[0].id, 7);
    Ok(())
}
```

- To consume rows directly with `Parser::rows` or `Parser::stream`, derive `TomlRow` and `Deserialize` on the record. No root struct is needed. Add `#[parallel(serde)]` to the record for nested tables or custom Serde behavior.
- For a complete document, derive `TomlDecode` and Serde's `Deserialize` on a root struct with named fields. Mark one large field with `#[parallel(rows)]`, `#[parallel(serde_rows)]`, `#[parallel(array)]` or `#[parallel(tables)]`.
- For `rows`, derive `TomlRow` and `Deserialize` on each row type. The generated decoder matches bare keys and their quoted spellings. String escapes are decoded directly into supported fields.
- For custom Serde behavior or nested rows, use `serde_rows` and derive only `Deserialize` on the row. The parser then invokes Serde for each block.

For `[Rule]` with `rules = [{ ... }, ...]`, use `parser.inline_rows::<Rule>("Rule.rules", bytes)` or `parser.inline_stream::<Rule>("Rule.rules", reader)`. To keep the document, mark its section with `#[parallel(section)]` and the array inside with `#[parallel(inline)]`. In 0.3, direct decoders return errors for unsupported input without retrying through Serde.

See the [parser guide](https://docs.rs/shiori-parse/latest/shiori_parse/) for borrowing, supported layouts and examples.

## License

Copyright (c) 2026 ShirabeNetwork. Distributed under [MIT + No Capture 1.1](https://github.com/ShirabeNetwork/Shiori/blob/main/LICENSE) (`LicenseRef-MITNC-1.1`), a [source-available license](https://github.com/the-shop/mitnc/tree/v1.1) with additional restrictions.
