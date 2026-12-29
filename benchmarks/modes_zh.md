[English](modes.md) ｜ **中文**

# 同一种加载方式下比较 Shiori 和基线

[逐进程结果](modes-netcup.txt) · [复现脚本](modes.py) · [加载 API](../edit/readme_zh.md)

在 netcup 4 vCPU 虚拟机上重测同一份 100 MiB 密集样本，包含 627,991 条记录。文件组每轮从打开文件开始，父进程在计时前锁定源文件缓存页。常驻组在每个进程内读完整份输入并锁页，计时不含读取。数据反映热缓存下的实际程序开销，不能用来预测冷盘读取时间。

**按结果选模式。** 要得到可长期借用原文的完整 Vec，用 FULL。要逐批消费同类表数组或只改几个位置，先用默认 STREAM。反复编辑同一份文档时，保留同一个 `Document` 或 `Editor` 才能复用索引。

## 原有对照实际读了什么

| 对照 | 原有输入路径 | 能回答的问题 |
| --- | --- | --- |
| [Shiori 与 toml-spanner 强类型解码](../examples/throughput.rs) | 两边在计时前都做 `fs::read`，都从完整字节切片解码 | 已有完整输入时的解析、合并和释放开销 |
| [分块 toml-spanner](../examples/spanner/mod.rs) | 基准程序用 Rayon 切分驻留输入，分别调用 [toml-spanner 1.0.3 的 parse](https://docs.rs/toml-spanner/1.0.3/toml_spanner/fn.parse.html)，保留各块的 arena | 给定固定表头时并行解码到连续 Vec。加载策略来自适配器 |
| [Rust 按需定位](../examples/locate.rs) | 文件组的 Shiori、toml_parser 与 memmem 均按位置读取，后两者按约 512 KiB 分块并为每条记录保留位置 | 块内扫描方式、索引密度与命中处理的综合开销。memmem 组也有搬运成本 |
| [整份解析定位](../examples/locate.rs) | toml-spanner 和 toml_edit 的文件组都读入完整字节并建树 | 需要整篇解析时提取值范围的成本 |
| [C++ 固定排版搜索与 toml++ 定位](baseline.cpp) | 原文件组用 `mmap` 映射完整文件，搜索或解析通过视图访问。强制整份读入是此次新增的 `raw-full` 路径 | 映射可以避免显式复制到独立输入缓冲区。它和顺序读完整份文件的开销不同 |

这里的 Rust memmem 与 C++ 文本搜索是专门编写的固定排版对照。没有证据表明它们代表通用 TOML 解析器的性能上限。不同方法都能在本样本上找对目标，但在[多行字符串里插入同名伪表头](probe.py)后，这两种搜索均选中了前一条记录，Shiori 和词法对照都选对了。

## 读取并解码

![100 MiB 文件解码。4 线程 FULL 模式下，Shiori 为 82.29 ms，分块 toml-spanner 为 239.58 ms。STREAM 单独分批消费。](charts/zh/modes-decode.png)

每轮都打开同一份文件。两种 FULL 共用 `Editor::open_with_mode(path, FULL)`，都产生一个连续 Vec，包含 UTF-8 处理、解码、合并与释放。目标块均为 256 KiB。STREAM 使用 8 MiB 输入窗口，每批内部仍然并行解码，消费后释放这一批的 Vec。该模式的输出生命周期不同，不能用它替代完整 Vec 的速度对比。

| 方式 | 1 线程 ms | 4 线程 ms | 4 线程进程中位数范围 ms | 4 线程峰值 MiB |
| --- | ---: | ---: | ---: | ---: |
| Shiori FULL | 177.20 | 82.29 | 80.40–85.76 | 236.90 |
| 分块 toml-spanner FULL | 602.55 | 239.58 | 220.71–243.13 | 569.84 |
| Shiori STREAM，分批消费 | 237.44 | 82.01 | 78.02–100.51 | 25.60 |

4 线程同为 FULL 时，Shiori 的速度约为分块 toml-spanner 的 **2.91 倍**。STREAM 的 3 个进程峰值中最高为 37.00 MiB，表中给出峰值的中位数。单线程 STREAM 还要证明跨批次边界，耗时更长。四线程时两种 Shiori 模式的耗时范围重叠。

## 首次定位 62 个值

![4 线程定位 62 处。Shiori 整份读取用时 50.89 ms，分块读取 33.10 ms，预载锁页 27.15 ms。](charts/zh/modes-lookup-4.png)

传给程序的只有序号和新值，原文位置由独立的[样本脚本](workload.py)保留。包括定位和生成补丁，不写目标文件。每一轮都重新建索引。表中为 4 线程结果，单位为 ms。

| 实现 | FULL 含加载 | STREAM 含读取 | 常驻输入 | FULL 峰值 MiB | STREAM 峰值 MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shiori | 50.89 | 33.10 | 27.15 | 102.63 | 6.33 |
| toml_parser 词法 + 命中行解析 | 93.51 | 70.27 | 66.64 | 105.38 | 9.34 |
| Rust memmem + 命中行解析 | 27.69 | 7.64 | 3.62 | 106.09 | 9.49 |
| C++ OpenMP 固定文本搜索 | 30.44 | — | 4.40 | 108.99 | — |

- Rust 三项共用输入适配器、补丁规划器和输出后端。FULL 每轮读入一次原文，所有块直接借用原文。C++ FULL 每轮用独立缓冲区和 `ifstream::read`。C++ 的映射路径用时 8.56 ms。它映射整份输入，因此表中 STREAM 一栏留空。
- 已经锁入内存时，Shiori 仍比 memmem 多用约 23.53 ms。即使去掉文件搬运，纯文本搜索仍更快。两者做的工作不同，Shiori 需要判断候选块的引号、分隔符和结构，遇到歧义还要恢复完整的词法扫描。该测试没有分别测量各个步骤的贡献。
- 整份建树的 toml-spanner 在单线程 FULL 下为 1325.28 ms，峰值 704.29 MiB。其任务和分块强类型解码不同。
- 文件组锁住的是内核文件页，子进程仍执行文件读取。常驻组直接借用计时前锁住的进程缓冲区。两列分别测量，不能直接相减得到复制耗时。

### 同一份输入下的单线程定位

![单线程定位 62 处。Shiori 整份读取用时 117.94 ms，分块读取 97.22 ms，预载锁页 88.26 ms。](charts/zh/modes-lookup-1.png)

### STREAM 的首次与后续操作

借鉴按块搜索的读取方式，把一个任务的两端探测区和中间数据合在一次读取中。相邻任务只重叠 8 KiB，工作缓冲区由多个任务复用。每块初始每 16 条记录取一个位置。合并后的常驻索引最多保留 65,536 个位置，达到上限后降低密度。

| STREAM 定位 | 1 线程 ms | 4 线程 ms | 4 线程进程中位数范围 ms |
| --- | ---: | ---: | ---: |
| 改动前，首次 | 108.46 | 33.66 | 29.11–38.71 |
| 本次，首次 | 97.22 | 33.10 | 28.11–37.54 |
| 同一编辑器复用稀疏索引 | 0.84 | 0.74 | 0.72–0.99 |

两次实验中，新旧 STREAM 首次定位的相对快慢发生反转，4 线程首次性能没有稳定优势。复用组预热时建立索引，每轮调用 `clear()` 后再按序号和键查找，含选中区间的重读与补丁生成，不含保存或索引平移。实际 `Document` 提交时，已有值的变长替换可按输出片段平移表头，新增键或检测到外部替换时丢弃索引。[多轮测试](../edit/tests/modes.rs)将各轮结果与重新从头规划的结果对照，也检查新的目标序号能够复用同一索引。

## 定位并保存

![4 线程定位并保存到 ext4。Shiori FULL 用时 188.43 ms，STREAM 用时 169.80 ms。](charts/zh/modes-save.png)

三种 Rust 实现共用 `Plan::save`，从打开源文件开始到临时文件原子重命名完成。改动 62 处、共 852 字节。此次 ext4 没有克隆文件，各组每次都写出 100 MiB，不调用 fsync。4 线程，每组 1 个进程预热后计时 5 轮，保留全部原文与预期替换的核对在计时之外。此组仅作文件系统对照。

| 方式 | FULL ms | STREAM ms |
| --- | ---: | ---: |
| Shiori | 188.43 | 169.80 |
| toml_parser 词法 + 命中行解析 | 239.20 | 211.31 |
| Rust memmem + 命中行解析 | 145.76 | 124.38 |

## 统计与复现

沿用[锁页测试环境](linux_zh.md)，Rust 1.95.0 release，GCC 12.2.0，x86-64-v3。锁页失败会停止实验。解码测试每项 3 个独立进程，定位测试运行两组，每组每项 3 个独立进程。各组轮换线程数和方法的运行顺序。每个进程预热 1 轮，解码计时 7 轮，按需定位 9 轮，整份建树定位 3 轮。延迟为进程中位数的中位数，内存为各进程自行读取的 Linux VmHWM 的中位数。峰值包含分配器、线程、输入、结果和预热。

C++ 短任务有个别轮次的 CPU 时间与墙钟时间比值超过 4。第二组换用进程 CPU 时钟后仍有异常。原始记录保留这两组数据。此处比较单调时钟测得的墙钟耗时和内存，不用这些短时间比值推断用核数。解码的输出在 Apple M4 上对照整份 Serde 参考结果，在 netcup 上对照分段 Serde 参考结果，均覆盖全部字段和记录。

先按[Linux 构建命令](linux_zh.md)准备样本、Rust 示例和启用 OpenMP 的 C++ 对照。若需重测旧版，可用 `--previous PATH` 指向本次改动前的 `locate` 可执行文件。以下命令使用当前版本，不需要旧版。

```sh
src=fixtures/local/records-100m.toml
python3 -B benchmarks/modes.py "$src" --decode --rounds 7
python3 -B benchmarks/modes.py "$src" --rounds 9
python3 -B benchmarks/modes.py "$src" --rounds 9
python3 -B benchmarks/modes.py "$src" --save --threads 4 --rounds 5 --repeats 1
```

[原始记录](modes-netcup.txt)中 `batch` 表示 Shiori，`lex` 表示词法对照，`raw` 表示 C++。Rust 的 `-plan` 是 STREAM，C++ 的 `raw-plan` 是 mmap。`-memory` 是预载并锁页，`-full` 是每轮重新全量加载，`-reuse` 专测热索引。保存时 `-save` 和 `-full-save` 分别使用 STREAM 和 FULL。
