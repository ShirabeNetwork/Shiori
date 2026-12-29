// Standalone C++20 DOM parser and POSIX file-editing baselines.
// The driver supplies a private output directory and ordered, equal-size edits.
#include <toml.hpp>
#include <algorithm>
#include <cerrno>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <memory>
#include <iostream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <system_error>
#include <vector>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/uio.h>
#include <unistd.h>
#ifdef _OPENMP
#include <omp.h>
#endif
#ifdef __APPLE__
#include <sys/clonefile.h>
#include <dispatch/dispatch.h>
#include <atomic>
#endif

namespace fs = std::filesystem;
using Clock = std::chrono::steady_clock;

static void check(bool ok, const char* op) {
    if (!ok) throw std::system_error(errno, std::generic_category(), op);
}

struct Patch {
    size_t start;
    std::string text;
};

static std::vector<Patch> patches(const char* manifest, size_t size) {
    std::ifstream in(manifest);
    std::vector<Patch> out;
    size_t index, begin, end, pos = 0;
    while (in >> index >> begin >> end) {
        if (begin < pos || end > size || end < begin || end - begin < 2)
            throw std::runtime_error("invalid edit");
        out.push_back({begin, "\"" + std::string(end - begin - 2, 'X') + "\""});
        pos = end;
    }
    if (!in.eof() || out.empty()) throw std::runtime_error("invalid manifest");
    return out;
}

static double cpu() {
#ifdef __linux__
    timespec t{};
    check(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t) == 0, "clock_gettime");
    return t.tv_sec + t.tv_nsec * 1e-9;
#else
    rusage r{};
    check(getrusage(RUSAGE_SELF, &r) == 0, "getrusage");
    return r.ru_utime.tv_sec + r.ru_stime.tv_sec +
           (r.ru_utime.tv_usec + r.ru_stime.tv_usec) * 1e-6;
#endif
}

static void write_all(int fd, std::vector<iovec>& slices) {
    size_t i = 0;
    while (i < slices.size()) {
        auto n = writev(fd, slices.data() + i, std::min<size_t>(slices.size() - i, 128));
        if (n < 0 && errno == EINTR) continue;
        check(n > 0, "writev");
        auto left = static_cast<size_t>(n);
        while (i < slices.size() && left >= slices[i].iov_len)
            left -= slices[i++].iov_len;
        if (left) {
            slices[i].iov_base = static_cast<char*>(slices[i].iov_base) + left;
            slices[i].iov_len -= left;
        }
    }
}

#ifdef __APPLE__
struct Writer {
    int fd;
    const std::vector<Patch>& changes;
    std::atomic<int> error{0};

    void patch(const Patch& p) {
        size_t pos = 0;
        while (pos < p.text.size()) {
            const auto n = pwrite(fd, p.text.data() + pos, p.text.size() - pos, p.start + pos);
            if (n < 0 && errno == EINTR) continue;
            if (n <= 0) {
                error.store(n == 0 ? EIO : errno);
                return;
            }
            pos += n;
        }
    }

    static void apply(void* context, size_t i) {
        auto& self = *static_cast<Writer*>(context);
        self.patch(self.changes[i]);
    }
};
#endif

static void edit(const fs::path& input, const fs::path& dest, size_t size,
                 const std::vector<Patch>& changes, bool clone, bool parallel) {
    auto pattern = (dest.parent_path() / "stage-XXXXXX").string();
    auto* staging = mkdtemp(pattern.data());
    check(staging, "mkdtemp");
    auto temp = fs::path(staging) / "output";
    if (clone) {
#ifdef __APPLE__
        check(clonefile(input.c_str(), temp.c_str(), 0) == 0, "clonefile");
        auto fd = open(temp.c_str(), O_WRONLY);
        check(fd >= 0, "open clone");
        Writer writer{fd, changes};
        if (parallel)
            dispatch_apply_f(changes.size(), DISPATCH_APPLY_AUTO, &writer, Writer::apply);
        else
            for (const auto& p : changes) writer.patch(p);
        if (writer.error.load()) throw std::system_error(writer.error.load(), std::generic_category(), "pwrite");
        check(close(fd) == 0, "close");
#else
        throw std::runtime_error("clone baseline requires macOS");
#endif
    } else {
        auto src = open(input.c_str(), O_RDONLY);
        check(src >= 0, "open input");
        auto* m = static_cast<char*>(mmap(nullptr, size, PROT_READ, MAP_PRIVATE, src, 0));
        check(m != MAP_FAILED, "mmap");
        auto fd = open(temp.c_str(), O_WRONLY | O_CREAT | O_EXCL, 0600);
        check(fd >= 0, "open output");
        std::vector<iovec> slices;
        slices.reserve(2 * changes.size() + 1);
        size_t pos = 0;
        for (const auto& p : changes) {
            if (p.start != pos) slices.push_back({m + pos, p.start - pos});
            slices.push_back({const_cast<char*>(p.text.data()), p.text.size()});
            pos = p.start + p.text.size();
        }
        if (pos < size) slices.push_back({m + pos, size - pos});
        write_all(fd, slices);
        check(close(fd) == 0, "close");
        check(munmap(m, size) == 0, "munmap");
        check(close(src) == 0, "close input");
    }
    fs::rename(temp, dest);
    fs::remove(staging);
}

struct Request {
    size_t row;
    std::string value;
};

static std::vector<Request> requests(const char* path) {
    std::ifstream in(path);
    std::vector<Request> queries;
    size_t row;
    std::string text;
    while (in >> row >> text) {
        if ((!queries.empty() && queries.back().row >= row) ||
            text.find_first_not_of('X') != std::string::npos)
            throw std::runtime_error("expected ordered fixture queries");
        queries.push_back({row, text});
    }
    if (!in.eof() || queries.empty()) throw std::runtime_error("invalid queries");
    return queries;
}

static void add(std::vector<Patch>& out, std::string_view input,
                const Request& q, size_t start, size_t end) {
    auto text = "\"" + q.value + "\"";
    if (start >= end || end > input.size() || end - start != text.size() ||
        input[start] != '"' || input[end - 1] != '"' ||
        (!out.empty() && start < out.back().start + out.back().text.size()))
        throw std::runtime_error("unexpected name span");
    out.push_back({start, std::move(text)});
}

static std::vector<Patch> locate_toml(std::string_view data, const std::vector<Request>& queries) {
    auto doc = toml::parse(data);
    auto* rows = doc["record"].as_array();
    if (!rows || rows->size() <= queries.back().row) throw std::runtime_error("missing records");
    std::vector<Patch> out;
    size_t line = 1, start = 0;
    for (const auto& q : queries) {
        // toml++ supplies 1-based lines and code-point columns. The benchmark
        // has ASCII, single-line names. Convert all queries in one forward pass.
        const auto& src = rows->get(q.row)->as_table()->at("name").source();
        if (src.begin.line < line || src.begin.line != src.end.line)
            throw std::runtime_error("expected ordered single-line names");
        while (line < src.begin.line) {
            auto lf = data.find('\n', start);
            if (lf == data.npos) throw std::runtime_error("line out of range");
            start = lf + 1;
            ++line;
        }
        add(out, data, q, start + src.begin.column - 1, start + src.end.column - 1);
    }
    return out;
}

// Fixed-layout text baseline. No handling of TOML quoting, multiline strings,
// comments or equivalent header spellings. Only for the dense LF fixture.
struct MarkerIndex {
    static constexpr size_t block = 512 * 1024;
    static constexpr std::string_view marker = "[[record]]\n";
    std::string_view data;
    std::vector<std::vector<size_t>> offsets;

    static void scan(void* context, size_t i) {
        auto& self = *static_cast<MarkerIndex*>(context);
        auto& found = self.offsets[i];
        const size_t start = i * block;
        // Allow a match to straddle the right boundary. Ownership is by start.
        auto part = self.data.substr(start, block + marker.size() - 1);
        found.reserve(block / 128);
        for (size_t p = 0; (p = part.find(marker, p)) != part.npos; p += marker.size()) {
            if (start + p == 0 || self.data[start + p - 1] == '\n') found.push_back(start + p);
        }
    }
};

static std::vector<Patch> locate_raw(std::string_view data, const std::vector<Request>& queries) {
    MarkerIndex index{data, {}};
    index.offsets.resize((data.size() + index.block - 1) / index.block);
#ifdef __APPLE__
    dispatch_apply_f(index.offsets.size(), DISPATCH_APPLY_AUTO, &index, MarkerIndex::scan);
#else
#ifdef _OPENMP
#pragma omp parallel for schedule(static)
#endif
    for (size_t i = 0; i < index.offsets.size(); ++i) MarkerIndex::scan(&index, i);
#endif
    std::vector<Patch> out;
    size_t first = 0;
    constexpr std::string_view key = "\nname = \"";
    for (const auto& part : index.offsets) {
        while (out.size() < queries.size() && queries[out.size()].row < first + part.size()) {
            const auto& q = queries[out.size()];
            const size_t pos = part[q.row - first];
            const size_t stop = data.find(index.marker, pos + index.marker.size());
            auto row = data.substr(pos, stop - pos);
            auto key_at = row.find(key);
            if (key_at == row.npos) throw std::runtime_error("no name");
            auto begin = key_at + key.size() - 1;
            auto end = row.find('"', begin + 1);
            if (end == row.npos) throw std::runtime_error("unclosed name");
            add(out, data, q, pos + begin, pos + end + 1);
        }
        first += part.size();
    }
    if (out.size() != queries.size()) throw std::runtime_error("record not found");
    return out;
}

static std::vector<Patch> locate(const fs::path& input, size_t size,
                                const std::vector<Request>& queries, bool raw) {
    auto fd = open(input.c_str(), O_RDONLY);
    check(fd >= 0, "open input");
    auto* ptr = static_cast<char*>(mmap(nullptr, size, PROT_READ, MAP_PRIVATE, fd, 0));
    check(ptr != MAP_FAILED, "mmap");
    std::string_view data(ptr, size);
    auto result = raw ? locate_raw(data, queries) : locate_toml(data, queries);
    check(munmap(ptr, size) == 0, "munmap");
    check(close(fd) == 0, "close input");
    return result;
}

int main(int argc, char** argv) try {
    if (argc != 4 && argc != 6) throw std::runtime_error("FILE MODE ROUNDS [PATCHES DEST]");
    fs::path input(argv[1]);
    std::string mode(argv[2]);
    int rounds = std::stoi(argv[3]);
    const bool parse = mode == "toml++";
    const bool memory = mode == "raw-memory";
    const bool full = mode == "raw-full";
    const bool resolve = full || memory || mode == "toml++-plan" || mode == "toml++-save" ||
                         mode == "raw-plan" || mode == "raw-save";
    const bool plan = full || memory || mode.ends_with("-plan");
    const bool raw = mode.starts_with("raw-");
    if (rounds < 1 || (!parse && (argc != 6 || (!resolve && mode != "mmap" && mode != "clone" && mode != "clone-gcd"))))
        throw std::runtime_error("invalid mode or rounds");
    const auto size = fs::file_size(input);
    std::string bytes;
    std::vector<Patch> changes;
    std::vector<Request> queries;
    if (parse || memory) {
        bytes.resize(size);
        std::ifstream in(input, std::ios::binary);
        in.read(bytes.data(), bytes.size());
        if (!in) throw std::runtime_error("input read failed");
        if (memory) {
            queries = requests(argv[4]);
            check(mlock(bytes.data(), bytes.size()) == 0, "mlock");
            std::cout << "locked_kib=" << (size + 1023) / 1024 << " buffers_bytes=" << size << "\n";
        }
    } else if (resolve) {
        queries = requests(argv[4]);
    } else {
        changes = patches(argv[4], size);
    }
    std::vector<std::pair<double, double>> samples;
    size_t count = 0;
    for (int i = 0; i <= rounds; ++i) {
        const auto before = cpu();
        const auto start = Clock::now();
        if (parse) {
            auto doc = toml::parse(std::string_view(bytes));
            auto* rows = doc["record"].as_array();
            if (!rows || rows->empty()) throw std::runtime_error("missing records");
            count = rows->size();
            if (rows->back().as_table()->at("id").value_or<int64_t>(0) != static_cast<int64_t>(count))
                throw std::runtime_error("unexpected record id");
        } else if (full) {
            // Include opening, reading and releasing a fresh contiguous buffer.
            auto data = std::make_unique_for_overwrite<char[]>(size);
            std::ifstream in(input, std::ios::binary);
            if (!in.read(data.get(), size)) throw std::runtime_error("input read failed");
            changes = locate_raw(std::string_view(data.get(), size), queries);
            count = changes.size();
        } else if (resolve) {
            changes = memory ? locate_raw(bytes, queries) : locate(input, size, queries, raw);
            count = changes.size();
            if (!plan) edit(input, argv[5], size, changes, true, true);
        } else {
            edit(input, argv[5], size, changes, mode != "mmap", mode == "clone-gcd");
            count = changes.size();
        }
        const auto elapsed = std::chrono::duration<double>(Clock::now() - start).count();
        if (i) samples.emplace_back(elapsed, (cpu() - before) / elapsed);
    }
    std::sort(samples.begin(), samples.end());
    const auto [sec, cores] = samples[rounds / 2];
    if (plan) {
        std::ofstream out(argv[5]);
        for (size_t i = 0; i < count; ++i) {
            const auto& p = changes[i];
            out << queries[i].row << " " << p.start << " " << p.start + p.text.size() << "\n";
        }
        out.close();
        if (!out) throw std::runtime_error("cannot write plan");
    }
    bool automatic = mode == "clone-gcd" || (resolve && !plan);
#ifdef __APPLE__
    automatic |= raw;
#endif
    std::string threads = automatic ? "auto" : "1";
#if defined(_OPENMP) && !defined(__APPLE__)
    if (raw) threads = std::to_string(omp_get_max_threads());
#endif
#ifdef __linux__
    if (std::getenv("SHIORI_RSS")) {
        std::ifstream status("/proc/self/status");
        std::string line;
        while (std::getline(status, line)) {
            if (line.starts_with("VmHWM:")) {
                std::cout << "peak_kib=" << std::stoull(line.substr(6)) << " ";
                break;
            }
        }
    }
#endif
    std::cout << std::fixed << std::setprecision(3) << mode << " t=" << threads << " n=" << count
              << " bytes=" << size << " rounds=" << rounds << " median=" << sec * 1000
              << "ms min=" << samples.front().first * 1000 << "ms max=" << samples.back().first * 1000
              << "ms cpu/wall=" << std::setprecision(2) << cores;
    if (resolve) {
        size_t written = 0;
        if (!plan) for (const auto& p : changes) written += p.text.size();
        std::cout << " written=" << written << " cloned=" << std::boolalpha << !plan;
    }
    std::cout << "\n";
} catch (const std::exception& e) {
    std::cerr << e.what() << "\n";
    return 1;
}
