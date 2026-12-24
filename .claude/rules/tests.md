---
paths:
  - "tests/**"
---

# Tests

Each test file starts with a `//!` or docstring saying what it guards, or has a self-explanatory name; list `tests/` rather than relying on a catalogue. New behaviour visible through the API also needs a case in `tests/contract/scenario.json`.

- The Python suites exit 0 when asammdf/numpy are missing, so a pass without them proves nothing. Install the wheel (`maturin develop --release`) first.
- `tests/common/mod.rs` holds the shared helpers (temporary paths, hand-built blocks); add to it instead of copying one. Benchmarks are in `benches/` (`cargo bench --bench read`, `python benches/write.py`).
- Rust HTTP tests in `tests/column.rs` use a thread-per-connection `std::net` server: tiny_http's fixed pool strands concurrently opened keep-alive connections, which hangs parallel range requests
- `test_column_oriented.py`: asammdf-built sources (incl. a VLSD string and a linear conversion) → `to_column_oriented` → asammdf reads the 4.20 output identically (independent check of the remote-master encoding), `Mdf`/`MdfIndex` read identically, HTTP `from_url` request counts. `test_invalidation_columns` covers `##LD` + `##DI` columns (invalid samples read as NaN; asammdf read-back only on asammdf < 8.8, Temp excluded — see the asammdf caveat in `.claude/rules/file-operations.md`). CI runs this file twice: with the latest asammdf and with `asammdf==8.7.2`. Exits 0 when asammdf/numpy are missing.
- `test_array_channels.py`: asammdf writes 1-D/2-D/3-D arrays (with a conversion, a lookup map with axes, and invalidation bits) in 4.10 and 4.20 files; every element read by `Mdf` / `MdfIndex` / a JSON index / a window must equal the source arrays and asammdf's whole-array read `get(name).samples[field][:, i, j]`. Not asammdf's per-element `get("Mat[1][0]")`: asammdf 8.8 reads the wrong bytes for elements past the first row of a multi-dimensional array. asammdf drops invalid records of array signals instead of reporting invalidation bits. Exits 0 when asammdf/numpy are missing.
