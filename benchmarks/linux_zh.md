[English](linux.md) ｜ **中文**

# netcup 上的锁页基准

[全部进程的原始结果](netcup.txt) · [运行脚本](linux.py) · [M4 与 APFS 对照](readme_zh.md)

同一份 100 MiB TOML，627,991 条 `[[record]]`。只看锁入内存的输入，从 1 到 4 线程，Shiori 分块解码加速 **2.96 倍**，连续 Vec 解码 **2.70 倍**，稀疏定位 **3.29 倍**，生成完整内存输出 **1.92 倍**。把已知位置的补丁写成完整文件时，ext4 的 1 线程和 4 线程中位耗时几乎相同。

## 纯内存算法

每个进程在计时前读完整份文件并锁页，线程池已启动。计时包含调度、并行计算、分配与释放算法所需的临时数据。解码还包括构造和释放返回值。文件打开、初次读取、锁页、线程池创建和外部正确性对照都在计时之外。每个实现和线程数组合启动 3 个独立进程，轮换运行顺序。每个进程先预热 1 轮，再计时 11 轮。表中为 3 个进程中位数的中位数，单位均为毫秒。用核数为对应轮次的进程 CPU 时间除以墙钟时间。加速比为同一行的 1 线程延迟除以 4 线程延迟，效率为加速比除以 4。

### 解码全部字段

![锁页输入下 1、2、4 线程的解码延迟。Shiori 使用 4 线程生成连续 Vec 耗时 66.97 ms，保留分块耗时 49.69 ms。](charts/zh/linux-decode.png)

| 实现与输出 | 1 线程 | 2 线程 | 4 线程 | 4 线程用核数 | 加速比 | 效率 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Shiori 连续 Vec | 180.523 | 110.420 | 66.971 | 3.06 | 2.70× | 67% |
| toml-spanner 分块后合并为 Vec | 652.340 | 417.161 | 297.323 | 3.22 | 2.19× | 55% |
| Shiori 保留 Chunks | 147.298 | 94.283 | 49.692 | 3.58 | 2.96× | 74% |

[解码程序](../examples/throughput.rs)与 [toml-spanner 1.0.3 的 Rayon 适配器](../examples/spanner/mod.rs)均使用 256 KiB 目标块、借用字符串和有序结果。两种 Vec 路径都包括 UTF-8 处理与合并。基线适配器借助这份样本固定的 LF 表头切块。Shiori 走 399 块直接解码路径。4 线程同为 Vec 时，两者中位耗时之比为 4.44。保留 Chunks 可以按块消费，省去合并。

4 线程 Vec 的三次进程中位数落在 62.435–70.249 ms，toml-spanner 为 230.555–417.869 ms。单轮波动更大，Shiori Vec 在一个进程内从 59.814 到 130.080 ms。锁住输入后仍有波动，无法归因于外接盘。这里没有单独测量虚拟机调度、内存带宽、分配器或各处同步等待的贡献。

### 按路径定位 62 处

![锁页内存稀疏定位，Shiori 从 1 线程的 83.68 ms 降至 4 线程的 25.41 ms。](charts/zh/linux-lookup.png)

每个实现只得到目标记录序号和新名字。无预建索引，计时到生成补丁为止。输入为借用切片，所有方案都能直接访问扫描窗口。结果由独立的[样本脚本](workload.py)按字节范围核对。

| 实现 | 1 线程 | 2 线程 | 4 线程 | 4 线程用核数 | 加速比 | 效率 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Shiori 批量路径 | 83.682 | 44.464 | 25.414 | 3.66 | 3.29× | 82% |
| toml_parser 词法 + 命中行解析 | 246.984 | 117.199 | 62.349 | 3.95 | 3.96× | 99% |
| Rust memmem + 命中行解析 | 8.289 | 5.116 | 3.225 | 3.58 | 2.57× | 64% |
| C++ OpenMP 固定文本搜索 | 10.523 | 8.100 | 4.513 | 3.81 | 2.33× | 58% |

[Shiori 的定位](../edit/src/batch/parallel.rs)检查候选块的词法边界，遇到歧义时回退，假设源文件本身合法。两个 [Rust 对照](../examples/locate.rs)用固定的表头拼写和候选切点，再用 toml-spanner 解析被选中的记录。[C++](baseline.cpp) 直接搜索固定的表头和键值排版。4 线程时 Shiori 的耗时是词法对照的约 41%。两种纯文本搜索更快，但在[多行字符串含伪表头的测试](probe.py)中都选中了前一条记录，Shiori 和词法对照均正确。纯文本搜索的速度只适用于能保证格式的输入。

### 已知偏移，生成完整的内存输出

![4 线程写入 100 MiB 内存，直接填充耗时 4.02 ms，先复制再覆盖耗时 4.93 ms。](charts/zh/linux-output.png)

| 实现 | 1 线程 | 2 线程 | 4 线程 | 4 线程用核数 | 加速比 | 效率 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Shiori 按计划直接填充 | 7.722 | 6.013 | 4.017 | 3.79 | 1.92× | 48% |
| Rayon 并行复制后覆盖 | 8.151 | 6.119 | 4.932 | 3.00 | 1.65× | 41% |

[输出程序](../examples/render.rs)预先准备 62 处等长修改和独立的 100 MiB 目标，输入和输出都锁页。两边每轮都以 512 KiB 为单位写出完整结果，计时后检查所有保留区间及新值。基线先并行复制，再按已知位置覆盖 852 字节。Shiori 的 `Plan::write_into` 也能处理移动和变长片段。两边 4 线程进程中位数范围分别为 3.468–4.249 和 3.605–5.409 ms，区间重叠。用核数接近 4 也没有获得 4 倍加速，仅凭这组数据不能认定已达到内存带宽上限。

## 文件系统对照

![锁定文件缓存后按已知偏移整份写入。增加线程降低了 tmpfs 延迟，ext4 耗时变化很小。](charts/zh/linux-files.png)

同一台虚拟机上，父进程用共享映射锁住 ext4 和 tmpfs 各一份输入。子进程仍执行文件操作。每个配置单独预热 1 轮，定位测 11 轮，写文件测 7 轮，取中位数。两套文件系统实际均未克隆，保存包含在目标目录暂存、生成完整 100 MiB 文件和重命名。默认不调用 `fsync`。

| 任务 | 线程 | ext4 ms | tmpfs ms |
| --- | ---: | ---: | ---: |
| Shiori 只定位 | 1 | 106.420 | 99.544 |
| Shiori 只定位 | 2 | 54.073 | 55.833 |
| Shiori 只定位 | 4 | 32.261 | 29.996 |
| Shiori 已知偏移，完整输出 | 1 | 136.206 | 80.307 |
| Shiori 已知偏移，完整输出 | 2 | 135.612 | 62.513 |
| Shiori 已知偏移，完整输出 | 4 | 136.775 | 57.820 |
| C++ mmap + writev 已知偏移，完整输出 | 1 | 155.356 | 70.382 |
| Shiori 定位并保存 | 4 | 151.548 | 94.328 |
| Shiori 定位并保存，重命名前同步文件 | 4 | 167.037 | — |

- 文件系统对保存的影响远大于对热缓存定位的影响。4 线程从 ext4 读取并定位耗时 32.261 ms，借用内存为 25.414 ms。已知偏移时，ext4 增加写入线程没有缩短耗时，tmpfs 从 80.307 降至 57.820 ms。后续可以单独调节写入并发度，优先减少完整输出的次数。
- [原先的 M4 外接 APFS 实验](m4-compare.txt)中，同样强制整份写入时 1 和 4 线程为 2465.694 和 2373.226 ms，C++ 为 1712.505 ms。CPU、操作系统、缓存和存储路径同时变化，无法单独量出 USB 盘的影响。APFS 克隆路径只显式写入 852 字节，应单列。
- 默认保存包含系统缓存的影响，耗时无法换算成物理磁盘吞吐。同步组只调用文件的 `sync_all`，未同步父目录，参见 [Linux fsync 说明](https://man7.org/linux/man-pages/man2/fsync.2.html)。各项独立计时，不能直接相减推算阶段耗时。

## 环境和复现

netcup KVM，Debian 12，4 vCPU，来宾系统显示 AMD EPYC 9634，约 8 GiB 内存，未配置交换空间，不绑核。来宾系统显示虚拟块设备，无法确认物理盘型或宿主机换页情况。Rust 1.95.0 release，目标 x86-64-v3，C++20 GCC 12.2.0。

Rust 基准在创建工作线程前用 [mlockall(MCL_CURRENT)](https://man7.org/linux/man-pages/man2/mlock.2.html) 锁定当前映射，检查 `VmLck` 并输出 KiB。后续动态分配不在锁页范围内。C++ 用 `mlock` 锁住输入缓冲区，报告输入的 KiB 数。锁页失败会停止实验。文件系统组由父进程同时锁住 200 MiB 文件页。运行前检查 `ulimit -l`，本次为 1,016,156 KiB。锁页保证的是来宾系统内存驻留，CPU 缓存和调度仍会变化。

在本地 M4 上用 `verify` 对照了整份 `toml::from_slice`。netcup 上整份参考解析超过此次为核对进程设置的 2.8125 GiB 虚拟内存限制，改用 `verify-windowed`，按约 4 MiB 的完整记录区间调用同一 Serde 参考实现。各候选解码器都接收原始完整输入。两次均逐字段对照了文档元数据和全部 627,991 条记录。核对独立于性能测试。

在支持 x86-64-v3 的 Linux 上，从仓库根目录执行以下命令。生成样本需要 Node 24，第三方头文件由构建基准时下载。只测锁页算法可仅运行 `--suite memory`，也可选 `decode`、`locate` 或 `render`。文件组要求源文件目录可写，且与 `--tmpfs` 所在文件系统不同。

```sh
./fixtures/generate.sh
mkdir -p target/benchdeps
curl -fsSL https://raw.githubusercontent.com/marzer/tomlplusplus/v3.5.2/toml.hpp -o target/benchdeps/toml.hpp
c++ -O3 -march=x86-64-v3 -std=c++20 -DNDEBUG -fopenmp -Itarget/benchdeps benchmarks/baseline.cpp -o target/benchdeps/baseline
RUSTFLAGS="-Ctarget-cpu=x86-64-v3" cargo build --locked --release --example throughput --example locate --example render --example patch
src=fixtures/local/records-100m.toml
SHIORI_MLOCK=1 target/release/examples/throughput "$src" verify-windowed 4
SHIORI_MLOCK=1 OMP_NUM_THREADS=4 OMP_DYNAMIC=FALSE python3 -B benchmarks/probe.py target/release/examples/locate target/benchdeps/baseline --memory
python3 -B benchmarks/linux.py "$src" --suite memory
python3 -B benchmarks/linux.py "$src" --suite files --tmpfs /dev/shm
```
