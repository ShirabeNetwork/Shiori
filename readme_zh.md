![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](assets/shiori.png)

[English](README.md) ｜ **中文**

# Shiori

面向大型 TOML 的 Rust 解析器和编辑器。可以直接把记录并行解码到 Rust 结构体，也可以只改几个值，保留其余字节、注释和排版。解析和编辑可独立使用，都在 CPU 上运行。三个 crate 均禁止本地 `unsafe` 代码。

## 安装

```toml
[dependencies]
par-toml = "0.1"
serde = { version = "1", features = ["derive"] }
shiori-edit = "0.1"
```

只做解析时添加 [`par-toml`](https://crates.io/crates/par-toml) 和 Serde 即可。[派生宏](https://crates.io/crates/par-toml-derive)已由 `par-toml` 导出。只做编辑时单独添加 [`shiori-edit`](https://crates.io/crates/shiori-edit) 即可。文件示例用 `tempfile` 创建临时目录，可用 `cargo add tempfile` 安装。

[解析 API](https://docs.rs/par-toml/latest/par_toml/) · [编辑 API](https://docs.rs/shiori-edit/latest/shiori_edit/) · [跑分图](#实测摘要) · [基准与复现](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/readme_zh.md)

| 使用场景 | 入口 | 输入和内存 |
| --- | --- | --- |
| 批量写入逻辑路径 | `Document::batch_write` 或 `Batch::set` | 只为本批目标建立路径索引，同一表数组的稀疏修改可并行定位 |
| 只改几处文本或导出一段 | [`shiori-edit`](https://github.com/ShirabeNetwork/Shiori/blob/main/edit/readme_zh.md) 的 `Editor` 与 `Plan` | 文件按需读取，保存补丁和有限的工作缓冲区 |
| 借用内存或自定义存储 | `Editor::from_source`、`Plan::write_into`、`write_parallel`、`write_delta` | `ReadAt` 接入快照，输出到切片或并发的 `WriteAt` 目标 |
| 反复查找记录或按行修改 | `Editor::index`、`index_lines` | 只为选中的键或行保留字节范围 |
| 几乎每条都要改 | `Editor::rewrite_to` | 顺序流式输出，只缓存当前替换和固定大小的窗口 |
| 读取强类型数据 | `par-toml` 和 `par-toml-derive` | 从内存中的 `&[u8]` 或 `&str` 并行解码到 Rust 结构 |
| 显式请求动态文档树 | `par_toml::Table` 或 `Value` | 构造完整的通用结果，需预留相应内存 |

## 从字节直接解码

```rust
use par_toml::{Chunks, Parser, TomlDecode, TomlRow};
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

可以把 `Chunks<Route<'a>>` 换成 `Vec<Route<'a>>`。前者保留各块的分配，按原文顺序迭代，后者会在返回前合并成一段连续内存。无转义字符串可以借用原文。需要解码转义时用 `String`。

只需要结果时用 `par_toml::from_str::<Config>(text)` 或 `par_toml::from_slice::<Config>(bytes)`。没有固定结构时可用 `par_toml::Table` 或 `par_toml::Value`，由通用 TOML 语法解析各块。自定义线程数时用 `rayon::ThreadPoolBuilder` 建立可复用的线程池，在 `pool.install` 中调用解析器。库不会改全局线程池。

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

`shiori-edit` 提供文件适配器，`par-toml` 仍直接解码借用的字节。两种模式使用同一个编辑规划器，输出时都保留文件克隆、差分写入和原子重命名。

- `STREAM` 是默认值。编辑按需分块读，适合文件远大于内存、稀疏修改或者多轮操作。强类型消费可按完整的表数组记录分批解码。
- `FULL` 在打开时读完整份输入。可以用 `editor.as_bytes()` 借用整份数据，保留跨记录的引用或解析任意文档布局。已有字节切片时直接用 `Editor::from_source(bytes)` 或 `Parser::parse_slice`，无需再复制一次。

```rust
use par_toml::{Parser, TomlDecode, TomlRow};
use serde::Deserialize;
use shiori_edit::{Editor, STREAM, FULL};

#[derive(Deserialize, TomlRow)]
struct Item<'a> {
    name: &'a str,
}

#[derive(Deserialize, TomlDecode)]
struct Items<'a> {
    #[serde(borrow)]
    #[parallel(rows)]
    item: Vec<Item<'a>>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.toml");
    std::fs::write(&path, "[[item]]\nname = 'alpha'\n[[item]]\nname = 'beta'\n")?;
    let parser = Parser::default();
    let input = Editor::open_with_mode(&path, STREAM)?;
    input.for_each_row_batch("item", 8 * 1024 * 1024, |offset, bytes| {
        let (items, _) = parser.parse_slice::<Items>(bytes).map_err(std::io::Error::other)?;
        for item in items.item {
            println!("{offset} {}", item.name);
        }
        Ok(())
    })?;

    let input = Editor::open_with_mode(&path, FULL)?;
    let (all, _) = parser.parse_slice::<Items>(input.as_bytes().unwrap())?;
    assert_eq!(all.item.len(), 2);
    Ok(())
}
```

每个批次内用 Rayon 解码，回调按原文顺序消费。借用的结果只能在回调内使用。文件开头的元数据仅出现在第一个批次，必要时根据 `offset == 0` 选择不同的结构体。输入能放入窗口时一次交给解码器。需要分批时，文件末尾应是同名顶层表数组，前缀加首条记录和每一条独立记录都要放得进上限。无法找到完整记录边界时返回错误，已经执行的回调不会回滚。详见[加载方式和公平对照](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/modes_zh.md)。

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
| `#[parallel(rows)]` | `Vec<T>` 或 `Chunks<T>`，元素派生 `TomlRow` | 末尾连续的顶层 `[[routes]]`，字段直接写进结构体 |
| `#[parallel(serde_rows)]` | 同上，元素只需 `Deserialize + Send` | 每块用完整 TOML 语法，可带 `[routes.options]` 子表 |
| `#[parallel(array)]` | `Vec<T>` 或 `Chunks<T>` | 末尾的根级数组，可单行或多行，按逗号分块 |
| `#[parallel(tables)]` | `BTreeMap<String, T>` | 末尾的 `[group.name]` 子表，按子键合并，碰撞时回退 |

首版每个根结构指定一个大字段。其前的元数据用 Serde 解码，探测窗口为 1 MiB。表头以行首、裸键和标准括号拼写匹配。其他布局、多个根键交错、超长跨块值等可能回到整份 `toml::from_slice` 或 `toml::from_str`，耗时和峰值内存会相应增加。没有对任意 100 MiB 输入作延迟保证。

`TomlRow` 支持具名字段、裸键、`rename`、`default`、`borrow`、`Option`、布尔、常用整数、浮点、`&str`、`String`、本地日期、定长数组和 `Vec`。常见的 `key = value` 按声明顺序直接匹配，字段乱序时使用静态分派。转义、非常规数值、嵌套表或其他语法交给块内的通用解析器。需要自定义 Serde 行为时选 `serde_rows`。由于边界失败可能触发重试，自定义反序列化逻辑应避免外部副作用。

## 同步和边界

- 每个任务按自己的编号计算左右两个候选切点。相邻任务重复一次有界查找，得到同一个切点。常规路径只在最后收集一次有序结果，无全文件结构索引、逐行任务、逐行锁或原子计数。Rayon 内部仍有任务调度与合并同步。
- 目标块大小默认为 256 KiB，小于两个目标块时直接在当前线程执行。可用 `Parser::default().block_bytes(n)` 调节。字节入口在块内使用 simdutf8 验证，边界搜索使用 memchr。
- 候选表头必须有完整的前缀和完整的块。每个数据块只允许同一个顶层表数组，前缀不能已定义同名键。纯注释块也检查控制字符。普通表禁止跨块重开父表，有重叠子树就交由整份解析器处理。
- 数组切点保留前一个元素的逗号。每块独立检查元素与分隔符。带注释的数组体交给通用解析器。多行字符串中的伪表头、字符串内部的逗号都可能造成局部失败，此时会丢弃相邻块的推测结果再合并解析。全文件最多八次局部重试。
- `Stats.path` 标记 `Direct`、`BlockParser`、`Tables` 或 `Reference`。`blocks` 和 `general_blocks` 表示最终采用的分块数与其中走通用语法的块数。整份回退保留原始错误位置。

## 实测摘要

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

测试通过 `toml-test-data` 加载 [toml-test](https://github.com/toml-lang/toml-test) 的 TOML 1.1 测试集。218 份合法文档对照 `toml` 的 Serde 解析结果。494 份非法文档对照错误消息和字节范围。另把 280 个原始字符串值嵌入强类型行，覆盖复杂转义和不同的分块边界。编辑器检查合法文件的 696 个值、起始行和原文保留，非法文件测试原样读出和校验失败时保留旧目标。

运行基准需要额外生成两个样本。样本和第三方 C++ 头文件不随仓库分发。构建和测试都不执行下列脚本。

```sh
./fixtures/generate.sh
./benchmarks/compare.sh strong
```

生成器需要 Node 24 和 curl，跨语言基准另需 Python 3 和 C++20 编译器。脚本会下载并执行第三方生成器和编译第三方头文件。省略 `strong` 可运行全套基准。详见[复现说明](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/readme_zh.md)。

## 许可

Copyright (c) 2026 ShirabeNetwork。采用 [MIT + No Capture 1.1](https://github.com/ShirabeNetwork/Shiori/blob/main/LICENSE)，标识为 `LicenseRef-MITNC-1.1`。这是 [the-shop/mitnc](https://github.com/the-shop/mitnc/tree/v1.1) 发布的源码可用许可证，包含额外使用限制。
