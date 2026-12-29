![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](https://raw.githubusercontent.com/ShirabeNetwork/Shiori/main/assets/shiori.png)

# Shiori · shiori-parse-derive

[English](#english) ｜ [中文](#中文)

## English

`TomlRow` generates a record decoder for `Parser::rows` and `Parser::stream`. For a complete document, `TomlDecode` selects the large field to decode in parallel. Import the macros from [shiori-parse](https://crates.io/crates/shiori-parse), which selects the matching version automatically.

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

For `[Rule]` with `rules = [{ ... }, ...]`, use `parser.inline_rows::<Rule>("Rule.rules", bytes)` or `parser.inline_stream::<Rule>("Rule.rules", reader)`. To keep the document, mark its section with `#[parallel(section)]` and the array inside with `#[parallel(inline)]`. In 0.3, direct decoders return errors for unsupported input without retrying through Serde.

[English guide](https://docs.rs/crate/shiori-parse-derive/latest/source/README.md) · [Parser guide](https://docs.rs/shiori-parse/latest/shiori_parse/) · [Macro reference](https://docs.rs/shiori-parse-derive/latest/shiori_parse_derive/)

## 中文

`TomlRow` 为 `Parser::rows` 和 `Parser::stream` 生成记录解码器。需要完整文档时，用 `TomlDecode` 选择并行解码的主要字段。直接从 [shiori-parse](https://crates.io/crates/shiori-parse) 导入宏，Cargo 会自动选择匹配版本。

当 `[Rule]` 中有 `rules = [{ ... }, ...]` 时，用 `parser.inline_rows::<Rule>("Rule.rules", bytes)` 或 `parser.inline_stream::<Rule>("Rule.rules", reader)`。要保留完整文档，在表字段上标注 `#[parallel(section)]`，在表内数组字段上标注 `#[parallel(inline)]`。从 0.3 开始，直接解码器遇到不支持的输入就报错，不会再调用 Serde 重试。

[中文使用说明](https://docs.rs/crate/shiori-parse-derive/latest/source/readme_zh.md) · [解析 API](https://docs.rs/shiori-parse/latest/shiori_parse/)

[MIT + No Capture 1.1](https://docs.rs/crate/shiori-parse-derive/latest/source/LICENSE) · `LicenseRef-MITNC-1.1` · Copyright (c) 2026 ShirabeNetwork
