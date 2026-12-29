// Standalone C++20 DOM parser and POSIX file-editing baselines.
// The driver supplies a private output directory and ordered, equal-size edits.
#include <toml.hpp>
#include <algorithm>
#include <cerrno>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <iomanip>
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
    rusage r{};
    check(getrusage(RUSAGE_SELF, &r) == 0, "getrusage");
    return r.ru_utime.tv_sec + r.ru_stime.tv_sec +
           (r.ru_utime.tv_usec + r.ru_stime.tv_usec) * 1e-6;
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

int main(int argc, char** argv) try {
    if (argc != 4 && argc != 6) throw std::runtime_error("FILE MODE ROUNDS [PATCHES DEST]");
    fs::path input(argv[1]);
    std::string mode(argv[2]);
    int rounds = std::stoi(argv[3]);
    const bool parse = mode == "toml++";
    if (rounds < 1 || (!parse && (argc != 6 || (mode != "mmap" && mode != "clone" && mode != "clone-gcd"))))
        throw std::runtime_error("invalid mode or rounds");
    const auto size = fs::file_size(input);
    std::string bytes;
    std::vector<Patch> changes;
    if (parse) {
        bytes.resize(size);
        std::ifstream in(input, std::ios::binary);
        in.read(bytes.data(), bytes.size());
        if (!in) throw std::runtime_error("input read failed");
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
        } else {
            edit(input, argv[5], size, changes, mode != "mmap", mode == "clone-gcd");
            count = changes.size();
        }
        const auto elapsed = std::chrono::duration<double>(Clock::now() - start).count();
        if (i) samples.emplace_back(elapsed, (cpu() - before) / elapsed);
    }
    std::sort(samples.begin(), samples.end());
    const auto [sec, cores] = samples[rounds / 2];
    std::cout << std::fixed << std::setprecision(3) << mode << (mode == "clone-gcd" ? " t=auto n=" : " t=1 n=") << count
              << " bytes=" << size << " rounds=" << rounds << " median=" << sec * 1000
              << "ms cpu/wall=" << std::setprecision(2) << cores << "\n";
} catch (const std::exception& e) {
    std::cerr << e.what() << "\n";
    return 1;
}
