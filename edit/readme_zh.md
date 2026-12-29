![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](../assets/shiori.png)

[English](README.md) ｜ **中文**

# shiori-edit

用字节范围读取、切片和修改大文件。输入可以是普通文件、借用的字节切片或自定义的可定位数据源。默认按需读取文件，保留原文件句柄、修改清单、有限的索引和工作缓冲区。编辑无需映射整个文件，也无需 Serde 或文档对象树。可单独使用这个 crate。

```sh
cargo add shiori-edit
```

文件示例使用 `tempfile` 创建临时目录，可通过 `cargo add tempfile` 安装。[API 文档](https://docs.rs/shiori-edit/latest/shiori_edit/) · [并行解析指南](https://github.com/ShirabeNetwork/Shiori/blob/main/readme_zh.md)

## 选择 STREAM 或 FULL

```rust
use shiori_edit::{Document, Editor, FULL, STREAM};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.toml");
    std::fs::write(&path, "[[r]]\nx = 1\n")?;
    let mut doc = Document::open(&path)?.with_mode(STREAM);
    doc.batch_write(|b| b.section("r").at(0).key("x").value::<i32>(2))?;
    let ed = Editor::open_with_mode(&path, FULL)?;
    assert_eq!(ed.as_bytes().unwrap(), b"[[r]]\nx = 2\n");
    Ok(())
}
```

`Editor::open` 和 `Document::open` 默认采用 `STREAM`，从普通文件按需读取。`FULL` 在打开编辑器时读完一次并持有连续缓冲区。`Document` 每批重新打开文件，所以选择 `FULL` 时每批都要重新读入。两者都保留原始文件句柄。加载方式独立于输出策略，`FULL` 也能差分保存，`STREAM` 也能生成整份输出。

`for_each_row_batch(name, limit, visit)` 提供按原始字节顺序的解码输入。回调收到批次起始偏移量和借用切片。`FULL` 或已有连续输入时一次传入全文件。`STREAM` 以 `limit` 字节和一个表头的额外探测空间为界，保留跨批次的残余字节。输入应是元数据后跟同名的 `[[name]]` 顶层记录，使用裸键和标准括号拼写。前缀与首条记录合计、每条后续记录分别都要放得进 `limit`。大块优先用并行定位算法确认切点，遇到多行值中的假表头会重新做词法扫描。普通文档可以直接用 `FULL`。该入口不做整篇 TOML 语义校验，已消费的批次在后续报错时不会回滚。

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

路径每段是一个逻辑键。`section("a.b")` 指一个含点的名字，`section("a").section("b")` 表示两级路径。定位会解码键名并识别普通表、点号键和内联表。已有键只替换值的记号，包括定界符。值中的内部注释属于被替换范围。新增键跟随原文所在的表或内联表，缺失的普通表可自动创建。以原文件前 4096 字节中首次换行为新增行选择 CRLF 或 LF，未检测到时用 LF。

### 命令式写法与依赖

```rust
use shiori_edit::{Batch, Date, Editor};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("records.toml");
    std::fs::write(&path, "[[record]]\nname='A'\n[[record]]\nname='B'\n")?;

    let mut changes = Batch::new();
    changes.set::<Date>(&["meta", "date"], "1970-1-1");
    changes.section("record").at(1).key("name").value::<String>("C");
    let mut editor = Editor::open(&path)?;
    editor.stage(changes)?;
    let plan = editor.plan()?;
    let mut preview = vec![];
    plan.write_to(&mut preview)?;
    assert!(std::str::from_utf8(&preview)?.contains("name='C'"));
    Ok(())
}
```

- 可以在不同线程独立构造 `Batch`，用 `extend` 按选定顺序合并。`Document::apply(batch)` 与 `batch_write` 使用同一个规划器。要预览或另存时，使用 `Editor::stage(batch)` 或 `Editor::batch(|b| …)`，再取 `plan()`。
- 一批命令都相对于提交前的原文定位。重复目标、把同一路径同时当值和表、漏写表数组序号或指定不存在的行都会返回错误。先前提交的补丁不会改变本批的查找坐标。需要依据上次写入的结果计算新值时，先提交再重新读取。
- 新增到同一位置的键按命令顺序合并。同一缺失表只生成一次表头。需要在同一位置插入的高层命令放到同一批。低层原始字节补丁仍可用 `replace`、`insert`、`splice`。
- `section("record").at(1)` 指第二个 `[[record]]`，缺少某个键不会改变计数。嵌套表数组的序号相对于当前父元素。`at` 不适用于 `record = [{...}]` 形式的内联数组。批量接口按需进入内联表，最多下降 64 层。
- 原值不超过 4 KiB 时，规划器比较选中标量的语义，尽量保留等价的引号、日期和数字拼写。例如写入整数 16 会保留原来的 `0x10`。所有命中都无变化时不替换文件。更长的值直接用新的文字替换，避免为了比较而读入巨大字符串。
- 批量编辑假设源文件符合 TOML 语法。它检查路径冲突与词法结构，不提供全文件的语义验证。需要先校验输出再发布时用 `Editor::batch` 搭配 `Plan::save_checked`。

### 并行定位

针对单一顶层表数组的稀疏操作，输入达到 1 MiB 时尝试按约 512 KiB 分块。每个任务一次取得块内容及两端的表头探测区间，邻块共享 8 KiB 的重叠范围。流式读取复用工作缓冲区，全量模式直接借用原文。每轮最多处理 256 块，按块计算行号前缀。

每块从第一行起每 16 条表数组记录保留一个候选偏移。合并时略过间距过小的记录，达到 65,536 个位置后按序号保留隔项、加倍间距。64 位环境下常驻位置表最多约 1 MiB，工作缓冲区和本批请求另算。未命中目标的普通标量和简单数组不产生逐字段事件。遇到转义、注释、多行值或复杂键，当前块重走词法扫描。若切点在多行字符串内部，或存在嵌套表数组及混合布局，放弃推测结果，按文档顺序重新定位。

同一 `Editor` 的 `clear()` 只清除待提交补丁，后续查询可以复用原始快照的索引。同一 `Document` 在成功替换已有值后，按实际保留的原文片段平移表头偏移。新增键、表布局变化或检测到外部替换时丢弃索引。文件身份、长度和时间戳检查无法防止并发写入，请保持独占修改。该索引不持久化到磁盘。

## 按原文拼写修改

```rust
use shiori_edit::{Editor, SaveOptions, quote};
use std::fs;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.toml");
    fs::write(&path, "[[node]]\nname = 'old'  # keep\n")?;

    let mut ed = Editor::open(&path)?;
    let span = ed.find("[[node]]", "name", 0)?.unwrap();
    ed.replace(span, quote("A \"quoted\" name"))?;
    let plan = ed.plan()?;
    let mut preview = vec![];
    plan.write_slice(0..plan.len().min(64), &mut preview)?;
    assert!(preview.ends_with(b"  # keep\n"));

    let stats = plan.save(&path, SaveOptions::default())?;
    assert_eq!(stats.output_bytes, fs::metadata(&path)?.len());
    assert_eq!(fs::read(path)?, preview);
    Ok(())
}
```

- `find(header, key, occurrence)` 遇到目标就返回，序号从 0 开始。根级表头传空字符串。表头包含方括号。表头和键匹配原文拼写，忽略外侧空白，保留引号、点号及内部空白。它不会把 `"a"` 和 `a` 当成同一种拼写。
- `scan` 顺序报告赋值，`value` 是完整值的字节范围，包含字符串的定界符或数组的括号，排除行尾空白和注释。对数组和内联表只报告整个值。多行字符串中的伪表头不会单独匹配。扫描窗口 128 KiB，单个键或表头最多 64 KiB，嵌套上限 1024 层。
- `rewrite` 一次扫描选中多处修改。返回 `None` 保留原值，`Some(text)` 表示替换为原始 TOML 片段。字符串值可用 `quote` 转义。扫描失败时不会添加这批修改。
- 词法扫描用于定位，无法检测所有非法转义、类型错误、重复键或表冲突。原始字节操作可处理损坏或不完整的文件。需要强制合法 TOML 时可用 `save_checked` 对临时文件做只读校验，失败会保留原目标。校验器的内存成本由调用方决定。

## 重复定位和按行修改

一次性操作优先用 `find` 或 `rewrite`。如果要反复查同一份文件，可以一次扫描构造可选的哈希索引。两种索引都使用原文件坐标。修改前面的内容不会让后面的补丁错位。替换源文件后要重新建立索引。

```rust
use shiori_edit::{Editor, SaveOptions, quote};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.toml");
    std::fs::write(&path, "[[node]]\nname = 'a'\n[[node]]\nname = 'b'\n")?;
    let mut ed = Editor::open(&path)?;
    let names = ed.index(|header, key| header == "[[node]]" && key == "name")?;
    let second = names.get("[[node]]", "name", 1).unwrap();
    assert_eq!(second.line, 4);
    ed.replace(second.value.clone(), quote("changed"))?;
    ed.plan()?.save(&path, SaveOptions::default())?;
    assert_eq!(std::fs::read_to_string(path)?, "[[node]]\nname = 'a'\n[[node]]\nname = \"changed\"\n");
    Ok(())
}
```

- `index` 仅保存选定的表头和键。每种拼写保存一次，出现序号从 0 开始。哈希表命中后直接访问连续的位置列表。`locations` 返回该键在文档中的所有匹配位置。每个位置含三个 `u64`，存放起始行号、值的起点和终点。内存还包括容器容量和键名。
- `index_lines` 返回 `HashMap<u64, Range<u64>>`。例如 `let lines = ed.index_lines(|a| matches!(a.line, 20 | 300))?;` 只保存第 20、300 行上的赋值。取出 `lines.get(&20)` 后可将对应范围交给 `replace`。行号从 1 开始，空行、注释和多行值的续行都不会产生可修改条目。
- 两种索引的首次构建都需要顺序扫描全文。命中后的期望查找时间为常数，不含首次读取、排序和文件保存。若手里已经有原始字节范围，直接 `replace` 即可。

## 原文坐标与输出坐标

`replace`、`insert`、`delete` 和 `splice` 使用原文件的半开字节范围。所有位置均为 `u64`。同一位置的多次插入按提交顺序保留，排在该位置的替换之前。重叠修改在 `plan()` 时返回错误。`splice` 可以引用原文件任意范围，包含与被替换区重叠的范围。调用方自行选择 UTF-8 和 TOML 边界。

`Editor::read_at` 读原文。`Plan::read_at`、`write_slice` 和 `slice` 使用修改后的坐标。定位时二分查找片段，无需读取前缀。`slice` 返回从零开始计数的新计划，支持继续切片和并行保存。`segments()` 可遍历输出区间和对应的原文件引用或替换字节。

```rust
use shiori_edit::{Editor, SaveOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("in.toml");
    std::fs::write(&path, "x = 10\ny = 20\n")?;
    let mut ed = Editor::open(&path)?;
    ed.splice(11..13, 4..6)?;
    ed.insert(0, "# edited\n")?;
    let plan = ed.plan()?;
    let tail = plan.slice(plan.len()-7..plan.len())?;
    let out = dir.path().join("tail.toml");
    tail.save(&out, SaveOptions::default())?;
    assert_eq!(std::fs::read(out)?, b"y = 10\n");
    Ok(())
}
```

## 独立的输入和输出

文件和内存共用定位、切片和规划算法，保留 `std` 与 Rayon。已有完整输入时，可以直接借用字节切片。简单记录的并行扫描会直接访问借用的窗口。下面把结果写入调用方的独立缓冲区，工作线程直接填充互不重叠的目标区间。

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

- 自定义输入实现 `ReadAt`，提供固定的 `source_len` 和并发安全的 `read_exact_at`。可通过 `as_bytes` 提供相同内容的连续视图，通过 `unchanged` 检查快照是否仍有效。调用方负责在编辑期间保持内容稳定。
- `write_into` 要求输出切片恰好为 `plan.len()` 字节。普通流用 `write_to`。支持按偏移并行写入的目标实现 `WriteAt`，预先设置长度后用 `write_parallel(&target, block_bytes)`。标准库的 `File` 已实现该接口，打开时禁用追加模式。
- 只有目标已经是原始输入的**独立副本**，且已调整到输出长度时，才能用 `write_delta`。它跳过原位置不变的复制区间。已有副本由调用方提供，因此 `SaveStats::cloned` 为 `false`。用空目标或原始输入本身会破坏结果。
- 上述输出接口发生错误时，可能已经写入部分区间。调用方管理暂存与发布。需要自动克隆、暂存和原子重命名时，继续使用 `Editor::open` 生成的计划和 `save`，或 `Document::batch_write`。

## 稀疏修改与密集改写

文件保存使用当前 Rayon 池。先在目标目录下私有的临时目录中生成输出。文件系统支持写时复制时，克隆原文件，只显式写入修改内容及位置发生偏移的区段。增删长度抵消后，重新对齐的后缀可再次复用。开头插入一字节也可能导致整个后缀重写。无法克隆或指定 `clone_unchanged: false` 时，按块生成完整文件。各任务写互不重叠的输出位置，结束后一次重命名。默认块大小 512 KiB，可调范围为 1 字节至 64 MiB。`written_bytes` 统计显式写入的逻辑字节，底层实际写盘量还受文件系统和缓存影响。

计划占用的内存随修改数和替换文本增长，另有每个工作线程最多一个块大小的缓冲区。`write_to` 和 `write_slice` 可按顺序输出到独立的 `Write` 流。若几乎每行都要改，直接使用 `rewrite_to`，一次只保留当前替换和三个 128 KiB 窗口，不积累计划。该入口要求编辑清单为空。下面以写入管道为例。

```rust
use shiori_edit::{Editor, quote};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("rows.toml");
    std::fs::write(&path, "[[node]]\nname = 'old'\n".repeat(100))?;
    let ed = Editor::open(path)?;
    let count = ed.rewrite_to(std::io::sink(), |a| {
        (a.header == "[[node]]" && a.key == "name").then(|| quote("new"))
    })?;
    assert_eq!(count, 100);
    Ok(())
}
```

## 保存边界

- 原地保存请调用 `plan.save(source_path, options)`，完成后重新打开文件。流式输出必须使用独立的接收端，失败时可能已经输出前缀。
- 调用方负责避免并发修改原文件和目标。元数据检查只能发现部分外部变更。拒绝把符号链接作为保存目标。Unix 会保留目标的普通权限位，新文件取原文件的普通权限位。所有者、硬链接、ACL 和扩展属性没有保留保证。
- 默认不调用 `fsync`。`sync_file: true` 会在重命名前同步文件，需要掉电恢复保证时还需考虑目标目录的持久化。原子替换的保证取决于目标文件系统。

## 许可

Copyright (c) 2026 ShirabeNetwork。采用 [MIT + No Capture 1.1](https://github.com/ShirabeNetwork/Shiori/blob/main/LICENSE)，标识为 `LicenseRef-MITNC-1.1`。这是 [the-shop/mitnc](https://github.com/the-shop/mitnc/tree/v1.1) 发布的源码可用许可证，包含额外使用限制。
