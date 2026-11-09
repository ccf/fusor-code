# Index spike: DuckDB and tree-sitter on musl

Decision record for M0 Task 20. The question: should M1 ship the "minimal index", which extracts symbols with tree-sitter and stores them in DuckDB, or ship grep-only search and defer the index? Fusor ships static binaries for Linux (musl) and macOS, so the index has to build and run well on both.

**Decision: M1 ships grep only. The index is deferred.** The reasons are at the end, after the measurements.

## Method

I wrote a throwaway prototype outside the repo, a single Rust binary with three commands:

- `index ROOT DB` walks the tree with the `ignore` crate, which honours `.gitignore`. It parses every file in the eight languages on all cores and keeps definition nodes: functions, methods, classes, structs, enums, traits, interfaces, type aliases, modules and namespaces. It then bulk-loads two DuckDB tables, `symbols(name, kind, path, line)` and `files(path, mtime)`, with DuckDB's appender, and checkpoints.
- `reindex ROOT DB FILE` deletes one file's rows and re-inserts them in one transaction. This is the incremental path after an edit.
- `lookup DB exact|prefix NAME` opens the database read-only and runs `name = ?` or `starts_with(name, ?)`. It reports the open time and the p50 and p95 latency over repeated queries on one connection.

Cargo features split the binary into four variants, so each library's share of the size can be measured: `base` (directory walk only), `ts` (tree-sitter and the grammars), `db` (DuckDB only) and `full`. The release profile uses thin LTO, 16 codegen units and stripped symbols.

**Test repo:** `django/django` at commit `6a8248f13fe7b51c4414eeaf3554a666464b2636` (2026-11-09), shallow clone. It has 7,045 files, of which 3,052 are in the indexed languages (Python and JavaScript), and 74 MB on disk. The index holds 50,415 symbols. The repo is nearly all Python, so the C++ and TypeScript grammars add size here but parse no files.

**Baseline:** ripgrep run as a process over the whole repo, with a definition regex covering the eight languages:
`\b(def|class|fn|struct|enum|trait|type|interface|func|function|const|let|var)\s+NAME\b`. Prefix lookups use `NAME\w*` in place of `NAME\b`. I also counted a plain word search (`rg -w NAME`), which is what an agent tends to run first. Each ripgrep figure is the median of 20 runs with a warm page cache.

**Lookups:** exact `get_object_or_404`, `QuerySet` and `as_sql`; prefix `get_obj` and `test_` (18k results). In-process figures are the median and p95 of 200 queries on one open connection. Process figures are the median of 20 runs of the whole binary: start, open, one query, exit.

**Platforms:**

| Platform | Machine | Toolchain | Notes |
|---|---|---|---|
| macOS aarch64 | Apple M4 Max, 16 cores, 64 GB, macOS 27.0.1 | Rust 1.99.1, Apple clang 21 | Native. ripgrep 15.2.0 |
| Linux aarch64-musl | Same Mac, Docker Desktop 29.1.3 Linux VM, 16 vCPU | Built on a glibc host (Ubuntu 22.04) with a musl cross toolchain: GCC 12.4, musl 1.2.5, Rust 1.95.0 (`ghcr.io/rust-cross/rust-musl-cross:aarch64-musl`) | Run natively in Alpine 3.24 (arm64). Repo copied into the container filesystem, not bind-mounted. ripgrep 15.1.0 |
| Linux x86_64-musl | Same VM | Cross-compiled the same way: GCC 12.4, Rust 1.96.1 (`…:x86_64-musl`) | Smoke-tested only, under x86_64 emulation. Its timings are not comparable and are not used |

All timings come from one machine. Treat them as relative, not as a benchmark.

## Versions

| Crate | Version | Licence |
|---|---|---|
| `duckdb` (`default-features = false`, `bundled`) | 1.20000.1 (DuckDB v2.0.0) | MIT |
| `libduckdb-sys` | 1.20000.1 | MIT |
| `tree-sitter` | 0.27.2 | MIT |
| `tree-sitter-rust` | 0.24.2 | MIT |
| `tree-sitter-python` | 0.25.0 | MIT |
| `tree-sitter-typescript` (TS and TSX) | 0.23.2 | MIT |
| `tree-sitter-javascript` | 0.25.0 | MIT |
| `tree-sitter-go` | 0.25.0 | MIT |
| `tree-sitter-java` | 0.23.5 | MIT |
| `tree-sitter-c` | 0.24.2 | MIT |
| `tree-sitter-cpp` | 0.23.4 | MIT |
| `ignore` | 0.4.34 | Unlicense OR MIT |
| `mimalloc` / `libmimalloc-sys` (musl fix, see Risks) | 0.1.52 / 0.1.49 | MIT |

The grammars use tree-sitter's stable language ABI. The older grammar crates (0.23.x) load in tree-sitter 0.27 with no shim. DuckDB 2.0 brings Arrow 60 (`arrow` and its sub-crates) as a mandatory dependency, so the full graph has 179 crates in the lockfile.

## Measurements

### Binary size

Release build, thin LTO, stripped. Sizes in MB (10^6 bytes).

| Variant | macOS aarch64 | aarch64-musl | x86_64-musl |
|---|---|---|---|
| base (walk only) | 1.6 | 1.6 | 1.9 |
| + tree-sitter and 8 grammars | 11.8 | 11.8 | 12.3 |
| + DuckDB only | 45.7 | 41.9 | 48.9 |
| full (both) | **57.2** | **53.3** | **60.8** |
| full, gzip -9 / xz -9 | 17.1 / 10.2 | 17.7 / 11.3 | not measured |

DuckDB adds 40 to 47 MB and the grammars about 10 MB. Static archive sizes on macOS, before linking, show where the grammar bytes go: C++ 3.5 MB, TypeScript and TSX 2.9 MB, Rust 1.1 MB, C 0.6 MB, Python 0.5 MB, JavaScript 0.4 MB, Java 0.4 MB, Go 0.2 MB, tree-sitter core 0.3 MB. The mimalloc override adds 0.08 MB.

### Build time

Clean release build of each variant into an empty target directory, with crates already downloaded. Seconds of wall-clock time.

| Variant | macOS aarch64 (clang) | aarch64-musl (GCC, VM) | x86_64-musl (GCC, VM, cross) |
|---|---|---|---|
| base | 4 | 4 | 4 |
| + tree-sitter and 8 grammars | 7 | 8 | 7 |
| + DuckDB only | 98 | 292 | 188 |
| full | 120 | 296 | 290 |

Nearly all of the cost is compiling DuckDB's amalgamated C++ in `libduckdb-sys`'s build script. It reruns on every clean build and on any change to the C++ flags, and caches like any other crate otherwise. The grammars cost a few seconds. On the musl targets, DuckDB alone adds 3 to 5 minutes per target to a clean CI build.

### Index build and incremental re-index (django, 3,052 files, 50,415 symbols)

| | macOS aarch64 | aarch64-musl, musl's malloc | aarch64-musl, mimalloc for Rust and tree-sitter only | aarch64-musl, mimalloc replacing `malloc` |
|---|---|---|---|---|
| Full index, 16 threads (median of 5) | **361 ms** (342–744) | 72 s (38–140 s) | 20.7 s | **416 ms** (371–458) |
| of which walk / parse | 82 / 293 ms | 88 ms / 68 s | 26 ms / 20.6 s | 35 / 248 ms |
| Full index, 1 thread | not measured | 1.7 s | 1.6 s | not measured |
| Full index, 4 threads | not measured | 1.7 s | 0.86 s | 0.53 s |
| Re-index one file (`django/db/models/query.py`, 189 symbols), in-process / whole process | **20 / 33 ms** | not measured | not measured | **95 / 97 ms** |
| Database size | 1.6 MB | 1.6 MB | 1.6 MB | 1.6 MB |

The macOS build uses the system allocator; no allocator change was needed there. All builds produced the same 3,052 files and 50,415 symbols, including the x86_64 build under emulation. A lookup after a re-index finds the added symbol. Adding a DuckDB ART index on `name` grew the database to 3.9 MB and made the build slower. Lookups were already under a millisecond without it, so the index is not worth having.

### Symbol lookup against ripgrep

Medians in milliseconds. "In-process" means a query on a connection that is already open. "Process" means start, open, query and exit.

**macOS aarch64**

| Query | Index hits | Index in-process p50 / p95 | Index process | ripgrep definition-regex hits | ripgrep p50 / p95 | `rg -w` hits |
|---|---|---|---|---|---|---|
| exact `get_object_or_404` | 1 | 0.73 / 0.84 | 25.2 | 1 | 146 / 171 | 59 |
| exact `QuerySet` | 1 | 0.72 / 0.77 | 24.3 | 1 | 144 / 175 | 1,456 |
| exact `as_sql` | 111 | 0.79 / 0.97 | 25.6 | 115 | 218 / 366 | 390 |
| prefix `get_obj` | 18 | 0.83 / 0.99 | 25.9 | 22 | 349 / 362 | not run |
| prefix `test_` | 18,421 | 4.5 / 4.7 | 31.0 | 18,497 | 147 / 283 | not run |

**aarch64-musl (mimalloc override build)**

| Query | Index hits | Index in-process p50 / p95 | Index process | ripgrep definition-regex hits | ripgrep p50 / p95 |
|---|---|---|---|---|---|
| exact `get_object_or_404` | 1 | 0.81 / 1.16 | 14.0 | 1 | 35.4 / 37.7 |
| exact `QuerySet` | 1 | 0.87 / 1.48 | 13.4 | 1 | 33.2 / 36.6 |
| exact `as_sql` | 111 | 0.88 / 1.27 | 13.7 | 115 | 34.2 / 36.9 |
| prefix `get_obj` | 18 | 0.91 / 1.33 | 13.5 | 22 | 35.8 / 39.3 |
| prefix `test_` | 18,421 | 4.8 / 6.9 | 18.6 | 18,497 | 37.5 / 40.9 |

Opening the database read-only takes 5 to 6 ms on macOS and 6 to 8 ms on Linux. On the same platform, ripgrep with the definition regex is 2 to 13 times slower than a whole index process, and 8 to 420 times slower than an in-process query. In absolute terms ripgrep takes 35 ms on Linux and 150 to 350 ms on macOS. On this repo the two return the same code results. The extra ripgrep hits are all code examples in `docs/*.txt`, which the index skips because they are not source files. The word search an agent runs first returns 59 to 1,456 lines per name, which is where the noise is.

## Licence findings

Checked with the project's `deny.toml` allowlist (Apache-2.0, MIT, BSD-2/3-Clause, ISC, Unicode-3.0, Zlib).

1. **`duckdb` with default features fails.** `libduckdb-sys`'s default `download-lib` feature pulls `ureq` as a build dependency, and with it `webpki-roots` (CDLA-Permissive-2.0, not allowed). The `bundled` build never downloads anything, so the dependency is dead weight. **Fix:** `duckdb = { default-features = false, features = ["bundled"] }`. With that, no download code is compiled.
2. **`tiny-keccak` (CC0-1.0) fails, on wasm32 only.** Arrow's `ahash` needs `const-random`, a proc macro that depends on `tiny-keccak`, but only on targets without a runtime RNG. `deny.toml` has no `[graph] targets`, so cargo-deny checks every target and flags it. It is absent from all six real targets (macOS and Linux gnu and musl on aarch64 and x86_64). **Fix:** list the shipped targets in `[graph] targets`. With that and fix 1, `cargo deny check licenses` passes. The same pattern is already noted for reqwest in `Cargo.toml`.
3. **Bundled C and C++ code inside `libduckdb-sys` is invisible to cargo-deny.** The tarball's third-party code includes Boost-1.0 (`ska_sort`, header only), `Apache-2.0 OR GPL-2.0-or-later` (mbedtls; we would take Apache-2.0), public-domain or MIT (`miniz`), and BSD, MIT, Apache-2.0 and Zlib for the rest (`brotli`, `fastpforlib`, `fmt`, `fsst`, `hyperloglog`, `jaro_winkler`, `re2`, `skiplist`, `utf8proc`, `yyjson`, `zstd`, `pdqsort`, `pcg`, `concurrentqueue` and others). Boost-1.0 is not on the allowlist. It is permissive, but it would need an owner decision and attribution in `NOTICE`. Shipping DuckDB means maintaining a hand-written third-party notice for up to 25 bundled components.
4. **tree-sitter and all eight grammars are MIT.** Their C sources are generated parsers plus hand-written scanners under the same licence. No action needed beyond `NOTICE`.

## Risks found

- **musl's allocator makes parallel parsing 100 to 300 times slower. This is the main musl trap.** On aarch64-musl, the full index took 38 to 140 s at 16 threads, against 1.7 s on one thread. A stack trace of the futex calls shows every thread queued on musl's global malloc lock (`__libc_malloc_impl` → `__lock`), reached from grammar external scanners (for example `tree_sitter_python_external_scanner_create` → `calloc`). Scanners call libc `malloc` directly, so `tree_sitter::set_allocator` does not cover them. Routing Rust and tree-sitter core to mimalloc only got it down to 20.7 s. Replacing `malloc` for the whole static binary (`libmimalloc-sys/override`) fixed it at 416 ms, in line with macOS. Fusor will need this override on musl whether or not the index ships. Any parallel work with heavy allocation hits the same lock, and the M0 plan already parses shell commands with tree-sitter-bash.
- **Building on an Alpine (musl) host stalled.** Native `rustc` on Alpine 3.24 hung for over 10 minutes at 98% system CPU, while thin-LTO linking a crate of about 200 lines. The same build without LTO took 18 s. The likely cause is the same allocator lock, inside rustc itself. Build musl targets from a glibc host with a musl cross toolchain instead.
- **DuckDB needs a C++ musl toolchain.** Debian's `musl-tools` provides only a C compiler, so it cannot build DuckDB. The working route is a musl-cross GCC with `libstdc++` for musl, as in the images above, which produced fully static binaries (`static-pie` on x86_64). The grammars are plain C and build with any musl C compiler. DuckDB also ties the release build to a C++ toolchain image per target.
- **Binary size.** DuckDB alone is 40 to 47 MB stripped, three to four times a typical Rust CLI. The full prototype is 53 to 61 MB, or 17 to 18 MB gzipped for download.
- **Build time.** DuckDB adds 1.5 to 2 minutes to a clean macOS build and 3 to 5 minutes per musl target in a VM. Every CI cache miss pays this.
- **DuckDB's versioning and dependency weight.** The crate version (`1.20000.1`) encodes the DuckDB release, and DuckDB 2.0 pulls Arrow 60 as a hard dependency. Upgrades come in large steps and need the bundled-licence review each time.
- **Linux re-index is slower than on macOS** (95 ms against 20 ms). This is probably DuckDB's write-ahead log and checkpoint fsyncs on the VM's overlay filesystem. It is not a blocker, but finding which files changed also needs a walk and stat pass (25 to 90 ms here) or a file watcher.

## Recommendation

**M1 ships grep only, with in-process ripgrep-style search. The DuckDB index is deferred.**

Reasons:

1. **The speed gain is real, but it does not show up for the user.** An index lookup saves 20 to 35 ms on Linux and 120 to 350 ms on macOS against ripgrep on a 3,000-file repo. A model turn takes seconds, so an agent will not notice the difference. Fusor will search in-process through the ripgrep crates, which also avoids the process start counted here.
2. **Precision is the real benefit, and grep gets most of it.** With a definition regex, ripgrep returned the same code results as the index on this repo. The only extra hits were documentation examples. The noisy case is a plain word search, and a definition-pattern search mode in the grep tool fixes most of that for nothing.
3. **DuckDB is most of the cost and none of the speed.** It adds 40 to 47 MB to every binary, 3 to 5 CI minutes per musl target, a C++ cross toolchain and a hand-maintained notice for up to 25 bundled C and C++ components, one of them under Boost-1.0. At this scale its job is persistence, and the measurements show we don't need it: a full in-memory re-parse of the repo takes 0.3 to 0.4 s on both platforms.

**What M1 should take from this spike anyway:**

- Use mimalloc with `override` in the musl builds, and put a multithreaded tree-sitter-bash parse in the musl CI lane as a guard, so the allocator lock cannot come back unnoticed.
- Build musl artifacts on a glibc host with a musl cross toolchain, not on Alpine.
- Add `[graph] targets` to `deny.toml` before the next dependency with target-specific licences lands.

**When to revisit.** Reopen the index after M1, as tree-sitter plus an in-memory symbol table (about 10 MB for the eight grammars, no C++), if any of these holds:

- agent transcripts show repeated multi-step searches for definitions;
- tasks on repos of 20,000 or more files show search latency in turn time;
- a feature needs structured queries, such as references or call graphs.

Bring in DuckDB, or any embedded database, only if persistence across sessions is needed for repos large enough that a re-parse costs more than a few seconds. By these measurements that means tens of thousands of files.
