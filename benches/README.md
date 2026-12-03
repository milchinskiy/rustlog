# Pipeline benchmarks

From the repository root, run the standard-library harness in Cargo's
optimized bench profile. Enable all features to include the worker cases.

```sh
RUSTLOG_BENCH_RECORDS=200000 cargo bench --locked --all-features --bench pipeline
```

The harness reports wall-clock nanoseconds per attempted record. It measures
disabled macros, formatting into a reused buffer, null-writer output with and
without timestamps, typed fields, fan-out, file append through the OS page
cache, and four threads sharing a logger or using separate loggers. The
formatter-only case reuses a captured record. Pipeline cases include record
construction where enabled and an initial buffer allocation per matching
destination.

The record count defaults to 100,000 and must be at least four. Four-thread
cases round down to a multiple of four. Slow-writer cases cap the count at
1,000 and round it down to a multiple of four. The slow writer requests a
50-microsecond sleep on each write, so results depend on scheduler resolution.

Worker cases use 256 queue slots and a 4,096-byte record limit. Timings
include shutdown. The harness reports drops separately, and the per-attempt
time for lossy queues includes rejected submissions. File timings include
a flush through standard I/O.

Run several times on an otherwise idle machine and record the Rust version,
hardware, OS, features, record count, and drops when comparing results.
