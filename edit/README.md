# shiori-edit

用字节范围读取、切片和修改大文件。输入是可定位的普通文件。编辑器保留原文件句柄、修改清单以及固定大小的读写缓冲区。它不映射整个文件，也不依赖 Serde 或文档对象树。可单独使用这个 crate。

## 按 TOML 键修改

```rust
use shiori_edit::{Editor, SaveOptions, quote};
use std::fs;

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
# Ok::<(), std::io::Error>(())
```

- `find(header, key, occurrence)` 遇到目标就返回，序号从 0 开始。根级表头传空字符串。表头包含方括号。表头和键匹配原文拼写，忽略外侧空白，保留引号、点号及内部空白。它不会把 `"a"` 和 `a` 当成同一种拼写。
- `scan` 顺序报告赋值，`value` 是完整值的字节范围，包含字符串的定界符或数组的括号，排除行尾空白和注释。对数组和内联表只报告整个值。多行字符串中的伪表头不会单独匹配。扫描窗口 128 KiB，单个键或表头最多 64 KiB，嵌套上限 1024 层。
- `rewrite` 一次扫描选中多处修改。返回 `None` 保留原值，`Some(text)` 表示替换为原始 TOML 片段。字符串值可用 `quote` 转义。扫描失败时不会添加这批修改。
- 词法扫描用于定位，无法检测所有非法转义、类型错误、重复键或表冲突。原始字节操作可处理损坏或不完整的文件。需要强制合法 TOML 时可用 `save_checked` 对临时文件做只读校验，失败会保留原目标。校验器的内存成本由调用方决定。

## 重复定位和按行修改

一次性操作优先用 `find` 或 `rewrite`。如果要反复查同一份文件，可以一次扫描构造可选的哈希索引。两种索引都使用原文件坐标。修改前面的内容不会让后面的补丁错位。替换源文件后要重新建立索引。

```rust
use shiori_edit::{Editor, SaveOptions, quote};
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
# Ok::<(), std::io::Error>(())
```

- `index` 仅保存选定的表头和键。每种拼写保存一次，出现序号从 0 开始。哈希表命中后直接访问连续的位置列表。`locations` 返回该键在文档中的所有匹配位置。每个位置含三个 `u64`，存放起始行号、值的起点和终点。内存还包括容器容量和键名。
- `index_lines` 返回 `HashMap<u64, Range<u64>>`。例如 `let lines = ed.index_lines(|a| matches!(a.line, 20 | 300))?;` 只保存第 20、300 行上的赋值。取出 `lines.get(&20)` 后可将对应范围交给 `replace`。行号从 1 开始，空行、注释和多行值的续行都不会产生可修改条目。
- 两种索引的首次构建都需要顺序扫描全文。命中后的期望查找时间为常数，不含首次读取、排序和文件保存。若手里已经有原始字节范围，直接 `replace` 即可。

## 原文坐标与输出坐标

`replace`、`insert`、`delete` 和 `splice` 使用原文件的半开字节范围。所有位置均为 `u64`。同一位置的多次插入按提交顺序保留，排在该位置的替换之前。重叠修改在 `plan()` 时返回错误。`splice` 可以引用原文件任意范围，包含与被替换区重叠的范围。调用方自行选择 UTF-8 和 TOML 边界。

`Editor::read_at` 读原文。`Plan::read_at`、`write_slice` 和 `slice` 使用修改后的坐标。定位时二分查找片段，无需读取前缀。`slice` 返回从零开始计数的新计划，支持继续切片和并行保存。`segments()` 可遍历输出区间和对应的原文件引用或替换字节。

```rust
use shiori_edit::{Editor, SaveOptions};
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
# Ok::<(), std::io::Error>(())
```

## 稀疏修改与密集改写

文件保存使用当前 Rayon 池。先在目标目录下私有的临时目录中生成输出。文件系统支持写时复制时，克隆原文件，只显式写入修改内容及位置发生偏移的区段。增删长度抵消后，重新对齐的后缀可再次复用。开头插入一字节也可能导致整个后缀重写。无法克隆或指定 `clone_unchanged: false` 时，按块生成完整文件。各任务写互不重叠的输出位置，结束后一次重命名。默认块大小 512 KiB，可调范围为 1 字节至 64 MiB。`written_bytes` 统计显式写入的逻辑字节，底层实际写盘量还受文件系统和缓存影响。

计划占用的内存随修改数和替换文本增长，另有每个工作线程最多一个块大小的缓冲区。`write_to` 和 `write_slice` 可按顺序输出到独立的 `Write` 流。若几乎每行都要改，直接使用 `rewrite_to`，一次只保留当前替换和三个 128 KiB 窗口，不积累计划。该入口要求编辑清单为空。下面以写入管道为例。

```rust
use shiori_edit::{Editor, quote};
let dir = tempfile::tempdir()?;
let path = dir.path().join("rows.toml");
std::fs::write(&path, "[[node]]\nname = 'old'\n".repeat(100))?;
let ed = Editor::open(path)?;
let count = ed.rewrite_to(std::io::sink(), |a| {
    (a.header == "[[node]]" && a.key == "name").then(|| quote("new"))
})?;
assert_eq!(count, 100);
# Ok::<(), std::io::Error>(())
```

## 保存边界

- 原地保存请调用 `plan.save(source_path, options)`，完成后重新打开文件。流式输出必须使用独立的接收端，失败时可能已经输出前缀。
- 调用方负责避免并发修改原文件和目标。元数据检查只能发现部分外部变更。拒绝把符号链接作为保存目标。Unix 会保留目标的普通权限位，新文件取原文件的普通权限位。所有者、硬链接、ACL 和扩展属性没有保留保证。
- 默认不调用 `fsync`。`sync_file: true` 会在重命名前同步文件，需要掉电恢复保证时还需考虑目标目录的持久化。原子替换的保证取决于目标文件系统。
