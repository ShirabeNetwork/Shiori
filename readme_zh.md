![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](assets/shiori.png)

[English](README.md) ｜ **中文**

# Shiori

面向大型 TOML 的 Rust 解析器和编辑器。可以直接把记录并行解码到 Rust 结构体，也可以只改几个值，保留其余字节、注释和排版。解析和编辑可独立使用，都在 CPU 上运行。三个 crate 均禁止本地 `unsafe` 代码。

## 安装

```toml
[dependencies]
shiori-parse = "0.3"
serde = { version = "1", features = ["derive"] }
shiori-edit = "0.2"
```

只做解析时添加 [`shiori-parse`](https://crates.io/crates/shiori-parse) 和 Serde 即可。[派生宏](https://crates.io/crates/shiori-parse-derive)已由 `shiori-parse` 导出。只做编辑时单独添加 [`shiori-edit`](https://crates.io/crates/shiori-edit) 即可。文件示例用 `tempfile` 创建临时目录，可用 `cargo add tempfile` 安装。

从 `par-toml` 0.2 迁移时，将依赖名改为 `shiori-parse`，Rust 路径从 `par_toml::` 改为 `shiori_parse::`。`TomlRow` 和 `TomlDecode` 直接从 `shiori_parse` 导入。

[解析 API](https://docs.rs/shiori-parse/latest/shiori_parse/) · [编辑 API](https://docs.rs/shiori-edit/latest/shiori_edit/) · [跑分图](#实测摘要) · [基准与复现](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/readme_zh.md)

| 使用场景 | 入口 | 输入和内存 |
| --- | --- | --- |
| 流式筛选、聚合或按序消费 | `Parser::stream`、`Parser::rows`、`Parser::inline_stream`、`Parser::inline_rows` | 借用每条记录，无需保留完整文档 |
| 批量写入逻辑路径 | `Document::batch_write` 或 `Batch::set` | 只为本批目标建立路径索引，同一表数组的稀疏修改可并行定位 |
| 只改几处文本或导出一段 | [`shiori-edit`](https://github.com/ShirabeNetwork/Shiori/blob/main/edit/readme_zh.md) 的 `Editor` 与 `Plan` | 文件按需读取，保存补丁和有限的工作缓冲区 |
| 借用内存或自定义存储 | `Editor::from_source`、`Plan::write_into`、`write_parallel`、`write_delta` | `ReadAt` 接入快照，输出到切片或并发的 `WriteAt` 目标 |
| 反复查找记录或按行修改 | `Editor::index`、`index_lines` | 只为选中的键或行保留字节范围 |
| 几乎每条都要改 | `Editor::rewrite_to` | 顺序流式输出，只缓存当前替换和固定大小的窗口 |
| 读取强类型数据 | `shiori-parse` 导出的 `TomlDecode` 和 `TomlRow` | 从内存中的 `&[u8]` 或 `&str` 并行解码到 Rust 结构 |
| 显式请求动态文档树 | `shiori_parse::Table` 或 `Value` | 构造完整的通用结果，需预留相应内存 |

## 从字节直接解码

```rust
use shiori_parse::{Chunks, Parser, TomlDecode, TomlRow};
use serde::Deserialize;

#[derive(Deserialize, TomlRow)]
struct Route<'a> {
    domain: &'a str,
    priority: u16,
}

#[derive(Deserialize, TomlDecode)]
struct Config<'a> {
    version: u32,
    #[serde(borrow)]
    #[parallel(rows)]
    routes: Chunks<Route<'a>>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = b"version = 1\n[[routes]]\ndomain = 'example.org'\npriority = 10\n";
    let (config, stats) = Parser::default().parse_slice::<Config>(bytes)?;
    assert_eq!(config.version, 1);
    let row = config.routes.iter().next().unwrap();
    assert_eq!((row.domain, row.priority), ("example.org", 10));
    assert_eq!(stats.general_blocks, 0);
    Ok(())
}
```

可以把 `Chunks<Route<'a>>` 换成 `Vec<Route<'a>>`。前者保留各块的分配，按原文顺序迭代，后者会在返回前合并成一段连续内存。确定能借用原文时用 `&str`。需要持有解码后的文本时用 `String`。混合场景可以给 `std::borrow::Cow<'a, str>` 字段标注 `#[serde(borrow)]`，普通文本直接借用，转义后需要新存储时才分配。

只需要结果时用 `shiori_parse::from_str::<Config>(text)` 或 `shiori_parse::from_slice::<Config>(bytes)`。没有固定结构时，显式选择 `shiori_parse::Table` 或 `shiori_parse::Value` 使用完整语法。大型同名表数组可独立分块，其余动态布局整份解析一次。自定义线程数时用 `rayon::ThreadPoolBuilder` 建立可复用的线程池，在 `pool.install` 中调用解析器。库不会改全局线程池。

## 表中的内联表数组

内存输入可用 `inline_rows::<Rule>("Rule.rules", bytes)`，流式输入可用 `inline_stream::<Rule>("Rule.rules", reader)`。两者都支持与 `rows` 相同的筛选、归约和有序回调。只做这些操作时，声明记录类型就够了。要返回完整文档，在所在表和根结构体上都派生 `TomlDecode`。

```rust
use serde::Deserialize;
use shiori_parse::{Parser, Path, TomlDecode, TomlRow};
use std::borrow::Cow;

#[derive(Deserialize, TomlRow)]
struct Rule<'a> {
    #[serde(borrow)]
    pattern: Cow<'a, str>,
    ports: [u16; 2],
}

#[derive(Deserialize, TomlDecode)]
struct Section<'a> {
    #[serde(borrow)]
    #[parallel(inline)]
    rules: Vec<Rule<'a>>,
}

#[derive(Deserialize, TomlDecode)]
struct Config<'a> {
    #[serde(rename = "Rule", borrow)]
    #[parallel(section)]
    rule: Section<'a>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = r#"
[Rule]
rules = [
    { pattern = 'example.org', ports = [80, 443] },
    { ports = [8080, 8443], pattern = "a\\b}, {c" },
]
"#;
    let parser = Parser::default();
    let (doc, stats) = parser.parse_str::<Config>(source)?;
    assert_eq!(stats.path, Path::Direct);
    assert_eq!(doc.rule.rules[1].pattern, r"a\b}, {c");

    let count = parser.inline_stream::<Rule>("Rule.rules", source.as_bytes())
        .filter(|rule| rule.ports.contains(&443))
        .count()?;
    assert_eq!(count, 1);
    Ok(())
}
```

`Rule.rules` 依次指定表名和数组键。路径用点分隔裸键，输入文件中这些键可以带引号。更深的路径可以再加一层 `#[parallel(section)]`。行字段可以嵌套其他 `TomlRow` 及其数组。把 `Vec` 换成 `Chunks<Rule<'a>>` 可以保留每个线程的分块。

- `parse_slice` 和 `parse_str` 解码指定数组，并保留其余文档。各线程从候选行首开始解码，起点与前块实际终点相符才采用结果。边界不符时只用同一个解码器重扫受影响的片段。
- `inline_rows` 在第一次回调前确认切点并校验周围元数据，允许数组后面还有其他字段和表。
- `inline_stream` 让读文件和解码重叠。第一个窗口必须包含数组的左方括号。数组后只允许空白或注释，发现非法后缀时先前的回调可能已经执行。

即使写了 `#[serde(default)]`，指定的数组也必须存在。暂不支持把外层表改成 `[[Rule]]` 或 `Rule = { rules = [...] }`。嵌套的行字段要写成 `limits = { max = 4 }`，不能用点号给该字段的成员赋值。定长数组的元素数必须与声明一致。

## 一批逻辑路径，一次提交

```rust
use shiori_edit::{Date, Document};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut document = Document::create(dir.path().join("dates.toml"))?;
    let stats = document.batch_write(|b| {
        b.section("a").section("b").key("c").value::<Date>("1970-1-1");
        b.section("1").section("2").key("3").value::<Date>("1970-1-1");
    })?;
    assert!(stats.written_bytes > 0);
    Ok(())
}
```

已有文件用 `Document::open(path)`。`create` 仅创建空文件，路径存在时失败。闭包构造写命令，错误由最外层调用返回。示例写入两个 TOML 本地日期 `1970-01-01`。输入可以省略月和日的前导零，日历无效则整批失败。`Datetime` 接受 TOML 标准日期时间文本。`String` 接受 `&str` 并自动转义。布尔、整数和 `f64` 直接接受对应的 Rust 值。

同一批使用原始坐标。已有表数组可用 `b.section("record").at(42).key("name").value::<String>("new")`。命令式写法是 `b.set::<Date>(&["a","b","c"], "1970-1-1")`。更多示例见[写入 API 与批内依赖](https://github.com/ShirabeNetwork/Shiori/blob/main/edit/readme_zh.md)。

## 选择文件加载方式

文件等实现 `Read + Send` 的输入用 `Parser::stream`，已有字节切片或字符串时用 `Parser::rows`。指定表数组的裸键名和记录类型，在记录类型上派生 `TomlRow` 即可。逐行消费时无需声明根结构体，也无需先把整批数据合并成 `Vec`。

通过 `shiori-edit` 读取时，默认的 `STREAM` 按需读取，`editor.reader()` 提供顺序读取接口。`FULL` 打开文件时一次读完，`editor.as_bytes()` 可以直接借用原文。两种模式使用同一个编辑规划器，均支持差分写入和原子替换。

```rust
use shiori_parse::{Parser, TomlRow};
use serde::Deserialize;
use shiori_edit::{Editor, FULL, STREAM};

#[derive(Deserialize, TomlRow)]
struct Item<'a> {
    name: &'a str,
    active: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.toml");
    std::fs::write(&path, "[[item]]\nname = 'alpha'\nactive = true\n\
                           [[item]]\nname = 'beta'\nactive = false\n")?;

    let parser = Parser::default();
    let input = Editor::open_with_mode(&path, STREAM)?;
    parser.stream::<Item>("item", input.reader())
        .batch_bytes(8 * 1024 * 1024)
        .filter(|item| item.active)
        .for_each_ordered(|ctx, item| println!("{} {}", ctx.batch_offset, item.name))?;

    let input = Editor::open_with_mode(&path, FULL)?;
    let bytes = input.as_bytes().unwrap();
    let active = parser.rows::<Item>("item", bytes)
        .filter(|item| item.active)
        .count()?;
    assert_eq!(active, 1);

    let total = parser.rows::<Item>("item", bytes)
        .map(|item| item.name.len())
        .fold(|| 0usize, |n, _, len| *n += len)
        .reduce(|a, b| a + b)?;
    assert_eq!(total, 9);
    Ok(())
}
```

第一条流水线输出 `0 alpha`。`ctx.batch_offset` 表示当前批次在文件中的起始字节偏移，同批记录共享这个值。后两次内存查询各自解码一次输入。

| 需要的语义 | 入口 |
| --- | --- |
| 按原文顺序输出或更新外部状态 | `for_each_ordered` 按原文顺序调用闭包，写入可能失败时用 `try_for_each_ordered` |
| 独立处理每条记录 | `par_for_each` 或 `try_par_for_each` 允许工作线程并发调用闭包，不保证顺序 |
| 计数或聚合 | `filter(...).count()` 或 `fold(init, step).reduce(merge)` 先局部累积。初值应为单位元，合并操作应满足结合律 |
| 文件开头的元数据 | 消费前调用 `.metadata::<Header>()?`，得到元数据和可继续消费的行 |

选择最终操作时显式声明顺序。`for_each_ordered` 让调用线程按原文顺序执行回调，解码、`filter` 和 `map` 仍可并行。建议把写文件等副作用放在最终回调里。闭包可以捕获只读配置，逐条加锁或修改共享原子变量可能限制并行度。

流式输入的借用只能在回调内使用，元数据需要拥有自己的数据。直接用 `rows` 读取内存时，元数据和结果都可以保留指向原文的引用。当 `[[name]]` 记录带有独立子表或需要自定义 Serde 行为时，在记录类型的 `#[derive(Deserialize, TomlRow)]` 下添加 `#[parallel(serde)]`。

**从 0.1 迁移**时，用 `parser.stream::<Item>("item", editor.reader())` 取代 `Editor::for_each_row_batch` 和回调内的解析循环。只需解析时可以直接传 `std::fs::File::open(path)?`。需要完整文档时继续用 `parse_slice` 或 `parse_str`。

流式输入适用于可选元数据后跟同名顶层表数组记录的文档。第一条记录须在行首使用标准 `[[item]]` 表头。解析器交替使用两个读取窗口，默认每个 8 MiB。元数据与第一个表头、每条记录及其后的注释都应分别放得进窗口。较长时增大 `batch_bytes`。出错时不会回滚已执行的回调，并行回调可能已经处理了后面的记录。[逐行处理基准](benchmarks/readme_zh.md#解码筛选并统计记录)对比了保序消费、无序并行、归约与原来的循环。

## 直接修改文件

```rust
use shiori_edit::{Editor, SaveOptions, quote};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("input.toml");
    std::fs::write(&source, "[[node]]\nname = 'old' # keep\n")?;
    let mut ed = Editor::open(&source)?;
    let index = ed.index(|h, k| h == "[[node]]" && k == "name")?;
    let first = index.get("[[node]]", "name", 0).unwrap();
    assert_eq!(first.line, 2);
    ed.replace(first.value.clone(), quote("new"))?;
    let plan = ed.plan()?;
    plan.save(&source, SaveOptions::default())?;
    assert_eq!(std::fs::read_to_string(source)?, "[[node]]\nname = \"new\" # keep\n");
    Ok(())
}
```

同一键只查一次时用 `find` 即可。已知字节范围可直接提交补丁。编辑路径无需构造对象树，保留未修改内容的空白、注释和转义。默认尝试文件系统写时复制，线程池按位置并行写入变动区间，最后原子替换。变长修改会移动部分或全部后缀。词法索引按原文拼写定位，不检查完整的 TOML 语义。参见[流式编辑、切片和保存边界](https://github.com/ShirabeNetwork/Shiori/blob/main/edit/readme_zh.md)。

## 选择一个主要字段

| 字段属性 | 适用结构 | 快速路径 |
| --- | --- | --- |
| `#[parallel(section)]` → `#[parallel(inline)]` | 表结构体的字段为 `Vec<T>` 或 `Chunks<T>` | `[Rule]` 下的 `rules = [{ ... }, ...]` |
| `#[parallel(rows)]` | `Vec<T>` 或 `Chunks<T>`，元素派生 `TomlRow` | 末尾连续的顶层 `[[routes]]`，字段直接写进结构体 |
| `#[parallel(serde_rows)]` | 同上，元素只需 `Deserialize + Send` | 每块用完整 TOML 语法，可带 `[routes.options]` 子表 |
| `#[parallel(array)]` | `Vec<T>` 或 `Chunks<T>` | 根级数组，只在最外层元素之间分块 |
| `#[parallel(tables)]` | `BTreeMap<String, T>` | 末尾的 `[group.name]` 子表，每个子键只能属于一个分块，冲突时直接报错 |

**从 0.2 迁移**时注意，生成的行和数组解码器遇到不支持的布局或值会直接报错，不会把记录、分块或整个文档交给通用解析器重试。同名表数组必须是文档的最后一项。第一个标准 `[[name]]` 表头须在行首，并放得进强类型文档的首个 MiB 或流式输入的第一个窗口。所选字段之外的元数据仍用 Serde。显式选择 `serde_rows` 和 `tables` 时，每块都使用完整语法，混合布局和键冲突会报错。任意布局的文档可以显式调用 `toml::from_str` 或 `toml::from_slice`。

`TomlRow` 支持 `rename`、`default`、`borrow`、`Option`、布尔、整数、浮点、字符串、日期时间、定长数组和 `Vec`。先按声明顺序匹配，字段乱序或带引号时按键名分派。`[[name]]` 记录需要自定义 Serde 行为时，可在记录类型上标注 `#[parallel(serde)]`，或在根字段上标注 `#[parallel(serde_rows)]`。

## 字符串解码与同步

- 生成的解码器直接处理 [TOML 1.1 的四种字符串](https://toml.io/en/v1.1.0#string)。工作线程借鉴 [cuJSON 的转义引号算法](https://github.com/AutomataLab/cuJSON/blob/master/cujson/parse_standard_json.cu#L692-L750)，用局部位图区分引号和被转义的数据。每次处理 16 字节，向下一组传递一位状态，同一轮完成 Unicode 标量解码和多行续行处理。字面量字符串原样保留反斜杠。
- 表数组和一维字符串数组复用边界检查。工作线程并行提出候选切点，确认后再交付，因此字符串内的伪表头和逗号不会切断值。解码器无需全文件字符位图或逐行同步。保序回调按块协调，无序消费与归约直接在解码循环中执行。
- 目标块大小默认为 256 KiB，可以用 `Parser::default().block_bytes(n)` 调节。STREAM 可在每个窗口内进一步细分任务。各工作线程用 `simdutf8` 验证字节输入。文档前缀必须完整，不能已定义同名数组。对 `[[name]]` 输入，每个记录块都应属于同一个顶层表数组。
- 扫描器将引号位图与分别平移一位和两位的副本求交，识别多行字符串的结束位置。短转义和十六进制数字查表解码，Unicode 标量和多行续行仍需校验。
- 直接解码成功时，`Stats::path` 为 `Path::Direct`，`general_blocks` 为零。直接逐行消费时，`general_rows` 为零。计数不包含所选数组以外的元数据。

## 实测摘要

### Shiori 0.3 · Rule.rules 内联表数组

在 Apple M4 上用 10 个线程，将锁定在内存里的 **64 MiB** 输入解码为连续的 `Vec`，普通字符串耗时 **8.92 ms**，每条都有转义时为 **17.13 ms**。toml-spanner + Rayon 适配器分别用时 22.89 和 23.31 ms。4 线程转义样本上，适配器更快，耗时 32.30 ms，Shiori 为 34.25 ms。两边返回相同的强类型字段。

![普通和逐条转义的内联表数组在 1、4、10 线程下的延迟与用核数](benchmarks/charts/zh/m4-inline.png)

筛选计数时，STREAM 的进程峰值 RSS 分别为 **19.05 和 19.16 MiB**，包含两个 8 MiB 的读取窗口。[筛选延迟与内存](benchmarks/charts/zh/m4-inline-count.png) · [方法、局限和论文](benchmarks/readme_zh.md#rulerules-内联表数组) · [原始数据](benchmarks/m4-inline.txt)

### Shiori 0.2 · Apple M4 逐行消费

10 线程处理 100 MiB 密集样本，解码并筛选计数。预载内存后归约用时 **9.54 ms**。系统文件缓存预热后，8 MiB 窗口的 STREAM 用时 **13.75 ms**，峰值 RSS 为 **19.28 MiB**。改用保序回调后，STREAM 用时 14.62 ms。六种方法均命中 125,765 条记录。

![10 线程筛选计数。流式归约用时 13.75 ms，Vec 循环为 36.79 ms，toml-spanner 的 Rayon 适配器为 50.71 ms。](benchmarks/charts/zh/m4-rows.png)

另一组 10 MiB 样本的每条记录都含转义字符串。保序回调用位图解码耗时 **3.41 ms**，强制每条调用通用解析器耗时 29.57 ms。已知记录长度的 toml-spanner 适配器用时 2.72 ms。[转义专项](benchmarks/charts/zh/m4-escapes.png) · [线程扩展](benchmarks/charts/zh/m4-scale-rows.png) · [方法和原始记录](benchmarks/readme_zh.md#解码筛选并统计记录)

以下早期实验测量完整文档、文件编辑等不同任务，其中 STREAM 解码使用 0.1 的分批读取器。

### 对齐文件加载方式

同一台 netcup 虚拟机，100 MiB 输入，4 线程。整份读取并生成连续 Vec，Shiori FULL 为 82.29 ms，分块 toml-spanner 为 239.58 ms。STREAM 分批消费为 82.01 ms，进程峰值内存中位数 25.60 MiB，FULL 为 236.90 MiB。按路径首次定位 62 处时 STREAM 为 33.10 ms，同一编辑器复用索引时为 0.74 ms，不含保存。

![100 MiB 文件解码。4 线程 FULL 模式下，Shiori 为 82.29 ms，分块 toml-spanner 为 239.58 ms。STREAM 单独分批消费。](benchmarks/charts/zh/modes-decode.png)

[计时边界与基线源码](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/modes_zh.md) · [定位](benchmarks/charts/zh/modes-lookup-4.png) · [保存](benchmarks/charts/zh/modes-save.png)

### netcup · 4 vCPU · 锁页

同一份 100 MiB 密集样本，计时前把输入读入内存并锁页。1 到 4 线程，分块解码从 147.30 降到 49.69 ms，按路径定位从 83.68 降到 25.41 ms。4 线程输出连续 Vec 时，Shiori 用时 66.97 ms，分块 toml-spanner 用时 297.32 ms。

已知修改范围时，生成完整内存输出从 7.72 降到 4.02 ms。锁住源文件缓存页后，ext4 整份保存从 136.21 变为 136.78 ms，增加写入线程没有缩短耗时。该环境未能克隆文件，62 处等长改动合计 852 字节，每次仍需输出完整的 100 MiB。

![锁页输入下 1、2、4 线程的解码延迟。Shiori 使用 4 线程生成连续 Vec 耗时 66.97 ms，保留分块耗时 49.69 ms。](benchmarks/charts/zh/linux-decode.png)

[锁页基准和复现命令](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/linux_zh.md) · [原始测量](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/netcup.txt) · [定位](benchmarks/charts/zh/linux-lookup.png) · [内存输出](benchmarks/charts/zh/linux-output.png) · [文件写入](benchmarks/charts/zh/linux-files.png)

### Apple M4 · 10 核 · 外接 APFS

在 Apple M4 上读取 [SampleTestFiles 的 100 MiB 样本](https://www.sampletestfiles.com/sample-files/toml/100mb/) 的密集版本。627,991 条表数组记录的字段顺序稳定，适合按已知结构直接解码。

- 两边都用 10 线程、输出连续 `Vec` 时，Shiori 为 16.88 ms，基准程序用 Rayon 分块调用 `toml-spanner` 为 42.95 ms，速度相差 2.54 倍。首轮测量中，保留分块的 Shiori 强类型解码由单线程 76.90 ms 降到 10 线程 11.95 ms。
- 不预建索引，按序号定位 62 个名字并生成补丁，Shiori 10 线程用时 10.74 ms，峰值 RSS 为 4.80 MiB。并行词法扫描加 `toml-spanner` 解析命中行为 20.21 ms。固定格式的 Rust 和 C++ 搜索只需 3.49 和 3.96 ms，但两者在含伪表头的合法 TOML 中都选错了记录。
- 含 APFS 差分保存时，Shiori 三次进程中位数为 34.83、43.22、38.91 ms。USB SSD 上的延迟波动明显。
- 完整通用树的成本较高，10 线程用时 378.26 ms。同一份文件的单线程 `toml-spanner` 树为 292.07 ms，C++ `toml++` 树为 748.75 ms。
- 已知范围时，APFS 克隆后修改 62 处仅显式写入 852 字节。10 线程两次测试的中位数为 33.30 和 25.40 ms。强制完整输出时，单线程 C++ `mmap + writev` 在本机更快。
- 用 `rewrite_to` 改写全部 627,991 个名字，含读取和完整文件输出共 2.47 秒，进程峰值 RSS 为 2.58 MiB。

![Apple M4 从 100 MiB 内存输入解码为连续 Vec。10 线程 Shiori 为 16.88 ms，分块 toml-spanner 为 42.95 ms。](benchmarks/charts/zh/m4-decode.png)

[基准方法、线程扩展、内存和跨语言对照](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/readme_zh.md) · [强基线原始测量](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/m4-strong.txt) · [定位](benchmarks/charts/zh/m4-plan.png) · [APFS 保存](benchmarks/charts/zh/m4-save.png) · [线程扩展](benchmarks/charts/zh/m4-scale-decode.png)

## 测试和复现

```sh
cargo test --locked --workspace --release
cargo clippy --locked --workspace --all-targets -- -D warnings
```

测试通过 `toml-test-data` 加载 [toml-test](https://github.com/toml-lang/toml-test) 的 TOML 1.1 测试集。动态文档测试将 218 份合法文档对照 `toml` 的 Serde 解析结果。494 份非法文档对照错误消息和字节范围。提取的 280 个字符串值分别放进 `[[row]]` 和内联表数组，在强类型文档、内存回调和 STREAM 中都走直接解码。测试还穷举了 65,536 种反斜杠位图及各自的两种输入进位。编辑器检查合法文件的 696 个值、起始行和原文保留，非法文件测试原样读出和校验失败时保留旧目标。

运行基准需要额外生成两个样本。样本和第三方 C++ 头文件不随仓库分发。构建和测试都不执行下列脚本。

```sh
./fixtures/generate.sh
./benchmarks/compare.sh strong
```

生成器需要 Node 24 和 curl，跨语言基准另需 Python 3 和 C++20 编译器。脚本会下载并执行第三方生成器和编译第三方头文件。省略 `strong` 可运行全套基准。详见[复现说明](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/readme_zh.md)。

## 许可

Copyright (c) 2026 ShirabeNetwork。采用 [MIT + No Capture 1.1](https://github.com/ShirabeNetwork/Shiori/blob/main/LICENSE)，标识为 `LicenseRef-MITNC-1.1`。这是 [the-shop/mitnc](https://github.com/the-shop/mitnc/tree/v1.1) 发布的源码可用许可证，包含额外使用限制。
