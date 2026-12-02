# Native walker benchmarks

Run the benchmark as a standard Windows user on the reference NTFS disk with Cargo's existing toolchain. The harness creates a deterministic temporary cache, checks the logical byte total on every scan, and removes the fixture on exit.

```powershell
cargo test --release --locked -p ccs-core benchmark_native_walker -- --ignored --nocapture
```

Set `CCS_BENCH_FILES`, `CCS_BENCH_FILE_BYTES` and `CCS_BENCH_WORKERS` to change the fixture and worker count. Defaults are 4,096 files, 4,096 bytes per file and four workers. For the 50 GB reference fixture use 100,000 files of 500,000 bytes. For the entry-scale fixture use 1,000,000 files of 16,384 bytes. Allow capacity for the fixture and filesystem metadata.

The first scan warms the cache. The next 20 scans report p50 and p95 for total scan time and first progress. Cancellation samples measure from the cancellation signal until the walker returns with its workers joined. A fixture that finishes before a progress sample cannot measure cancellation.

Record CPU, RAM, Windows build, SSD, filesystem, worker count, and peak incremental RSS with the results. The targets in the design apply to reference hardware. The benchmark runs on demand and does not gate pull requests.
