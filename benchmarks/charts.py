# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.3.0"]
# ///
"""Render the published logs as bilingual PNG figures. Run with uv run benchmarks/charts.py."""

import re
from collections import defaultdict
from dataclasses import dataclass
from decimal import ROUND_HALF_UP
from decimal import Decimal as D
from functools import cache
from pathlib import Path
from statistics import median

from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).resolve().parent


@dataclass(frozen=True)
class Result:
    ms: D
    rss: D | None = None
    cores: D | None = None
    p90: D | None = None


def load(filename, shape=None):
    """Keep distinct runs separate, including the two APFS clone experiments."""
    samples = defaultdict(list)
    lines = (HERE / filename).read_text().splitlines()
    second_clone_run = False
    active_shape = None
    for i, line in enumerate(lines):
        if line.startswith("shape="):
            active_shape = line.split()[0].split("=")[1]
        if shape is not None and active_shape != shape:
            continue
        if line.startswith("Second clone run"):
            second_clone_run = True
        match = re.search(r"(\S+) t=(\w+) .*median=([\d.]+)ms .*cpu/wall=([\d.]+)", line)
        if not match:
            continue
        method, threads, ms, cores = match.groups()
        if second_clone_run and method == "auto":
            method = "second-auto"
        if filename == "netcup.txt" and method in ("full", "mmap"):
            method = lines[i - 1].split()[0] + "-" + method
        rss = None
        if peak := re.search(r"peak_kib=(\d+)", line):
            rss = D(peak[1]) / 1024
        elif i + 1 < len(lines) and lines[i + 1].startswith("peak_rss_bytes="):
            rss = D(lines[i + 1].split("=")[1]) / (1024 * 1024)
        samples[method, threads].append(Result(D(ms), rss, D(cores)))

    def get(method, threads):
        runs = sorted(samples[method, str(threads)], key=lambda r: r.ms)
        if not runs:
            raise ValueError(f"{filename}: missing {method} at {threads} threads")
        # In the matched-loading experiment VmHWM and wall time were aggregated
        # independently. Other reports use the process with the median time.
        if filename == "modes-netcup.txt":
            return Result(median(r.ms for r in runs), median(r.rss for r in runs))
        return runs[len(runs) // 2]

    return get


def save_times():
    """Pool the 5 × 11 post-warmup samples. The nearest-rank P90 is sample 50."""
    samples = defaultdict(list)
    series = None
    for line in (HERE / "m4-latency.txt").read_text().splitlines():
        if line.startswith("["):
            series = re.match(r"\[save group=\d+ t=(\d+) ", line)
        elif line.startswith("total_us ") and series:
            samples[int(series[1])].extend(D(x) / 1000 for x in line.split()[1:])
    for threads, values in sorted(samples.items()):
        if len(values) != 55:
            raise ValueError(f"Expected 55 save times for {threads} threads")
        yield threads, Result(median(values), p90=sorted(values)[49])


# The 900-unit layout is rasterized at 2x for high pixel density displays.
W, PAD, STEP = 900, 32, 36
INK, MUTED, GRID = "#15273B", "#4D6073", "#DFE6EB"
TEAL, BLUE, OCHRE = "#007D70", "#617C9D", "#B57A34"


def fmt(number):
    return str(number.quantize(D("0.01"), rounding=ROUND_HALF_UP))


@cache
def font(size, bold, cjk):
    if cjk:
        # macOS and Linux (fonts-noto-cjk).
        faces = [("/System/Library/Fonts/Hiragino Sans GB.ttc", 2 if bold else 0),
                 (f"/usr/share/fonts/opentype/noto/NotoSansCJK-{'Bold' if bold else 'Regular'}.ttc", 2)]
    else:
        style = "Bold" if bold else "Regular"
        faces = [("/System/Library/Fonts/HelveticaNeue.ttc", int(bold)),
                 (f"/usr/share/fonts/truetype/liberation2/LiberationSans-{style}.ttf", 0),
                 (f"/usr/share/fonts/truetype/dejavu/DejaVuSans{'-Bold' if bold else ''}.ttf", 0)]
    for path, index in faces:
        if Path(path).exists():
            return ImageFont.truetype(path, size * 2, index=index)
    raise RuntimeError("Install fonts-liberation2 and fonts-noto-cjk, or use macOS.")


@dataclass(frozen=True)
class Row:
    label: str
    result: Result
    color: str
    threads: int | str | None = None
    speedup: D | None = None


def figure(slug, zh, title, detail, groups, notes, *, metric="rss", threads=False):
    """Each group supplies a label, linear limit in ms, and rows in display order."""
    out = HERE / "charts" / ("zh" if zh else "en")
    out.mkdir(parents=True, exist_ok=True)
    layout = {
        "rss": [("峰值 MiB" if zh else "Peak MiB", 868)],
        "cores": [("用核数" if zh else "Cores", 868)],
        "scaling": [("加速比" if zh else "Speedup", 776), ("用核数" if zh else "Cores", 868)],
        "p90": [("P90 ms", 868)],
    }[metric]
    height = 114 + sum(50 + STEP * len(rows) + 10 for _, _, rows in groups) + 29 + 23 * len(notes)
    img = Image.new("RGB", (W * 2, height * 2), "white")
    draw = ImageDraw.Draw(img)

    def text(x, y, value, size=16, color=INK, bold=False, align="l", width=None):
        value = str(value)
        face = font(size, bold, bool(re.search(r"[\u4e00-\u9fff]", value)))
        left, top, right, bottom = face.getbbox(value)
        if width and right - left > width * 2:
            raise ValueError(f"{slug} label too wide: {value!r} ({(right-left)/2} > {width})")
        x = x * 2 - {"l": left, "m": (left + right) / 2, "r": right}[align]
        draw.text((round(x), round(y * 2 - (top + bottom) / 2)), value, font=face, fill=color)

    def rule(y):
        draw.line((2 * PAD, 2 * y, 2 * (W - PAD), 2 * y), fill=GRID, width=2)

    text(PAD, 30, "SHIORI", 14, TEAL, True)
    draw.line((208, 46, 208, 74), fill="#B3C1CD", width=2)
    text(120, 30, detail, 15, MUTED, width=433)
    text(W - PAD, 30, "中位延迟 · 越短越快" if zh else "Median latency · Shorter is faster",
         15, MUTED, align="r", width=302)
    text(PAD, 75, title, 30, INK, True, width=W - PAD * 2)
    y = 110
    start = 303 if threads else (158 if metric == "p90" else 242)
    end = 580 if metric == "scaling" else 670
    ms_x = end + 91
    for caption, limit, rows in groups:
        rule(y)
        y += 25
        text(PAD, y, caption, 16, INK, True, width=start - PAD - (84 if threads else 20))
        if threads:
            text(start - 26, y, "线程" if zh else "Threads", 14, MUTED, align="r")
        text(ms_x, y, "ms", 15, MUTED, True, "r")
        for heading, x in layout:
            text(x, y, heading, 15, MUTED, True, "r", 92)
        for i in range(5):
            x = start + (end - start) * i / 4
            text(x, y, f"{limit * i / 4:g}", 14, MUTED, align="m")
            draw.line((x * 2, (y + 18) * 2, x * 2, (y + 24 + STEP * len(rows)) * 2),
                      fill=GRID if i else "#A9BBC8", width=2)
        y += 25
        for row in rows:
            at = y + STEP / 2
            r = row.result
            weight = row.color == TEAL and metric not in ("scaling", "p90")
            text(PAD, at, row.label, 16, INK, weight,
                 width=start - PAD - (86 if threads else 20))
            if threads:
                text(start - 26, at, row.threads, 16, MUTED, align="r")
            if not 0 < r.ms <= limit:
                raise ValueError(f"{slug} value outside 0–{limit} ms: {r.ms}")
            pixels = round((end - start) * 2 * float(r.ms) / limit)
            draw.rectangle((start * 2, 2 * at - 14, start * 2 + pixels - 1, 2 * at + 13),
                           fill=row.color)
            text(ms_x, at, fmt(r.ms), 17, TEAL if row.color == TEAL else INK, True, "r", 82)
            extras = {"rss": [r.rss], "cores": [r.cores], "scaling": [row.speedup, r.cores],
                      "p90": [r.p90]}[metric]
            for (heading, x), value in zip(layout, extras):
                suffix = "×" if heading in ("Speedup", "加速比") else ""
                text(x, at, fmt(value) + suffix, 16, MUTED, align="r", width=88)
            y += STEP
        y += 10
    rule(y)
    for note in notes:
        y += 23
        text(PAD, y, note, 15, MUTED, width=W - PAD * 2)
    img.save(out / f"{slug}.png")


def inline_charts(zh):
    def tr(en, cn):
        return cn if zh else en

    samples = [(tr("Plain strings", "普通字符串"), load("m4-inline.txt", "plain")),
               (tr("Escapes in every row", "每条都有转义"), load("m4-inline.txt", "escaped"))]
    device = "Apple M4  ·  64 MiB  ·  Shiori 0.3"
    counts = (1, 4, 10)
    figure("m4-inline", zh, tr("Inline tables in Rule.rules · Decode to Vec", "Rule.rules 内联表数组 · 解码为 Vec"),
           device,
           [(label, 160, [Row(name, get(key, n), color, n) for n in counts
                          for name, key, color in (("Shiori", "vec", TEAL), ("toml-spanner + Rayon", "split", BLUE))])
            for label, get in samples],
           [tr("Both start with locked input. Times include validating UTF-8, merging the blocks and dropping the result.",
               "两边均从锁页内存开始，计时包含 UTF-8 校验、分块合并和结果释放。"),
            tr("The Rayon adapter for toml-spanner assumes one row per line. Cores = process CPU time / elapsed time.",
               "toml-spanner 的 Rayon 适配器依赖每行一条记录。用核数为进程 CPU 时间除以实际耗时。")],
           metric="cores", threads=True)
    figure("m4-inline-count", zh, tr("Inline tables in Rule.rules · Filter and count", "Rule.rules 内联表数组 · 筛选计数"),
           device,
           [(label, 160, [Row(name, get(key, n), color, n) for n in counts
                          for name, key, color in (("FULL", "count", TEAL), ("STREAM", "stream-count", BLUE))])
            for label, get in samples],
           [tr("FULL starts with locked input. STREAM reopens a warm file and reads through 8 MiB windows.",
               "FULL 从锁页内存开始。STREAM 每次重新打开热缓存文件，按 8 MiB 窗口读取。"),
            tr("Peak RSS includes input memory. Both count active rules whose action is allow, without retaining a Vec.",
               "峰值 RSS 包括输入。两种方式都统计已启用且动作为 allow 的规则，无需保存整份 Vec。")],
           threads=True)


def render(zh):
    inline_charts(zh)

    def tr(en, cn):
        return cn if zh else en

    def chart(slug, title, detail, groups, notes, **options):
        figure(slug, zh, title, detail, groups, notes, **options)

    def workers(n):
        return tr(f"{n} thread" + ("s" if n != 1 else ""), f"{n} 线程")

    def scale(get, name, counts, color=TEAL):
        base = get(name, 1).ms
        return [Row(workers(n), get(name, n), color, speedup=base / get(name, n).ms)
                for n in counts]

    net = "netcup  ·  4 vCPU  ·  100 MiB"
    mac = "Apple M4  ·  100 MiB"
    apfs = "Apple M4  ·  USB SSD  ·  APFS  ·  100 MiB"
    records = tr("627,991 records", "627,991 条记录")
    partial = tr("* Literal searches selected the wrong row when a multiline string contained a header.",
                 "* 多行字符串中含有伪表头时，两种固定格式搜索都选错了记录。")
    cpu = tr("Cores = process CPU time divided by wall time. Speedup is relative to one thread.",
             "用核数为进程 CPU 时间除以墙钟时间，加速比以同一实现的单线程耗时为基准。")
    full = tr("FULL · Contiguous Vec", "FULL · 连续 Vec")
    stream = tr("STREAM · Batches", "STREAM · 分批消费")
    vec = tr("Shiori · Vec", "Shiori · 连续 Vec")
    split = "toml-spanner (Rayon)"

    rows = load("m4-rows.txt")
    terminals = [
        ("fold + reduce", "fold", TEAL),
        ("for_each_ordered", "ordered", TEAL),
        ("par_for_each", "par", TEAL),
        ("Vec + for", "vec", BLUE),
        ("Chunks + Rayon", "chunks", BLUE),
        (split, "spanner", BLUE),
    ]
    inputs = [(tr("In memory", "预载内存"), "rows-"), ("STREAM · 8 MiB", "stream-rows-")]
    chart("m4-rows", tr("Decode, filter and count records", "解码、筛选并统计记录"),
          f"{mac}  ·  {workers(10)}", [
              (label, 52, [Row(name, rows(prefix + key, 10), color) for name, key, color in terminals])
              for label, prefix in inputs],
          [tr("All methods found 125,765 matches in 627,991 rows. Only STREAM includes file reads.",
              "共 627,991 条记录，所有实现均命中 125,765 条。仅 STREAM 计入文件读取。"),
           tr("par_for_each uses a shared atomic counter. fold + reduce combines local sums.",
              "par_for_each 每次命中都更新共享原子计数器。fold + reduce 先局部累加，再合并。")])
    chart("m4-scale-rows", tr("Thread scaling · Filter and count", "线程扩展 · 筛选计数"),
          f"{mac}  ·  {records}",
          [(label, 64, scale(rows, prefix + "fold", (1, 4, 10))) for label, prefix in inputs],
          [tr("fold + reduce over typed rows. Only STREAM includes opening and reading the file.",
              "强类型行通过 fold 和 reduce 进行归约。仅 STREAM 计入打开及读取文件的时间。"), cpu],
          metric="scaling")

    escapes = load("m4-escapes.txt")
    ordered = Row("for_each_ordered", escapes("escaped-ordered", 10), TEAL)
    chart("m4-escapes", tr("Decode an escaped string in every row", "每条记录都含转义字符串"),
          f"Apple M4  ·  10 MiB  ·  {workers(10)}", [
              (tr("Sum decoded lengths", "累计解码后的字节数"), 6, [
                  ordered,
                  Row("fold + reduce", escapes("escaped-fold", 10), TEAL),
                  Row("Vec + for", escapes("escaped-vec", 10), BLUE),
                  Row("toml-spanner *", escapes("escaped-spanner", 10), BLUE)]),
              (tr("Ordered callback", "相同的保序回调"), 32, [
                  Row(tr("Direct · bitmap", "直接解码 · 位图"), ordered.result, TEAL),
                  Row(tr("Full parser per row", "逐条调用通用解析器"), escapes("escaped-serde", 10), BLUE)])],
          [tr("The scales differ. The direct path decoded all 194,180 strings without a general parse.",
              "两组横轴刻度不同。直接解码处理了全部 194,180 个字符串，通用解析行数为零。"),
           tr("* toml-spanner uses fixed record widths and borrows decoded strings from local arenas.",
              "* toml-spanner 利用已知的固定记录长度分块，并从块内内存池借用解码后的字符串。")],
          metric="cores")

    lookup = [("Shiori", "batch", TEAL), (tr("toml_parser lexer", "toml_parser 词法"), "lex", BLUE),
              ("Rust memmem *", "memmem", OCHRE), ("C++ OpenMP *", "raw", OCHRE)]

    modes = load("modes-netcup.txt")
    chart("modes-decode", tr("Read and decode a TOML file", "从文件读取并解码 TOML"),
          f"{net}  ·  {records}", [
              (full, 640, [Row(label, modes(key, n), color, n) for n in (4, 1)
                           for label, key, color in [("Shiori", "full-vec", TEAL),
                                                     (split, "full-spanner", BLUE)]]),
              (stream, 640, [Row("Shiori", modes("stream-vec", n), TEAL, n) for n in (4, 1)])],
          [tr("FULL returns one Vec. STREAM reads 8 MiB at a time and releases each batch after use.",
              "FULL 生成完整的 Vec。STREAM 使用 8 MiB 输入窗口，逐批消费并释放结果。"),
           tr("Includes file reads with locked cache pages. Peak memory is the median of three process peaks.",
              "文件缓存页已锁定，计时包含读取。峰值内存取三个进程各自峰值的中位数。")], threads=True)

    def lookup_rows(phase, n):
        return [Row("C++ mmap *" if key == "raw" and phase == "plan" else label,
                    modes(key + "-" + phase, n), color) for label, key, color in lookup]

    for n, limit in [(4, 100), (1, 280)]:
        chart(f"modes-lookup-{n}", tr("Find 62 values by ordinal and key", "按记录序号和键定位 62 个值"),
              f"{net}  ·  {workers(n)}", [
                  (tr("FULL · File read", "FULL · 整份读取"), limit, lookup_rows("full", n)),
                  (tr("STREAM or mmap", "STREAM 或 mmap"), limit, lookup_rows("plan", n)),
                  (tr("Preloaded and locked", "预载并锁页"), limit, lookup_rows("memory", n))],
              [tr("Each run builds a fresh index. Reusing Shiori’s index took ",
                  "图中各轮重新建索引。复用 Shiori 索引时耗时 ") + fmt(modes("batch-reuse", n).ms) +
               tr(" ms. Saves are excluded.", " ms，不含保存。"), partial])

    chart("modes-save", tr("Locate 62 edits and save to ext4", "定位 62 处修改并保存到 ext4"),
          f"{net}  ·  {workers(4)}", [
              (heading, 240, [Row(label, modes(key + "-" + phase, 4), color)
                              for label, key, color in lookup[:3]])
              for heading, phase in [(tr("FULL · File read", "FULL · 整份读取"), "full-save"),
                                     (tr("STREAM · Block reads", "STREAM · 分块读取"), "save")]],
          [tr("All methods wrote 100 MiB for 852 bytes of edits. Includes staging and rename, without fsync.",
              "改动 852 字节，每次都完整写出 100 MiB。包含暂存和重命名，未调用 fsync。"),
           tr("* The literal search missed the intended record in the multiline string test.",
              "* 固定格式搜索在多行字符串含伪表头的测试中选错了记录。")])

    linux = load("netcup.txt")
    pinned = tr("Locked memory", "内存已锁页")
    for slug, title, limit, methods, note in [
        ("decode", tr("Decode from locked memory", "从锁页内存解码 TOML"), 680,
         [(vec, "vec", TEAL), (split, "spanner-split", BLUE), ("Shiori · Chunks", "chunks", TEAL)],
         tr("Both Vec paths include merging and dropping the result. Chunks keeps each block separate.",
            "两个 Vec 方案都计入合并与释放。Chunks 保留分块，省去合并步骤。")),
        ("lookup", tr("Find 62 values in locked memory", "在锁页内存中定位 62 个值"), 260,
         [(label, key + "-memory", color) for label, key, color in lookup], partial),
        ("output", tr("Write 100 MiB into a locked buffer", "向锁页缓冲区写入 100 MiB"), 10,
         [(tr("Shiori · Direct output", "Shiori · 直接填充"), "render", TEAL),
          (tr("Rayon · Copy and patch", "Rayon · 复制后覆盖"), "copy-patch", BLUE)],
         tr("Both paths start with 62 known offsets and reuse the output buffer. The four-thread ranges overlap.",
            "两者都已知 62 处偏移并复用输出缓冲区。两种实现的四线程耗时范围存在重叠。"))]:
        chart("linux-" + slug, title, f"{net}  ·  {pinned}",
              [(label, limit, scale(linux, key, (1, 2, 4), color)) for label, key, color in methods],
              [note, cpu], metric="scaling")

    chart("linux-files", tr("Save a complete file at known offsets", "已知修改位置时的整份保存延迟"),
          f"{net}  ·  Linux", [
              (label, 160, [Row("Shiori", linux(fs + "-full", n), TEAL, n) for n in (1, 2, 4)]
               + [Row("C++ mmap + writev", linux(fs + "-mmap", 1), BLUE, 1)])
              for label, fs in [("ext4", "disk"), ("tmpfs", "tmpfs")]],
          [tr("Locked file cache. Each run writes all 100 MiB, including staging and rename, without fsync.",
              "源文件缓存页已锁定。每次写出 100 MiB，包含暂存和重命名，未调用 fsync。"),
           tr("Shiori edits 852 bytes at 62 known offsets. The C++ baseline runs on one thread.",
              "已知 62 处偏移，替换共 852 字节。C++ 基线为单线程。")], metric="cores", threads=True)

    strong = load("m4-strong.txt")
    first = load("m4-compare.txt")
    batch = load("m4-batch.txt")
    chart("m4-decode", tr("Decode into a contiguous Vec", "解码为连续的 Vec"),
          f"{mac}  ·  {records}", [
              (tr("256 KiB blocks", "256 KiB 分块"), 360,
               [Row(label, strong(key, n), color, n) for n in (10, 4, 1)
                for label, key, color in [("Shiori", "vec", TEAL), (split, "spanner-split", BLUE)]]),
              (tr("Whole document", "整份解析"), 360, [Row("toml-spanner", strong("spanner", 1), BLUE, 1)])],
          [tr("Both decoders start in memory. Times include UTF-8 validation, merging and result destruction.",
              "输入已在内存中，计时包含 UTF-8 校验、合并和结果释放。"),
           tr("The benchmark partitions toml-spanner with Rayon. All 627,991 records matched Serde.",
              "基准程序用 Rayon 并行调度 toml-spanner。全部 627,991 条记录已逐字段对照 Serde。")],
          threads=True)

    for phase, title, zoom, limit, note in [
        ("plan", tr("Locate 62 values and plan patches", "定位 62 个值并生成补丁"), 24, 3000,
         tr("Includes file open and lookup with a fresh index. The chart excludes saving.",
            "包含打开文件和从头定位，无预建索引，不含保存。")),
        ("save", tr("Locate 62 values and save on APFS", "定位 62 个值并在 APFS 上保存"), 60, 3200,
         tr("Includes opening, lookup, cloning, 852 bytes of edits and rename. No fsync.",
            "包含打开文件、定位、克隆、替换 852 字节和重命名，未调用 fsync。"))]:
        methods = [
            ("Shiori", "batch", 10, TEAL),
            ("toml_parser + spanner", "lex", 10, BLUE),
            ("memmem + spanner *", "memmem", 10, OCHRE),
            ("C++ mmap + GCD *", "raw", "auto", OCHRE),
            ("toml-spanner", "spanner", 10, BLUE),
            ("C++ toml++", "toml++", 1 if phase == "plan" else "auto", BLUE),
            ("toml_edit", "toml-edit", 10, BLUE),
        ]
        rows = [Row(label, strong(f"{key}-{phase}", n), color) for label, key, n, color in methods]
        chart("m4-" + phase, title, apfs, [
            (tr("Selective methods", "按需定位 · 局部放大"), zoom, sorted(rows[:4], key=lambda r: r.result.ms)),
            (tr("All seven methods", "全部七种实现"), limit, sorted(rows, key=lambda r: r.result.ms))],
            [note, tr("Selective Rust methods use 10 threads. Full parsers use one. The panels have different scales.",
                      "按需定位的 Rust 实现使用 10 线程，整份解析使用单线程。上下两组横轴刻度不同。"), partial])

    chart("m4-tree", tr("Build and drop a full TOML tree", "构建并释放完整的 TOML 文档树"),
          f"{mac}  ·  {records}", [
              (tr("Generic trees", "通用文档树"), 1000, [
                  Row("toml-spanner", first("spanner-dom", 1), BLUE, 1),
                  Row("Shiori", first("table", 10), TEAL, 10),
                  Row("C++ toml++", first("toml++", 1), BLUE, 1),
                  Row("Shiori", first("table", 1), TEAL, 1)])],
          [tr("Each library uses its own in-memory tree layout. Input loading is excluded.",
              "各库使用各自的内存树结构，计时不含读取文件。")], threads=True)

    chart("m4-writers", tr("APFS save latency by writer count", "不同写入线程数下的 APFS 保存延迟"),
          apfs, [(tr("Writers", "写入线程"), 80,
                  [Row(workers(n), result, TEAL) for n, result in save_times()])],
          [tr("62 known offsets and 852 bytes of edits after cloning. Includes rename, without fsync.",
              "已知 62 处偏移，克隆后替换 852 字节。包含重命名，未调用 fsync。"),
           tr("Bars show the median of 55 samples. The right column reports the 90th percentile.",
              "每档 55 个样本，柱长表示中位延迟，最右列为第 90 百分位。")], metric="p90")

    gcd_ms = fmt(first("clone-gcd", "auto").ms)
    mmap_ms = fmt(first("mmap", 1).ms)
    for slug, get, key, label, limit, device, note in [
        ("decode", first, "chunks", tr("Decode into Chunks", "分块解码到 Chunks"), 80, mac,
         tr("627,991 rows in memory. Includes UTF-8 validation and result destruction. No file read.",
            "在内存中解码 627,991 条记录，包含 UTF-8 校验和结果释放，不含文件读取。")),
        ("lookup", batch, "batch-plan", tr("Find 62 values and plan patches", "定位 62 个值并生成补丁"), 80, apfs,
         tr("Lookup by ordinal and key starts with an empty index. Saving is excluded.",
            "按记录序号和键定位，未预建索引，不含保存。")),
        ("clone", first, "second-auto", tr("Clone the file and apply 62 patches", "克隆文件并应用 62 处补丁"), 100, apfs,
         tr(f"Known offsets. The second clone run changed 852 bytes. C++ GCD took {gcd_ms} ms in this run.",
            f"已知偏移，第二轮 APFS 克隆测试中修改了 852 字节，同轮 C++ GCD 用时 {gcd_ms} ms。")),
        ("rewrite", first, "full", tr("Rewrite the entire 100 MiB file", "完整重写 100 MiB 文件"), 2600, apfs,
         tr(f"Same 62 patches at known offsets, cloning disabled. C++ mmap + writev took {mmap_ms} ms.",
            f"已知相同的 62 处偏移，关闭克隆。单线程 C++ mmap + writev 用时 {mmap_ms} ms。"))]:
        chart("m4-scale-" + slug, tr("Thread scaling · ", "线程扩展 · ") + label, device,
              [(tr("Worker pool", "线程池"), limit, scale(get, key, (1, 2, 4, 6, 8, 10)))],
              [note, cpu], metric="scaling")


if __name__ == "__main__":
    render(zh=False)
    render(zh=True)
