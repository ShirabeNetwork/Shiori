![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](../assets/shiori.png)

[English](README.md) ｜ **中文**

# shiori-parse-derive

[Shiori 并行 TOML 解析器](https://crates.io/crates/shiori-parse)的派生宏。直接从 `shiori_parse` 导入两个宏即可，Cargo 会自动选择匹配版本。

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

- 通过 `Parser::rows` 或 `Parser::stream` 直接消费记录时，在记录类型上派生 `TomlRow` 和 `Deserialize` 即可，无需根结构体。记录包含嵌套表或需要自定义 Serde 行为时，加上 `#[parallel(serde)]`。
- 需要完整文档时，在具名字段的根结构体上派生 `TomlDecode` 和 Serde 的 `Deserialize`。选择一个主要字段，标记为 `#[parallel(rows)]`、`#[parallel(serde_rows)]`、`#[parallel(array)]` 或 `#[parallel(tables)]`。
- 使用 `rows` 时，在记录类型上派生 `TomlRow` 和 `Deserialize`。生成的解码器识别裸键及其带引号的拼写，将转义字符串直接解码到支持的字段。
- 需要自定义 Serde 行为或嵌套表时，选择 `serde_rows`，在记录类型上只派生 `Deserialize`。解析器会逐块调用 Serde。

当 `[Rule]` 中有 `rules = [{ ... }, ...]` 时，用 `parser.inline_rows::<Rule>("Rule.rules", bytes)` 或 `parser.inline_stream::<Rule>("Rule.rules", reader)`。要保留完整文档，在表字段上标注 `#[parallel(section)]`，在表内数组字段上标注 `#[parallel(inline)]`。从 0.3 开始，直接解码器遇到不支持的输入就报错，不会再调用 Serde 重试。

借用、支持的布局与更多示例见[解析指南](https://github.com/ShirabeNetwork/Shiori/blob/main/readme_zh.md)。

## 许可

Copyright (c) 2026 ShirabeNetwork。采用 [MIT + No Capture 1.1](https://github.com/ShirabeNetwork/Shiori/blob/main/LICENSE)，标识为 `LicenseRef-MITNC-1.1`。这是 [the-shop/mitnc](https://github.com/the-shop/mitnc/tree/v1.1) 发布的源码可用许可证，包含额外使用限制。
