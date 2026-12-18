# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commit & PR Title Format (MUST FOLLOW)

This repository uses **automated releases driven by Conventional Commits**. Every push to `main` runs `.github/workflows/release.yml`, which inspects commit messages since the last `v*` tag, computes a SemVer bump, updates `Cargo.toml` / `pyproject.toml` / `Cargo.lock` / `js/package.json` / `js/package-lock.json` / `CHANGELOG.md`, tags `vX.Y.Z`, and publishes to PyPI, crates.io, and npm (the `publish-npm` job builds the wasm bindings with `wasm-pack`, compiles the TypeScript wrapper, runs the js test suite via `prepublishOnly`, and publishes `js/` as the `mf4-rs` npm package via npm Trusted Publishing / OIDC — no npm token is stored).

The repo squash-merges PRs, so **the PR title becomes the commit message on `main`** — and that is what the release pipeline parses. PR titles are also linted by `.github/workflows/pr-title.yml` (uses `amannn/action-semantic-pull-request`).

### Required PR title grammar

```
<type>(<optional scope>)<!>: <description>
```

- `<type>` must be one of: `feat`, `fix`, `perf`, `chore`, `docs`, `refactor`, `test`, `ci`, `build`, `style`.
- Append `!` (or include a `BREAKING CHANGE:` footer in the PR body) to flag a breaking change.
- The description must start with an alphanumeric character and use the imperative mood.

### How types map to version bumps

| Title prefix (or footer) | Bump |
|---|---|
| `feat!:` / `fix!:` / any `<type>!:` / body `BREAKING CHANGE:` | **major** |
| `feat:` | **minor** |
| `fix:` / `perf:` | **patch** |
| `chore:` / `docs:` / `refactor:` / `test:` / `ci:` / `build:` / `style:` | **no release** |

The pipeline takes the **highest** bump implied by any commit since the last tag. A run with no qualifying commits is a clean no-op (no tag created), which is why the `chore(release): vX.Y.Z` commit pushed back by the workflow does not loop.

### Examples

- `feat: add ##DZ block decompression for index reads` → minor bump
- `fix: handle empty CHANGELOG.md on first release` → patch bump
- `feat!: drop Python 3.8 support` → major bump
- `chore: bump rand to 0.9` → no release
- `docs: clarify VLSD record format` → no release

### Rules for Claude sessions

1. **Always set the PR title** to a Conventional Commits–conformant string when opening a PR with `mcp__github__create_pull_request`. Default to:
   - `feat:` for user-visible additions to the Rust or Python API
   - `fix:` for bug fixes
   - `perf:` for performance improvements with no behavior change
   - `chore:` / `docs:` / `refactor:` / `test:` / `ci:` / `build:` / `style:` for non-shipping changes
2. Use `!` or a `BREAKING CHANGE:` footer **only** when the public Rust crate API or the Python bindings change incompatibly.
3. **Never hand-edit the `version` fields** in `Cargo.toml`, `pyproject.toml`, or `js/package.json` / `js/package-lock.json`, and never manually edit `CHANGELOG.md` to add release sections — the release workflow owns those. Editing them by hand will cause merge conflicts the next time the workflow runs.
4. When committing within a PR branch, individual commit subjects don't need to be conventional (the squash uses the PR title), but matching the convention still helps reviewers.

## Cross-Language API Contract (MUST FOLLOW)

The Rust crate, the Python package and the TypeScript package expose **one API**: the same classes (`Mdf`, `MdfIndex`, `MdfWriter`), methods, types and behaviour. It is specified in `docs/API.md` (human-readable) and `docs/api-contract.json` (machine-readable, snake_case; TypeScript camelCases it).

Three tests fail when a binding and the contract disagree. Each checks **names** against `docs/api-contract.json`, and **behaviour** against a shared golden file: every language builds the same file with its own writer, answers the calls in `tests/contract/scenario.json` with both `Mdf` and `MdfIndex`, and must reproduce `tests/contract/golden.json` (regenerate with `UPDATE_GOLDEN=1 cargo test --test api_contract` only for intended changes; add a case to `scenario.json` for new behaviour). `scenario.json` also lists the values `write_record` must accept/refuse in Python and TypeScript:

| Language | Test | Run |
|---|---|---|
| Rust | `tests/api_contract.rs` | `cargo test --test api_contract` |
| Python | `tests/test_api_contract.py` | `python tests/test_api_contract.py` |
| TypeScript | `js/test/contract.test.ts` | `cd js && npm test` |

`.github/workflows/tests.yml` runs the full Rust, Python and TypeScript suites on every PR.

### Rules for Claude sessions

1. **Never add, rename or remove a public method, property, type field, function or export in one language only.** Change `docs/api-contract.json` and `docs/API.md` first, then implement it in Rust (`src/api/mdf.rs`, `src/index.rs`, `src/writer/mdf_writer/simple.rs`, `src/types.rs`), in `src/python.rs` (regenerate stubs) and in `src/wasm.rs` + `js/src/`, then run all three contract tests.
2. A name that can only exist in one language (e.g. Rust `channel_groups`, TypeScript `dispose`, Python `Signal.to_series`) must be listed under that language's `extra` in the contract — that makes it a deliberate extension rather than drift.
3. **The bindings are thin shells.** Behaviour (lookups, windows, time ranges, conversions, the writer's channel bookkeeping, the `write_record` coercion rules in `simple::record_value`) lives in the Rust core; `src/python.rs` and `src/wasm.rs` only convert arguments and results. Do not reimplement logic in a binding.
4. The vocabulary is fixed: `read` → `Signal` (values + timestamps); `values` → plain `f64` numbers (`NaN` for invalid / non-numeric); `group` is always an option (never a positional argument or a `_in` suffix) and is a group name **or** a position in `groups()` (Rust `GroupRef`, Python `str | int`, TypeScript `string | number`) — a position is the only way to reach a group whose name it shares with another group (or that has none); metadata lookups (`group`, `channel`) return nothing for an unknown name, data operations fail with *channel not found* (`MdfError::ChannelNotFound` / `ChannelNotFoundError`).
5. Rust has no optional arguments, so they are passed explicitly: `group` is `impl Into<GroupRef>` (`channel("Speed", None)`, `Some("Engine")`, `"Engine"`, or a position `2usize`; `ReadOptions::group` takes the same), and `read` / `values` take `impl Into<Option<&ReadOptions>>` (`read("Speed", None)` or `read("Speed", &options)`). Do **not** add `_with` / `_in` variants of contract methods. Zero-argument accessors are methods in Rust and TypeScript, properties in Python.

## Project Overview

`mf4-rs` is a Rust library for working with ASAM MDF 4 (Measurement Data Format) files. It implements a subset of the MDF 4.1 specification sufficient for data logging and inspection tasks. The library supports reading existing MDF files, writing new ones, creating lightweight JSON indexes for fast random access, time-based file cutting, file merging, and streaming conversion to column-oriented MDF 4.20 files optimised for cloud reads. Optional Python bindings are available via PyO3 (published to PyPI), and optional WebAssembly bindings via wasm-bindgen are wrapped by a TypeScript package in `js/` (published to npm as `mf4-rs`).

**Key stats:** ~16,000 lines of Rust across ~54 source files, plus a TypeScript wrapper package in `js/`. Rust edition 2024, MIT licensed. The version in `Cargo.toml` / `pyproject.toml` / `js/package.json` is managed by the release workflow — never edit it by hand.

## Build and Test Commands

### Rust Development
```bash
# Build the library (rlib + cdylib)
cargo build

# Run all tests
cargo test

# Run a specific test file
cargo test --test api
cargo test --test blocks
cargo test --test index
cargo test --test merge
cargo test --test test_invalidation_bits

# Run with specific test name filter
cargo test test_name_pattern

# Run examples (write_file creates a test file that read_file and others consume)
cargo run --example write_file
cargo run --example read_file
cargo run --example index_operations
cargo run --example cut_file
cargo run --example merge_files
cargo run --release --example column_oriented -- input.mf4 output.mf4
```

### Python Bindings Development
```bash
# Build and install Python bindings for development (requires maturin)
maturin develop --release

# Install from source
pip install .
# or
uv pip install .
```

#### Regenerating Type Stubs

The Python wheel ships `.pyi` type stubs (`python/mf4_rs/_mf4_rs.pyi` and `python/mf4_rs/__init__.pyi`) so IDEs can show parameter names, types, and `///` docstrings on hover. They are generated from the `#[gen_stub_*]` macros in `src/python.rs` by a `stub_gen` binary. **Commit the regenerated stubs whenever you change a Python-facing signature or docstring.**

```bash
# Regenerate python/mf4_rs/_mf4_rs.pyi
cargo run --features pyo3 --bin stub_gen
```

When adding a new `#[pyclass]`, `#[pymethods]`, or `#[pyfunction]`, place a matching `#[gen_stub_pyclass]` / `#[gen_stub_pymethods]` / `#[gen_stub_pyfunction]` (or `#[gen_stub_pyclass_enum]` for complex enums) **immediately above** the pyo3 attribute. `#[gen_stub_pymethods]` cannot be combined with `#[gen_stub_pyclass_enum]` in pyo3-stub-gen 0.7 — leave the `#[pymethods]` impl for a complex enum unannotated (its variants still appear in the stub).

### TypeScript / WebAssembly Bindings Development
```bash
# Check the wasm bindings compile (they also build on native targets for IDE friendliness)
cargo check --features wasm

# Build the wasm modules (requires wasm-pack and the wasm32-unknown-unknown
# target; wasm-opt is disabled via Cargo.toml metadata)
cd js && npm run build:wasm       # nodejs target -> js/pkg-node/
npm run build:wasm:web            # web target    -> js/pkg-web/

# Compile the TypeScript wrapper and run the js test suite
npm run build                     # Node (CommonJS) -> js/dist/
npm run build:web                 # browser (ESM)   -> js/dist-web/
npm test
```
`js/pkg-node/`, `js/pkg-web/`, `js/dist/`, `js/dist-web/`, and `js/node_modules/` are gitignored build artifacts. The npm package version in `js/package.json` / `js/package-lock.json` is managed by the release workflow — never bump it by hand. The package exposes two entry points: `mf4-rs` (Node, synchronous `pkg-node` build) and `mf4-rs/web` (browser, async `pkg-web` build with an `init()` step). `prepublishOnly` runs all four builds plus the tests so both targets ship in sync.

## Architecture

The codebase is organized into distinct layers. The module structure is defined inline in `src/lib.rs` (not via `mod.rs` files for the top-level `api` and `parsing` modules).

### 1. API Layer (`src/api/`, `src/types.rs`, `src/signal.rs`)
- **High-level user-facing API** - what external users interact with. The contract types and classes are re-exported at the crate root (`use mf4_rs::{Mdf, MdfIndex, MdfWriter, ReadOptions, Signal, …}`).
- `Mdf` (`mdf.rs`) - Whole-file reader; wraps `MdfFile`. Contract methods: `from_file` / `from_bytes` / `from_url` (`http` feature), `groups()`, `group(name)`, `channel(name, group)`, `channel_names()`, `start_time_ns()`, `read(name, options)`, `read_many(names, options)`, `values(name, options)`, `time_range(name, group)`, `conversion(name, group)`, `attachments()` → `Vec<AttachmentInfo>`, `attachment_data(index)` → `Vec<u8>`, `file_layout()`. Lookups with a group search **every** group carrying that name (column-oriented files have one group per signal, all named after the source group), then the time groups those reference under another name (a shared time axis carries only one source group's name). `group(name)` merges a column file's per-signal groups (and untimed one-channel groups of the same name) back into the source group (`types::logical_group_members` / `merge_group_infos`, shared with `MdfIndex`); `groups()` stays physical. Names are read once per file into a lookup table (`Lookup`: names by group, first channel by name, groups by name); an unreadable name block is re-read by the lookup that reaches it, so it still reports its error. Reads go through `Channel::prepare` → `PreparedChannel` (records located, VLSD stream located, conversion resolved once) and decode **only the records a window selects** (`Mdf::record_window`: a time window is searched on the master with `types::search_time_window`, probing single records, exactly as `MdfIndex` does); `time_range` decodes two records. `read_many` caches decoded time axes per master block and window.
- `src/types.rs` - the contract's plain data types: `GroupInfo`, `ChannelInfo` (both with `source: Option<SourceInfo>`), `SourceInfo` (`##SI`: name, path, comment, `source_type` / `bus_type` names, `simulated`; read leniently — an unreadable `##SI` is `None` — by `parsing::source_info`, which re-exports it), `ConversionInfo` (`From<&ConversionBlock>`), `TimeRange`, `ReadOptions` (builder: `.group()`, `.time()`, `.records()`, `.raw()` — skip the channel's conversion; timestamps and time windows stay physical), plus the crate-internal `Window` (validated `ReadOptions`), `resolve_records` and `search_time_window`. All bindings serialise these same structs.
- `Signal` (`src/signal.rs`) - `{ name, unit, timestamps: Vec<f64>, values: Vec<Option<DecodedValue>> }`, with `values_f64()` / `has_timestamps()`.
- Underneath the contract (Rust-only block access): `Mdf::channel_groups()` → `ChannelGroup` (`channel_group.rs`: `name()`, `comment()`, `source()`, `channels()`, `master_channel()` — local master, or the MDF 4.2 remote master via `cg_cg_master` — `read(name)`, `info()`) → `Channel` (`channel.rs`: `name()`, `unit()`, `comment()`, `source()`, `conversion()`, `decoded_values()` → `Vec<Option<DecodedValue>>`, `values()` → `Vec<f64>`, `info()`). `Mdf::find_channel(name, group)` returns a `Channel`.
- All block-wrapper types carry lifetime `'a` tied to the memory-mapped file owned by `Mdf`

### 2. Writer Module (`src/writer/mdf_writer/`)
- Split into `init.rs` (structure creation and linking), `data.rs` (record encoding and DT block management), `io.rs` (low-level file I/O, alignment, link patching), `vlsd.rs` and `simple.rs`
- Guarantees: little-endian encoding, 8-byte alignment, zero-padding
- `simple.rs` holds the **contract writer API** (name-based, shared by all three languages): `set_start_time(ns)`, `add_channel_group(name)`, `add_channel(group, name, DataType)`, `add_time_channel` / `add_float_channel` / `add_float32_channel` / `add_int_channel` / `add_sint_channel` / `add_string_channel`, `add_linear_conversion(channel, offset, factor)`, `add_value_to_text_conversion(channel, mapping, default)`, `start_data_block(group)`. Channel linking is tracked by the writer itself (`cg_channel_ids`), so the bindings keep no ID maps.
- Underneath: the closure-based building blocks `add_channel_group_with(prev, |cg| …)`, `add_channel_with(cg, prev, |ch| …)`, `set_start_time_with(…)`, `write_linear_conversion` / `write_value_to_text_conversion`, `start_data_block_with(dg, cg, record_id_len, channels)` / `start_data_block_for_cg(cg, record_id_len)`
- Maintains `block_positions: HashMap<String, u64>` for updating block links after writing
- Auto-splits data blocks when they exceed `MAX_DT_BLOCK_SIZE` (4MB), creating `DataListBlock` chains
- Supports two I/O backends: `BufWriter<File>` (default, 1MB buffer) and `MmapMut` (via `new_mmap`)
- `ChannelEncoder` enum provides fast per-channel encoding without dynamic dispatch per value
- `set_record_template()` allows precomputing constant channel values to avoid redundant encoding
- `write_record_u64()` / `write_records_u64()` provide optimized paths for all-unsigned-integer groups

### 3. Block Layer (`src/blocks/`)
- **Low-level MDF block implementations** matching the MDF 4.1 specification
- Common infrastructure in `common.rs`:
  - `BlockHeader` (24 bytes: id, reserved, block_len, links_nr) with `from_bytes`/`to_bytes`
  - `BlockParse` trait: `const ID` + `from_bytes()` + `parse_header()` for each block type
  - `DataType` enum (17 variants mapping MDF spec values 0-16, plus `Unknown`)
  - `read_string_block()` helper that dispatches on `##TX` vs `##MD` block IDs
- Block types with their sizes:
  - `IdentificationBlock` (64 bytes) - File identification, version validation (>= 4.10 required)
  - `HeaderBlock` (104 bytes) - File header with absolute timestamp, timezone, links to data groups
  - `FileHistoryBlock` (`file_history_block.rs`, 56 bytes) - `##FH` (MDF 4.1 §6.4; the spec requires ≥ 1): next link, `##MD` comment link, time. `file_history_comment(text)` builds the `<FHcomment>` XML (tool `mf4-rs`, `tool_version` = `CARGO_PKG_VERSION`), shared by the writer and `to_column_oriented`. `init_mdf_file` writes one entry (`init_mdf_file_with_history(text)` for cut / merge, which first copy the source's chain via `cut::copy_file_history_to_writer` + `prepend_file_history`; merge keeps only the first file's chain; a broken chain ends the copy, entries without an `##MD`/`##TX` comment are skipped); `FileLayout` walks the chain leniently (parses before marking an address visited, so a bad link never hides another block)
  - `DataGroupBlock` (64 bytes) - Container linking to channel groups and data blocks
  - `ChannelGroupBlock` (104 bytes; 112 with the MDF 4.2 `cg_cg_master` link) - Group metadata, record layout, invalidation byte count, `master_cg_addr` (remote master, set when flag bit 3 `CG_FLAG_REMOTE_MASTER` is present)
  - `ChannelBlock` (160 bytes; +8 per `cn_at_reference`) - Channel metadata, conversion link, name resolution, invalidation bit position. The link count is variable: links 8.. hold `attachment_addrs` (`cn_attachment_nr`); the data section starts at `24 + 8 * links_nr`, so parsers must not assume 160 bytes (`reader_walk` re-reads a longer `##CN`). `to_bytes` writes the attachment links and clears the default-X flag (bit 12) it does not write. `name` is `Some` only for an array element (`Name[i]`); `Channel::name()` and `merge` prefer it over `name_addr`
  - `ChannelArrayBlock` (`channel_array_block.rs`, variable) - `##CA` array composition (MDF 4.1 §6.20): dims, `ca_byte_offset_base` (signed), `ca_inval_bit_pos_base`, flags (inverse layout = column-major), axis values / cycle counts. `element_channels(cn, name, record_bytes)` expands a **CN-template, fixed-size, non-nested** array on a fixed-length data channel into one scalar `ChannelBlock` per element (`Name[i][j]`, row-major order, asammdf's naming; offset `cn_byte_offset + Σ i_k·f_k`, invalidation bit `cn_inval_bit_pos + Σ i_k·g_k`; base 0 = packed elements); anything else returns `None` and the channel stays a single (first-element) channel. A `##CA` that cannot be read (link outside the file, truncated or malformed, over `MAX_BLOCK_LEN`) also leaves the channel unexpanded — never an error — identically in `mdf_file::array_elements` and `reader_walk::read_array_elements`
  - `TextBlock` (variable, 8-byte aligned) - Null-terminated strings with padding
  - `MetadataBlock` (variable) - XML metadata (`new(xml)` / `to_bytes()`)
  - `DataBlock` (variable) - Raw record data, borrows from mmap (`&'a [u8]`)
  - `DataListBlock` (variable) - Ordered list of data block fragments
  - `ListDataBlock` (`list_data_block.rs`, variable) - MDF 4.2 `##LD`: `##DV` data blocks plus, with flag bit 31, one `##DI` invalidation block per data block; equal-length lists count **samples**, not bytes
  - `SourceBlock` (56 bytes) - Signal source information (ECU, bus, tool, etc.); `Default` + `to_bytes` for tests
  - `SignalDataBlock` (variable) - VLSD value stream (`[u32 length][bytes]...`)
  - `AttachmentBlock` (`attachment_block.rs`, variable) - `##AT` (MDF 4.1 §6.11): 4 links (next, file name, MIME type, comment), flags (bit 0 embedded, bit 1 zlib-compressed, bit 2 MD5 valid), creator index, MD5, original / embedded size, then the payload. Chained from `hd_at_first`
- All block types implement `Default` for convenient construction

#### Conversion Subsystem (`src/blocks/conversion/`)
- `ConversionBlock` (`base.rs`) - Main struct with link section, type, values, and resolved dependency storage
- `ConversionType` enum (`types.rs`) - 12 types: Identity, Linear, Rational, Algebraic, TableLookupInterp/NoInterp, RangeLookup, ValueToText, RangeToText, TextToValue, TextToText, BitfieldText
- Implementation files:
  - `linear.rs` - Linear (`y = a + b*x`), Rational (`(p1*x² + p2*x + p3)/(p4*x² + p5*x + p6)`), and Algebraic (via `meval` expression evaluator)
  - `table_lookup.rs` - Interpolated and non-interpolated table lookups, range-based lookups
  - `text.rs` - Value-to-text, range-to-text, text-to-value, text-to-text conversions with fallback chains
  - `bitfield.rs` - Bitfield-to-text with mask-based extraction
  - `formula.rs` - Resolves algebraic formula text from referenced `##TX` blocks
  - `logic.rs` - `apply_decoded()` dispatcher that routes to the correct conversion implementation
- Dependency resolution: `resolve_all_dependencies_recursive()` follows `cc_ref` links with cycle detection (max depth 20), populating `resolved_texts`, `resolved_conversions`, and `default_conversion` fields for self-contained operation

### 4. Parsing Layer (`src/parsing/`)
- `MdfFile` (`mdf_file.rs`) - Opens file with `memmap2::Mmap`, parses identification block (64 bytes), header block, then walks data group → channel group → channel linked lists. Array channels are replaced by their element channels here (`expand_array_channels`) (which local `MdfIndex::from_file` / `from_bytes` builds go through via `Mdf`) and in `reader_walk.rs` (`read_array_elements`) for range-reader / URL / wasm index builds — so `Mdf`, `MdfIndex`, cut and merge all see the elements as ordinary channels. `to_column_oriented` has its own walk and still skips arrays
- `RawDataGroup` (`raw_data_group.rs`) - Wraps `DataGroupBlock` + `Vec<RawChannelGroup>`; `data_blocks()` method transparently follows `##DT`/`##DV`/`##DL` chains and `##LD` lists (`storage()` also returns where the invalidation bytes live: `Invalidation::Inline` / `Separate(##DI blocks)` / `None` for an `##LD` without `##DI`, i.e. all valid; `stored_invalidation_bytes()`). `record_sections` joins `##DV` + `##DI` back into normal records (`RecordSections::with_invalidation`), so every decoder sees `[id][data][invalidation]` records
- `RawChannelGroup` (`raw_channel_group.rs`) - Simple wrapper: `addr` (its `##CG` offset, for resolving remote-master links) + `ChannelGroupBlock` + `Vec<RawChannel>`
- Compression: `blocks/dz_block.rs` holds `DzBlock` / `DzInfo` (`##DZ`: `org_block_type`, `zip_type` 0 deflate / 1 transposition + deflate, `zip_parameter` = columns, `org_data_length`), `decompress` (zlib via `miniz_oxide`, length-checked, untransposed), `encode` (tests and tools) and `HeaderListBlock` (`##HL`). `record_stream::Section` is either a plain block or a lazily inflated one (`Zipped`, `OnceLock`); `DzBlock::decompress_shared` keeps a per-thread cache of the last 8 inflated blocks (≤ 64 MiB, keyed by the compressed bytes) so time-window probes do not re-inflate. `RawDataGroup::data_blocks()` and `RawChannel::records()` refuse compressed data (they can only hand out file slices); everything else (`Mdf`, cut, merge, `file_layout`) reads through `Section`
- `RawChannel` (`raw_channel.rs`) - Wraps `ChannelBlock`; `records()` returns a boxed iterator: one item per record — the whole fixed-size record, or for a VLSD channel the payload the record's offset points at. It can only hand out slices of the file, so a fixed-size record split between two data blocks is reported as an error (read through `Channel` / `Mdf` instead)
- `record_stream.rs` (crate-private) - `RecordSections` (a channel group's data blocks as one stream of fixed-size records; **records split across `##DL` fragments are reassembled**; `RawDataGroup::record_sections`) and `VlsdStream` (a VLSD channel's `##SD` / `##DZ` / `##DL`/`##HL`→`##SD` data as one virtual stream; `entry(offset)` returns a `Cow`, reassembling an entry that straddles two fragments — asammdf splits `##SD` streams every 4 MiB regardless of entries; the index's VLSD reads do the same). Used by `Channel`, `cut` and `merge`. `RecordCarry` reassembles records from sections fed one at a time (the index's range reads)
- `decoder.rs` - Core value decoding:
  - `DecodedValue` enum: `UnsignedInteger(u64)`, `SignedInteger(i64)`, `Float(f64)`, `String(String)`, `ByteArray(Vec<u8>)`, `MimeSample`, `MimeStream`, `Unknown`
  - `decode_channel_value()` - Legacy decode without validity checking
  - `decode_channel_value_with_validity()` - Full MDF 4.1 spec-compliant decode with invalidation bit checking
  - Supports bit-level extraction for sub-byte fields using bit_offset and bit_count
  - Handles LE and BE variants for integers and floats
  - String types: Latin1, UTF-8, UTF-16LE, UTF-16BE
- `source_info.rs` - `SourceInfo` struct with name/path/comment, parsed from `##SI` blocks

### 5. Index System (`src/index.rs`)
- `MdfIndex` - Self-contained index with `file_size`, `start_time_ns`, and `Vec<IndexedChannelGroup>`
- `IndexedChannelGroup` - Stores record layout metadata + `Vec<IndexedChannel>` + `Vec<DataBlockInfo>` + `master_group: Option<usize>` (index of the group holding a remote MDF 4.2 master; `MdfIndex::master_location(g, c)` resolves local or remote masters for every read path, including wasm `signalByteRanges`/`conversionRangesStep`)
- `IndexedChannel` - Channel metadata including fully resolved `ConversionBlock` (serializable via serde)
- `ByteRangeReader` trait - Abstraction for data sources: `read_range(offset, length) -> Vec<u8>`
- `FileRangeReader` - Built-in local file implementation
- Public API is **name-based** and mirrors `Mdf` (the contract): `groups()`, `group(name)`, `channel(name, group)`, `channel_names()`, `start_time_ns()`, `file_size()`, `read(name, options)`, `read_many(names, options)`, `values(name, options)`, `time_range(name, group)`, `conversion(name, group)` → `ConversionInfo`. Positional `(group_index, channel_index)` reads exist only as `pub(crate)` internals (`locate_opt` / `locate_checked`). The raw indexed structures stay reachable through the public `channel_groups` field, `indexed_channel(name, group)` and `conversion_block(name, group)`.
- The index remembers its data `Source` (`File(path)` / `Url(url)`), set by `from_file` / `from_url`. The source is **not** serialized (`#[serde(skip)]`) — re-attach after `load` with `set_source(path_or_url)` (`impl From<&str> for Source` autodetects `http(s)://`); `clear_source()` detaches it. Building an index never reads sample data; byte-range reads happen lazily on `read()`.
- Key capabilities:
  - `from_file()` / `from_bytes()` / `from_range_reader()` / `from_url()` (http) / `save()` / `load()` / `to_json()` / `from_json()` / `validate()` - Create, persist, and reload JSON indexes
  - Lazy reads via the attached source: `read` / `values` with `None` (whole channel) or `&ReadOptions` (group filter, time window or record window). A window goes through `MdfIndex::resolve_window` (the time window is found by a 16-way search over single master records, `record_window_for_time`) and reads only the window's records via the private `SourceReader` enum
  - Explicit/custom readers: bind with `open(reader)` / `open_file(path)` → returns an `MdfReader` with the same `read` / `values` / `time_range` methods (plus `decoded_values(name, group)`); `reader_mut()` / `into_inner()` expose the underlying `ByteRangeReader`
  - Sources: `MdfIndex.sources` holds each distinct `SourceInfo` once (serde-defaulted, deduplicated by `##SI` address and by value via `SourceTable`); `IndexedChannel.source` / `IndexedChannelGroup.source` are positions in it (`IndexedChannel::info(&sources)`), checked by `validate`. Both builds read them (range builds via `SourceInfo::via_reader`, lenient except for I/O errors, probing-friendly). Merge copies the `##CG` acquisition source too
- `IndexedChannel.comment` holds the channel comment (read by both local and remote builds; `#[serde(default)]` so older JSON loads). Virtual channels (`cn_type` 3 master / 6 data, `IndexedChannel::is_virtual`) read as the record index through their conversion, in the index and in `api::Channel`; `is_master()` includes `cn_type` 3
  - Byte ranges (power-user / partial reads): `byte_ranges(name, group)`, `byte_ranges_for_records(name, start, count, group)` — refused for VLSD channels, whose offset indirection a static range cannot express (use `read()` / `values()` instead)
  - Conversions: local builds (`from_file` / `from_bytes`) resolve them eagerly into `IndexedChannel.conversion`, so reads can apply them with empty `file_data` (`&[]`). Remote / range-reader builds (`from_url` / `from_range_reader`) **defer** resolution — they record only `IndexedChannel.conversion_addr` and fetch + resolve the conversion block lazily on the first value read (so building an index never pays for conversion blocks you never read). Read paths prefer a resolved `conversion` and otherwise resolve via `conversion_addr` through the reader; `MdfIndex::conversion(name, group)` resolves one on demand via the attached source. `CachingRangeReader` in bypass mode now serves reads already covered by cached metadata chunks, so a lazily-resolved conversion block that was pulled in during the walk stays free.

### 6. File Operations
- `column.rs` - `to_column_oriented(input, output, &ColumnOptions)` (also `to_column_oriented_with(reader, sink, opts)` over any `ByteRangeReader` + `ColumnSink`, and `to_column_oriented_bytes`): rewrites any MDF 4 file (sorted or unsorted; `##DZ` blocks are inflated while streaming, through a one-block `Inflated` cache) as a column-oriented **MDF 4.20** file — one DG/CG/CN per signal, the source group's master written once into its own "time group" and referenced via the remote-master link (byte-identical time axes across groups are merged when `share_identical_time`), every non-data block at the front (attachments at the end), each signal's `##DV` blocks back to back with whole records, a payload that is a multiple of 8 (no padding between blocks), and **always** an equal-length list (even for one block) so block sizes are derivable from metadata. Invalidation bits are kept **only for channels with at least one invalid sample** (found by `prescan`, the same pass that hashes shareable time axes): such a column is an MDF 4.2 `##LD` (equal *sample* count, bit 31 "invalidation present") pairing each `##DV` with a `##DI` block of one invalidation byte per record (the `##DI` run follows the `##DV` run); every other column drops its bit (`cg_inval_bytes` 0, `cn_flags` bit 1 cleared) and is an equal-length `##DL` of `##DV`. asammdf caveat (verified): asammdf ≥ 8.8.0 cannot parse any `##LD` (`ListData` sets `self.self.data_block_nr`), and every version mis-sizes `##DV` blocks paired with `##DI` (it overwrites the `##DV` size with the `##DI` size), so only 1-byte `##LD` + `##DI` columns read back in asammdf ≤ 8.7.2. Two phases: plan + lay out everything from metadata (and the prescan), then stream the source once (record-aligned chunks; records may straddle blocks) into per-channel buffers flushed to precomputed offsets. Raw bytes are copied (no decoding); VLSD `##SD` streams are copied verbatim as one `##SD` right after the signal's records so inline offsets stay valid. Skips `##CA` array channels and VLSD-CG channels (reported in `ColumnReport::skipped_channels`)
- `cut.rs` - `cut_mdf_by_time(input, output, start_time, end_time)`: Copies only records whose master channel value falls within `[start_time, end_time]`. Identifies master channels by `channel_type == 2 && sync_type == 1`.
- `merge.rs` - `merge_files(output, first, second)`: Merges two files. Channel groups with identical layouts (same channel names, types, offsets) are concatenated; different groups are appended separately. Group names are kept (the first file's, for a merged pair).
- Attachments (`src/attachment.rs`, crate-private): `walk(reader, first, file_size)` lists the `##AT` chain into `IndexedAttachment { info: AttachmentInfo, data_offset }` (bounds-checked, cycle-safe, never reads past the file end so probing builds stay inside it); `decode` inflates compressed payloads and verifies the MD5; `encode` builds an embedded block for `MdfWriter::add_attachment(file_name, data, mime_type, comment, compress)` (must be called outside an open data block). `Mdf` and `MdfIndex` expose `attachments()` / `attachment_data(index)` (the index stores the list, reads the payload lazily from its source; `MdfReader::attachment_data` too). External attachments list but refuse `attachment_data`. A broken `##AT` chain never fails an index build, `file_layout`, cut or merge: index builds use `walk_lenient` and store a structural error in `MdfIndex.attachment_error` (an `IOError` still fails a range / URL build) (serde-skipped when `None`), which `attachments()` / `attachment_data()` then return (like `Mdf`); cut / merge copy the readable prefix of the chain. `decode` refuses a compressed payload whose declared original size exceeds deflate's ~1032:1 ratio before allocating. A file's own duplicate attachments are all kept; merge maps an attachment of the second file onto an identical one of the first (each used once). Range / URL index builds of a column-oriented file with attachments also fetch the `##AT` blocks at the end of the file (a few extra requests). `cut` and `merge` copy attachments verbatim (`cut::copy_attachments_to_writer`, deduplicating identical ones in a merge) and remap channels' `cn_at_reference` links; `to_column_oriented` copies them to the end of the file.

### 7. Error Handling (`src/error.rs`)
- `MdfError` enum using `thiserror`:
  - `ChannelNotFound { name, group }` - Raised by every data operation for an unknown channel (the contract's one error rule); build with `MdfError::channel_not_found(name, group)`
  - `InvalidArgument` - Unusable `ReadOptions` (mixed windows, record window past the end) or an unknown data-type name
  - `TooShortBuffer` - Insufficient bytes for parsing (includes file/line for debugging)
  - `FileIdentifierError` / `FileVersioningError` - Invalid MDF file header
  - `BlockIDError` - Wrong block type encountered
  - `IOError` - Wraps `std::io::Error`
  - `InvalidVersionString` / `BlockLinkError` / `BlockSerializationError` - Various structural errors
  - `ConversionChainTooDeep` / `ConversionChainCycle` - Conversion dependency resolution errors

### 8. Python Bindings (`src/python.rs`)
- Built only when `pyo3` feature is enabled (configured in `pyproject.toml` via `[tool.maturin] features = ["pyo3"]`)
- Uses PyO3 0.21 with extension-module feature
- A **thin shell over the Rust contract API** — every class and method is one entry of `docs/api-contract.json`. The Python-visible names drop the `Py` prefix (set via `#[pyclass(name = "…")]`).
- Classes:
  - `Mdf` (struct `PyMDF`) - `from_file` / `from_bytes` / `from_url` (static; there is no constructor), properties `groups` / `channel_names` / `start_time_ns`, `group(name)`, `channel(name, group=None)`, `read(name, group=None, start_time=None, end_time=None, start_record=None, record_count=None)` → `Signal`, `read_many(names, ...same options)` → `list[Signal]`, `values(...)` → numpy `float64`, `__getitem__` (= `read`), `time_range(name, group=None)` → `(start, end)`, `conversion(name, group=None)` → dict, `file_layout()`
  - `MdfIndex` (struct `PyMdfIndex`) - the same reading API, plus `from_json` / `load` / `to_json` / `save` / `validate`, properties `file_size` / `source` (read-only; change with `set_source(path_or_url_or_None)`), `byte_ranges(name, group=None)`, `byte_ranges_for_records(name, start_record, record_count, group=None)`. Reads release the GIL.
  - `MdfWriter` (struct `PyMdfWriter`) - delegates to the Rust contract writer; IDs are the Rust ids. `write_record(group, values)` takes **plain Python values**, classified into `PlainValue` and coerced per channel data type by the core `simple::record_value` (shared with wasm; booleans, fractions into integer channels and out-of-range values are refused); `write_columns(group, columns)` infers each numpy array's dtype (`float64` / `float32` / `uint64` / `int64`). Also `set_start_time`, `add_linear_conversion`, `add_value_to_text_conversion`. `add_channel(group, name, data_type)` takes the canonical data-type **string** (`DataType::from_name`).
  - `Signal` (struct `PySignal`) - `name`, `unit`, `timestamps` (numpy `float64`), `values` (numpy `float64`, or an `object` array for text/bytes), `__len__`, `to_series()` (pandas Series; `DatetimeIndex` from a Rust-computed `datetime64[ns]` array when the file has a start time)
  - `GroupInfo`, `ChannelInfo` (`data_type` is a string), `SourceInfo` (`source` of both), `ColumnReport`, `FileLayout`/`BlockInfo`/`LinkInfo`/`GapInfo`
- Functions: `to_column_oriented(input_path, output_path, block_size=None, memory_budget=None, share_identical_time=None, read_chunk_size=None)` → `ColumnReport` (GIL released), `cut_mdf_by_time`, `cut_mdf_by_utc`, `merge_files`
- Exceptions: `MdfException` (base) and `ChannelNotFoundError(MdfException)`, mapped in `impl From<MdfError> for PyErr`
- There are **no** `DecodedValue` / `DataType` wrapper classes and no `create_*` helper functions any more.
- pyo3-stub-gen 0.7 cannot handle `#[pyo3(signature = …)]` defaults, so trailing `Option<T>` arguments rely on PyO3 0.21's implicit `None` default and `src/bin/stub_gen.rs` post-processes the stub to add `= None` and the exception classes.

### 9. WebAssembly / TypeScript Bindings (`src/wasm.rs` + `js/`)
- `src/wasm.rs` is built only when the `wasm` feature is enabled (wasm-bindgen + js-sys + serde-wasm-bindgen); it also compiles on native targets for IDE friendliness. Its fragment store / recording reader live in `src/fragments.rs` (crate-private, also used by the native batched URL reads)
- A thin shell over the Rust contract API, like the Python bindings: `Mdf` (in-memory reader from bytes), `MdfIndex` (self-contained index + fragment-based reads), `MdfWriter` (in-memory writer producing a `Uint8Array`, delegating to the Rust contract writer). Contract types (`GroupInfo`, `ChannelInfo`, `ConversionInfo`, `TimeRange`) are serialised straight from `src/types.rs` via `to_js`
- Column-oriented conversion: `toColumnOriented(bytes, options)` → `{ bytes, report }` and `toColumnOrientedStream(size, read, write, options)` over **synchronous** JS callbacks (`JsCallbackReader` / `JsCallbackSink`); the TS wrapper (`js/src/column.ts`) adds `toColumnOrientedFile` (Node, sync `fs` I/O, only in the `.` entry)
- The wasm module has no filesystem/network access — I/O lives on the JS side. `MdfIndex` exposes `signalByteRanges()` + `valuesFromFragments()`/`readFromFragments()` so callers fetch bytes themselves and pass fragments in, and `readWindowStep()` (record/time windows, driven by a gap-reporting loop like `conversionRangesStep`)
- The TS classes implement the contract in camelCase. `Mdf` and `MdfIndex` share `groups()` / `group(name)` / `channel(name, group?)` / `channelNames()` / `startTimeNs()` / `read(name, options?)` / `readMany(names, options?)` / `values(name, options?)` / `timeRange(name, group?)` / `conversion(name, group?)`; `options` is a `ReadOptions` object (`group`, `startTime`/`endTime` or `startRecord`/`recordCount`, and on `MdfIndex` a per-call `source`). There are **no positional group/source arguments**. `Mdf` windows are sliced in Rust (`read_options` → `Mdf::read`); `MdfIndex` windows go through wasm gap loops driven by `#gapLoop` in `js/src/mdf-index.ts` — `readWindowStep`, `valuesWindowStep` (channel only), `readManyStep` (windowed `readMany`; for whole channels `readMany` fetches every `signalByteRanges` span of the batch once, plus deferred conversions via `conversionRangesManyStep` — passed only conversion fragments — then decodes channel by channel with `readFromFragments` over zero-copy subarrays, so wasm never holds the whole batch decoded; above `READ_MANY_BATCH_BYTES` (256 MiB) it fetches channel by channel) and `timeRangeStep` — which call the same Rust `resolve_window` / `values_f64_window` / `time_range_at` as the native index. `#fetchAll` (every TS read path) splits spans over 8 MiB into chunk requests and keeps at most 16 in flight, starting no new request after one fails.
- The TS `MdfIndex` **remembers its source** (`fromUrl`/`fromRangeSource`/`fromBytes`/`fromFile` bind it; `source()` / `setSource()` / `fromJson(json, source)` / `load(path, source)`); `save(path)` / `load(path)` are Node-only (via `platform.ts`). `conversion(name)` on the index is driven by the wasm `conversionStep` gap loop. Map keys of `ConversionInfo.texts` / `refs` are stringified `cc_ref` indices.
- `js/src/errors.ts`: `ChannelNotFoundError`, and `guard()` which maps the core's "Channel '…' not found" message to it; `MdfIndex` checks the channel up front (`#requireChannel`).
- The TS writer has every contract method including `setChannelGroupComment` and `writeColumns` (typed arrays: `Float64Array` / `Float32Array` / `BigUint64Array` / `BigInt64Array`); `addChannel` takes canonical data-type names only (`DataType::from_name`) and writes text types and `ByteArray` as VLSD (text encoded per type by `encode_text`). Every write path (`write_record`, `write_record_u64`, `write_columns`) refuses integers that do not fit the channel's bit width (`check_unsigned_fits` / `check_signed_fits`); the contract `add_channel` refuses types the writer cannot encode (big-endian, MIME, CANopen, complex).
- **No `node:` imports in modules reachable from `src/web.ts`** — webpack 5 fails on them even inside dynamic `import()`. Node-only code lives in `node-platform.ts` (registers the `fs` reader/writer behind `Mdf.fromFile`/`MdfIndex.fromFile`/`load`/`save` via `platform.ts`), `file-range-source.ts` and `column-file.ts`, imported only by `src/index.ts`; `test/window.test.ts` enforces this
- `js/` is the npm package (`mf4-rs`): a typed TypeScript wrapper (`js/src/`) over the generated wasm-bindgen module, adding convenience constructors (`Mdf.fromFile`, `Mdf.fromUrl`, `MdfIndex.fromFile`, `MdfIndex.fromRangeSource`, `MdfIndex.fromUrl`) and the pluggable `RangeSource` abstraction (`FetchRangeSource`, `FileRangeSource`, `BytesRangeSource`) for lazy remote reads. `MdfIndex.fromUrl`/`fromRangeSource` build the index **fetching only metadata** (never the sample data), mirroring the native `MdfIndex::from_url`: the wasm `MdfIndex.buildIndexStep` runs the native `from_range_reader` walk against a record-replay reader and reports the next byte range it needs, and the JS wrapper loops fetching those ranges (seed prefix + look-ahead) until the index is built. `FetchRangeSource` retries transient failures (`retries` / `retryDelayMs`: `408/429/5xx`, cancelling the body, and network `TypeError`s) and aborts + retries a request that sends nothing — headers or the next body chunk — for `timeoutMs` (every wait is raced against the stall timer, so a `fetchImpl` that ignores `signal` cannot hang it); `MdfIndex.fromUrl` passes these options through, `Mdf.fromUrl` is a plain `fetch`; it downloads a whole file (server ignores `Range`, or a browser hides `Content-Range` from the size probe) only up to `maxFullDownloadBytes` (64 MiB default, judged by `Content-Length`) and records the total size from every `Content-Range` (`knownSize()`)
- Two entry points share the same wrapper classes: `mf4-rs` (the `.` export) loads the synchronous `pkg-node/` (`--target nodejs`) build via `src/wasm-module-node.ts`; `mf4-rs/web` (the `./web` export, `src/web.ts`) loads the async `pkg-web/` (`--target web`) build and adds an `init()` that must be awaited once before use. The shared `src/wasm-module.ts` holds no target-specific loader (`getWasmModule()` + `registerWasmLoader`/`setWasmModule`) so bundling the web entry never pulls in the Node `require` of `pkg-node`. The web ESM output is post-processed (`scripts/fix-web-esm.mjs`) to carry explicit `.js` extensions so it runs natively (browser/Deno) as well as through bundlers
- Built with `wasm-pack build --target nodejs` **and** `--target web` (see `js/package.json` scripts); tests run with Node's built-in test runner (`npm test`, Node >= 18), including a headless run of the `mf4-rs/web` build
- See `WASM_FEASIBILITY.md` for the original design notes and `examples/wasm-smoke/` for a browser smoke test

## Key Design Patterns and Concepts

### Memory-Mapped Files
The parser never loads entire files into memory. `MdfFile` uses `memmap2::Mmap` (created with `unsafe { Mmap::map(&file) }`). All parsing operates on `&[u8]` slices into the mmap. The `MdfFile` struct owns the `Mmap`; `RawDataGroup`, `RawChannelGroup`, and API types borrow from it.

### Lazy Evaluation
Channel groups, channels, and values are lightweight wrappers holding references. `read` / `values` (and underneath them `Channel::decoded_values()` / `Channel::values()`) are the only calls that decode sample data — `groups()` and the other metadata calls never do. Don't break this pattern by eagerly loading data.

### Block Linking
MDF files use absolute file offsets as addresses between blocks (e.g., `HeaderBlock.first_dg_addr` points to the first data group). The writer uses a `HashMap<String, u64>` mapping logical IDs (like `"dg_0"`, `"cg_1"`, `"cn_3"`) to file positions, and patches links after blocks are written using `update_block_link()` which seeks back and writes the target address.

### Builder Pattern for Writer
The contract writer methods (`add_float_channel(&cg, "Temperature")`, …) cover the common cases. Underneath, the `*_with` building blocks configure channels and channel groups using closures that receive a mutable reference to a default block:
```rust
writer.add_channel_with(&cg, parent, |ch| {
    ch.data_type = DataType::FloatLE;
    ch.name = Some("Temperature".to_string());
    ch.bit_count = 64;
})?;
```
If `bit_count` is left at 0, it defaults to `DataType::default_bits()`. Byte offsets are auto-calculated from previously added channels in the same group.

### Master Channels (Time Channels)
Each channel group typically has one "master" channel (usually time). In MDF, master channels have `channel_type == 2` and `sync_type == 1`. When using the writer:
1. Create the master/time channel first via `add_channel()`
2. Call `writer.set_time_channel(&time_ch_id)?` (patches channel_type and sync_type in the file)
3. Pass the time channel ID as `prev_cn_id` when creating subsequent data channels (for the linked list)

### Data Block Auto-Splitting
When writing records, the writer tracks data block size. If a record would push the current `##DT` block past `MAX_DT_BLOCK_SIZE` (4MB), it automatically:
1. Finalizes the current DT block (patches its `block_len`)
2. Starts a new DT block
3. On `finish_data_block()`, creates a `##DL` (DataListBlock) linking all fragments together

### Record Structure
Each record in a data block has the layout: `[record_id (0-8 bytes)] [data bytes] [invalidation bytes]`
- `record_id_len` from `DataGroupBlock` (usually 0 for single-CG groups)
- `samples_byte_nr` from `ChannelGroupBlock` (total data bytes per record)
- `invalidation_bytes_nr` from `ChannelGroupBlock` (0 if no invalidation bits used)

### Invalidation Bits
MDF supports per-channel invalidation bits appended after the data portion of each record:
- `cn_flags` bit 0 set: all values invalid (short-circuit)
- `cn_flags` bits 0 and 1 both clear: all values valid (short-circuit)
- Otherwise: check bit at `pos_invalidation_bit` in the invalidation byte region
- If the invalidation bit is set (1), the value is INVALID

### Conversion System
Conversions transform raw channel values to physical values. Supported types:
- **Identity** (type 0): passthrough
- **Linear** (type 1): `phys = cc_val[0] + cc_val[1] * raw`
- **Rational** (type 2): `phys = (P1*X² + P2*X + P3) / (P4*X² + P5*X + P6)` using 6 coefficients
- **Algebraic** (type 3): formula string evaluated via `meval` with variable `X` (`X1` accepted); parsed once per thread and cached (`linear::eval_formula`)
- **Table lookups** (types 4-6): interpolated, non-interpolated, and range-based
- **Text conversions** (types 7-11): value-to-text, range-to-text, text-to-value, text-to-text, bitfield

Conversions can be chained (one conversion's cc_ref points to another `##CC` block). The resolution system handles:
- Recursive resolution with max depth of 20
- Cycle detection using a `HashSet<u64>` of visited block addresses
- Default/fallback conversions (last cc_ref entry for certain types like RangeToText)

### VLSD (Variable-Length Signal Data)
Channels with `channel_type == 1` and a non-zero `data` field store variable-length values in `##SD` (SignalDataBlock) or `##DL`→`##SD` chains. Each VLSD entry is `[u32 length][value bytes]`; each record's fixed-length field (64 bits) holds the offset of its entry in the virtual stream. Readers **follow that offset** (entries may be shared, reordered, or present for invalid records) and honour per-record invalidation bits — `Mdf` (`VlsdStream`), `RawChannel::records()` and `MdfIndex` alike.

## Important Implementation Notes

### Module System Quirk
`src/lib.rs` declares the `api` and `parsing` modules inline, so there are no `mod.rs` files in those directories. When adding new modules to `api` or `parsing`, add them to `lib.rs`. The crate-root `pub use` list in `lib.rs` is part of the contract (`module_exports.rust` in `docs/api-contract.json`).

### When Modifying the Parser
- Maintain lifetime `'a` relationships: `Mdf` owns `MdfFile` which owns `Mmap`; `ChannelGroup<'a>` and `Channel<'a>` borrow from it
- Block addresses are absolute file offsets (u64); address 0 means "null/none"
- Channel names and conversions are resolved lazily during `MdfFile::parse_from_file()` - conversions are resolved per-channel via `resolve_conversion()`, names are not resolved until explicitly requested

### When Modifying the Writer
- All blocks must be 8-byte aligned: `write_block()` adds zero-padding before each block
- Use `write_block_with_id()` to track positions in `block_positions` map
- `update_block_link(source_id, link_offset, target_id)` patches links using logical IDs
- `finalize()` only flushes the underlying writer - ensure all data blocks are finished first via `finish_data_block()`
- The writer supports two backends: `BufWriter<File>` (default) and `MmapMut` (for pre-allocated files)
- `OpenDataBlock` tracks all state for an in-progress data block including DT fragment positions for later DL creation

### When Modifying the Index System
- The index metadata is self-contained (no file references). Conversions are self-contained only for **local** builds; **remote** (range-reader / URL) builds record only `IndexedChannel.conversion_addr` and resolve lazily on read (see below)
- `IndexedChannel.conversion` stores a fully resolved `ConversionBlock` (with `resolved_texts`, `resolved_conversions`, and `default_conversion` populated) for local builds; it is `None` for remote builds, where `IndexedChannel.conversion_addr` holds the `##CC` block's file offset instead
- Conversion resolution at read time is centralized in `MdfIndex::resolve_conversion` (prefers a resolved `conversion`, else fetches + resolves via the reader using `conversion_addr`). The decode helpers (`decode_records_to_values` / `decode_records_to_f64` / `read_vlsd_channel_values`) take the resolved `Option<&ConversionBlock>` as a parameter rather than reading it off the channel
- When a resolved conversion is present, it is applied with empty file data (`&[]`) since all dependencies are pre-resolved
- The wasm fragment-read path resolves deferred conversions via `conversionRangesStep` (a `RecordingRangeReader`-driven gap loop in `js/src/mdf-index.ts`), so the JS side fetches the conversion blocks a network-built index needs before decoding
- `ByteRangeReader` trait allows plugging in HTTP, S3, or other data sources
- VLSD channels (`channel_type == 1`) are readable through the index: each channel's `##SD` fragment chain is captured at build time in `IndexedChannel.vlsd_data_blocks`, and `read()` / `values()` resolve each record's inline 8-byte offset into that stream. `byte_ranges()` still refuses VLSD channels (a static range cannot express the offset indirection). Old JSON indexes without `vlsd_data_blocks` load fine but error on VLSD reads with a "rebuild the index" message.
- Compressed blocks (`##DZ`, behind `##HL` / `##DL` / `##LD`, for `##DT`/`##DV`/`##DI`/`##SD`): `DataBlockInfo.uncompressed_size` (serde-defaulted; `Some` marks a `##DZ` block, `size` is then the whole `##DZ` block length). Reads inflate whole blocks (`inflate_block` / `read_inflated`; window reads fetch each compressed block whole, never coalesced); `data_section_size` is the uncompressed length (an old JSON index without it fails with "rebuild the index"). Fragments derived without reading headers (equal-length `##DL`, equal-sample `##LD`) fall back to the header when the fetched block turns out to be `##DZ` — reads still work, but `byte_ranges()` (which refuses known-compressed blocks) and wasm `signalByteRanges` then use the derived sizes. Spec-conforming writers (asammdf) put `##DZ` behind `##HL`, which the derivation never touches
- MDF 4.2 `##LD` storage: `IndexedChannelGroup.list_data` + `invalidation_blocks` (`##DI`, serde-defaulted). `data_blocks` then hold `##DV` blocks of data bytes only (`data_stream_record_size()`): an `##DV` has no record id, so `##LD` in a data group with record ids is refused (`check_list_data`, also in `validate`; `Mdf` and the converter refuse it too), as are NIL `##DV`/`##DI` links and `##DI` without data bytes. `stored_invalidation_bytes()` is 0 for an `##LD` without `##DI`. Every value read goes through `for_each_whole_records` / `for_each_window_records`, which join the two streams into ordinary records for the decoders (`checked_record_size` is the joined size), whole reads a bounded slice (`MAX_COALESCED_READ`) at a time (`for_each_joined_slice`); keep new read paths on them. The build derives equal-sample-count `##LD` fragments from the record layout (`derive_list_data_fragments`) without touching the data region; wasm `signalByteRanges` include the `##DI` spans. NIL `##DI` links are refused
- Local and range-reader builds share one data-block walk (`extract_data_blocks_via_reader`; local builds pass a `BorrowedSliceReader` and never derive fragment sizes): bounds-checked, NIL `##DL` links skipped, cyclic chains refused. The metadata walk (`reader_walk.rs`) refuses cyclic `##DG`/`##CG`/`##CN` chains too — a looping chain must never be walked until memory runs out
- A group's data blocks are one byte stream: a record may straddle two (or more) fragments, and every index read path handles it like `Mdf` — whole reads feed each section through `RecordCarry` (`record_stream.rs`), window reads (`for_each_window_section`) read the window's byte span from each block it touches, record counts are total bytes ÷ record size (`stored_records`), and `byte_ranges` clips each fragment's span at the fragment's edges. Decoders (`decode_records_to_values` / `_f64`) only ever receive whole records
- `from_range_reader` does **not** read fragment headers of an equal-length `##DL` reached directly from a DG when `cycles × record size` is consistent with the list and the file size (`derive_equal_length_fragments`); the read path verifies the in-span headers it fetches. This is what keeps a column-oriented index build inside the metadata prefix
- Reader-based value reads go through `for_each_data_section`, which coalesces physically adjacent blocks (≤7 bytes padding apart, ≤64 MiB per request) into one `read_range` — one request per contiguous signal. Keep new read paths on it
- `locate_in(group, name)` searches every group with that name (column files repeat group names), then the time groups they reference (`time_group`)
- `read_many` is built on `read_many_at` (generic over any `ByteRangeReader`, probe-friendly: every channel is attempted so a `RecordingRangeReader` records the whole batch's gaps in one pass; windows resolved and time axes decoded once per call). Over a URL, `read_many_url` primes deferred conversions through a 64 KiB `CachingRangeReader`, seeds a `FragmentStore` with those chunks (`into_parts`) and runs `batched_reads_seeded`; `read()` over a URL goes through the same path, so values and timestamps are fetched concurrently. Batches above `BATCH_MEMORY_LIMIT` (256 MiB: `whole_read_bytes`, or for windows `window_read_bytes` after the windows are located with `resolve_windows`) stream instead, one section at a time through `ChunkedUrlReader`. Batched gaps (and streamed reads) larger than `PARALLEL_CHUNK_BYTES` (8 MiB) are split into concurrent requests. `for_each_data_section` records every missing section with a probing reader (one round per batch); `read_many_at` stops at the first error unless the reader is probing
- HTTP: the shared agent has connect/read timeouts (30 s / 60 s); `http_get_range`, `probe_size` and `fetch_all` go through `with_retries` (3 retries, exponential backoff, `Retry-After` capped at 10 s) for connection/IO transport errors and `408/429/500/502/503/504`; everything else (bad URL, DNS, other statuses) is `HttpFailure::Fatal`
- URL reads (`Source::Url`) resolve a deferred conversion through a 64 KiB read-ahead cache first; a whole-channel `values()` then switches the cache to bypass for the data, while windowed `values()` (`values_window_url`), `read()` and `read_many` seed a batched read with the cached chunks (see `read_many_url`) — a window costs a few rounds of concurrent requests, not one request per data block; `CachingRangeReader::set_known_size` is set from the size probe so the final chunk is not re-requested
- URL time windows and `time_range` go through `MdfIndex::batched_reads`: the search runs against a `RecordingRangeReader` (`src/fragments.rs`, shared with the wasm bindings), every gap of a round is fetched concurrently (`HttpRangeReader::read_ranges_parallel`, up to `MAX_PARALLEL_REQUESTS`), then the search re-runs — the native twin of the TS gap loop. Keep new multi-probe URL reads on it
- All `HttpRangeReader`s share one process-wide `ureq::Agent` (`shared_http_agent`), so connections stay alive across `read()` calls; don't build agents per call
- Reads check the source against the index: `map_source_file` / `http_source` refuse a file or URL whose size (file length / every response's `Content-Range` total) differs from `file_size` with `InvalidArgument` ("does not match the index"). The TS `MdfIndex` does the same via `RangeSource.knownSize()`
- The time-window search is `types::search_time_window`, shared by `Mdf` (`record_window`) and `MdfIndex` so both select identical records; it refuses a time axis whose probed values go backwards (`InvalidArgument`, "not monotonic")
- VLSD window reads (`read_vlsd_window_values`) fetch the window's offsets and only the slice of the `##SD` stream they point into; full reads still fetch the whole stream
- Rust HTTP tests in `tests/column.rs` use a thread-per-connection `std::net` server: tiny_http's fixed pool strands concurrently opened keep-alive connections, which hangs parallel range requests

### When Modifying Conversions
- Each conversion type has its own application function in `src/blocks/conversion/`
- The `apply_decoded()` method in `logic.rs` dispatches based on `cc_type`
- Text-based conversions try resolved data first, then fall back to reading from `file_data` for backward compatibility
- `resolve_all_dependencies_recursive()` handles the full resolution including nested conversions
- When adding new conversion types, update both the `ConversionType` enum and the dispatcher in `logic.rs`

### Python Bindings
- All Python wrapper structs are prefixed with `Py` (e.g., `PyMDF`, `PyMdfWriter`, `PyMdfIndex`, `PySignal`)
- Keep them thin: convert arguments (`ReadOptions::from_parts`), call the Rust contract method, convert the result (`PySignal::new`, `conversion_to_py`, `time_range_to_py`). No lookup or decoding logic belongs here.
- `PyMdfWriter` keeps only a per-group cache of channel data types (`record_types`, filled by `start_data_block`) to coerce plain Python values in `write_record`
- The `PyMDF` class boxes the `Mdf` to avoid lifetime issues (`mdf: Box<Mdf>`)
- After changing a signature or docstring, regenerate and commit the stubs (`cargo run --features pyo3 --bin stub_gen`); CI fails when they are stale

## Dependencies

| Crate | Version | Purpose |
|-------|---------|---------|
| `nom` | 8 | Binary parsing combinators (used for future extensions) |
| `byteorder` | 1.5 | Little-endian/big-endian reading via `LittleEndian::read_*` |
| `memmap2` | 0.9.9 | Memory-mapped file I/O for reading; `MmapMut` for writing |
| `meval` | 0.2 | Mathematical expression evaluation for algebraic conversions |
| `thiserror` | 2.0 | Error handling derive macros for `MdfError` |
| `serde` | 1.0 | Serialization framework (derive feature) for index types |
| `serde_json` | 1.0 | JSON serialization for index persistence |
| `pyo3` | 0.21 | Python bindings (optional, gated behind `pyo3` feature) |

## Test Organization

### Running Tests

**Rust tests (always run these after any code change):**
```bash
# Run all Rust tests (fast, no external dependencies)
cargo test

# Run the cross-compatibility suite specifically (10 tests covering all data types,
# multi-group files, data block splitting, conversions, performance, and spec compliance)
cargo test --test cross_compatibility
```

**Python interop tests (run when changing Python bindings or file format):**
```bash
# Prerequisites: set up a virtualenv with required packages
python3 -m venv .venv
source .venv/bin/activate
pip install asammdf pandas numpy
maturin develop --release

# API contract (public names + Mdf/MdfIndex parity) — run after ANY binding change
python tests/test_api_contract.py

# Run the cross-library tests (asammdf <-> mf4-rs)
python tests/test_asammdf_interop.py
```
The Python tests exit 0 if dependencies are missing (so CI won't fail without asammdf installed). When dependencies are available, all 14 tests must pass.

**TypeScript/wasm tests (run when changing `src/wasm.rs` or `js/`):**
```bash
cd js
npm ci
npm run build:wasm   # requires wasm-pack + wasm32-unknown-unknown target
npm run build
npm test             # Node built-in test runner over js/test/*.test.ts (compiled)
```
These same steps run automatically (via `prepublishOnly`) in the release workflow's `publish-npm` job — a failing js test aborts the npm publish.

### Integration Tests (`tests/`)
- `api_contract.rs` - **Cross-language contract guard**: public methods of `Mdf` / `MdfIndex` / `MdfWriter`, contract type fields and crate-root exports must equal `docs/api-contract.json`; `Mdf`, `MdfIndex` (fresh and from JSON) and `MdfReader` must give identical metadata, signals, windows, time ranges, conversions and errors. Python twin: `tests/test_api_contract.py`; TypeScript twin: `js/test/contract.test.ts`
- `api.rs` - Writer/parser round-trip, data writing, bulk records, block positions, time-based cutting
- `blocks.rs` - Serialization round-trips for all major block types
- `index.rs` - Index creation, JSON persistence, metadata queries, byte range calculations, name-based lookups
- `merge.rs` - Merging files with identical and different channel structures
- `sources.rs` - `##SI` sources: hand-written `##SI` blocks reported identically by `Mdf` and local / range-reader / JSON indexes, deduplicated in the index, broken links read as no source, old JSON indexes load, cut / merge / column conversion keep them
- `attachments.rs` - `##AT` attachments: every reader lists and reads them (compressed, uncompressed, external), `cn_at_reference` links written and parsed, corrupt chains refused (MD5, cycle, past end), cut / merge / column conversion keep them, probing builds collect them
- `compression.rs` - `##DZ` data: `MdfWriter` output re-encoded as `##HL`→`##DL`→`##DZ` (transposed), a single `##DZ` and an equal-length `##DL` of `##DZ`, read identically to the plain file through `Mdf`, local / range / JSON / attached indexes, windows, `read_many`, `file_layout`, cut / merge / column conversion; corrupt blocks and old JSON indexes are refused cleanly
- `test_invalidation_bits.rs` - Invalidation flag shortcuts, bit position checking, flag priority, edge cases
- `cross_compatibility.rs` - **Spec-compliance and regression tests** (10 tests): float32/float64 roundtrip, signed/unsigned integer boundary values, multi-group with master channels, data block splitting (##DL) for 300K records, value-to-text conversions, performance (100K records < 10s), file identification block validation, master channel type/sync verification
- `enhanced_index_conversions.rs` - Index with text conversions, conversion dependency resolution, index persistence with resolved data
- `array_channels.rs` - `##CA` array channels in a hand-built file (packed row-major with per-element invalidation bits, column-major, interleaved stride 2, a dynamic-size array left unexpanded): `Mdf`, local / range-reader / JSON indexes, windows, `FileLayout`, cut
- `list_data.rs` - MDF 4.2 `##LD` storage: hand-built files (equal / offset / chained lists, with and without `##DI`) read identically through `Mdf`, `MdfIndex` (bytes, range reader, JSON), windows, `cut` and `FileLayout`; the converter writes `##LD` + `##DI` only for channels with invalid samples, drops never-set bits, keeps the index build in the metadata prefix and re-converts its own output
- `file_history.rs` - `##FH` history: the writer's entry names mf4-rs and its version; cut / merge keep the source chain and add an entry; corrupt chains (loops, links to non-`##FH` blocks, out-of-range comment links) never fail cut or `FileLayout`
- `column.rs` - Column-oriented conversion: round-trips via `Mdf`, local/range-reader/JSON indexes, layout invariants (metadata prefix, contiguous blocks), tiny memory budget, sharing on/off, re-conversion of a 4.20 file, hand-built unsorted input, corrupt `##DZ` refusal, range-request/byte counts (`CountingReader`) and a real-HTTP `from_url` test (`http` feature)

### Python Column-Oriented Tests (`tests/test_column_oriented.py`)
asammdf-built sources (incl. a VLSD string and a linear conversion) → `to_column_oriented` → asammdf reads the 4.20 output identically (independent check of the remote-master encoding), `Mdf`/`MdfIndex` read identically, HTTP `from_url` request counts. `test_invalidation_columns` covers `##LD` + `##DI` columns (invalid samples read as NaN; asammdf read-back only on asammdf < 8.8, Temp excluded — see the asammdf caveat above). CI runs this file twice: with the latest asammdf and with `asammdf==8.7.2`. Exits 0 when asammdf/numpy are missing.

### Python Compression Tests (`tests/test_compression.py`)
asammdf writes 4.10 / 4.20 files with `compression` 0, 1 (deflate) and 2 (transposed deflate), small fragments, invalidation bits, a conversion and a VLSD string; `Mdf` (file / bytes), `MdfIndex` (file, JSON, `from_url`), windows and `time_range` must equal asammdf's reads, and cut / merge / column conversion keep the values. Exits 0 when asammdf/numpy are missing.

### Python Source Tests (`tests/test_sources.py`)
asammdf writes channel sources and a group `acq_source` (4.10 / 4.20, compressed or not); `ChannelInfo.source` / `GroupInfo.source` must match through `Mdf` (file, bytes), `MdfIndex` (file, JSON, bytes) and after cut / merge / column conversion. Exits 0 when asammdf/numpy are missing.

### Python Attachment Tests (`tests/test_attachments.py`)
asammdf reads mf4-rs attachments (embedded, compressed, MD5) and mf4-rs reads asammdf's (4.10 and 4.20, embedded / compressed / external) through `Mdf`, `MdfIndex`, JSON indexes and `from_url`; cut, merge and column conversion keep them; a channel with `cn_at_reference` links reads correctly. Exits 0 when asammdf/numpy are missing.

### Python Array-Channel Tests (`tests/test_array_channels.py`)
asammdf writes 1-D/2-D/3-D arrays (with a conversion, a lookup map with axes, and invalidation bits) in 4.10 and 4.20 files; every element read by `Mdf` / `MdfIndex` / a JSON index / a window must equal the source arrays and asammdf's whole-array read `get(name).samples[field][:, i, j]`. Not asammdf's per-element `get("Mat[1][0]")`: asammdf 8.8 reads the wrong bytes for elements past the first row of a multi-dimensional array. asammdf drops invalid records of array signals instead of reporting invalidation bits. Exits 0 when asammdf/numpy are missing.

### Python Cross-Compatibility Tests (`tests/test_asammdf_interop.py`)
14 tests verifying interoperability between mf4-rs and asammdf:
- asammdf reads mf4-rs files (basic, multi-group, data block splitting, value-to-text conversions)
- mf4-rs reads asammdf files (basic, all integer types, float types, units/comments)
- Cross-read value matching (both libraries produce identical values)
- Master channel detection by asammdf
- File identification block correctness
- Compressed (##DZ) files read identically by `Mdf` and `MdfIndex`
- Performance sanity checks (write < 30s, 10x read < 10s)

### Unit Tests (`src/blocks/conversion/`)
- `simple_test.rs` - Basic linear, identity, and value-to-text conversions
- `test_deep_chains.rs` - Deep conversion chains (3-level nesting), cycle detection, depth limit enforcement, default conversion resolution

### Test Patterns
- Tests create temporary MDF files, write data, then read back and verify (round-trip testing)
- Decoder tests construct minimal `ChannelBlock` instances and synthetic record bytes
- Index tests verify both direct reads and index-based reads produce identical results

## Common Pitfalls

1. **Don't eagerly load data** - Respect the lazy evaluation pattern; `channel.values()` is the decode trigger
2. **Block alignment** - Writer must maintain 8-byte alignment; `write_block()` handles this automatically
3. **Lifetime management** - API types borrow from `MdfFile`'s mmap; don't try to return them from functions that don't hold the `Mdf`
4. **Address updates** - When modifying writer, ensure block links are updated correctly; forgetting to patch a link produces a broken file
5. **Endianness** - The library enforces little-endian encoding for writing; reading supports both LE and BE data types
6. **Module declarations** - `api` and `parsing` modules are declared inline in `lib.rs`; add new modules there
10. **API drift** - never change the public surface of one language alone; see *Cross-Language API Contract* at the top
7. **Conversion resolution** - When creating indexes, conversions must be resolved with the file's mmap available; after serialization, they work without file data
8. **Data block splitting** - Don't assume a single DT block per channel group; the writer may create multiple fragments linked by a DL block, and other writers may split a record across two fragments. Iterate records through `RecordSections::for_each` (in-memory readers) or `RecordCarry` (sections fed one at a time), never block by block
9. **Record ID** - Many simple files use `record_id_len = 0`, but the code must handle non-zero values (used when multiple channel groups share a data group)

## Comparison with asammdf (Python)

This section documents tested interoperability and differences between `mf4-rs` and `asammdf` 8.7.2 (the dominant open-source Python MDF library). Both libraries produce valid MDF 4.10 files that the other can read.

### Interoperability Status

- **mf4-rs files read by asammdf**: All tested scenarios work correctly, including multi-group files, data block splitting via `##DL`, and value-to-text conversions (conversion type 7)
- **asammdf files read by mf4-rs**: Works, including compressed (`##DZ`, plain and transposed) files. asammdf adds an auto-generated lowercase `time` master channel per group (in addition to any user-created `Time` channel), so mf4-rs sees one extra channel per group.
- **Value accuracy**: Both produce correct values when cross-reading. All standard integer and float data types (uint8-64, int8-64, float32, float64) round-trip correctly

### Key Structural Differences

| Aspect | mf4-rs | asammdf |
|--------|--------|---------|
| **Default float precision** | 32-bit (`default_bits()` returns 32 for FloatLE) | 64-bit (uses numpy float64) |
| **Master channel** | User-created channel marked as master via `set_time_channel()` | Auto-generates a separate lowercase `time` channel per group |
| **Channel group name** | `add_channel_group(name)` writes the name as the `##CG` acquisition name (`##TX`); `set_channel_group_comment` writes the comment | Writes `comment` and `acq_name` to `##CG` metadata block |
| **File header timestamp** | Set to current time by `init_mdf_file` (override with `set_start_time`) | Sets to current time at file creation |
| **File history (`##FH`)** | One entry per write (`<TX>created</TX>`, `tool_id`/`tool_vendor` `mf4-rs`, `tool_version` = crate version); cut / merge keep the source history and add an entry | Writes `##FH` block with tool info |
| **Metadata blocks (`##MD`)** | Only the `##FH` history comment (group comments are `##TX`) | Writes XML `##MD` blocks for group comments |
| **File size** | ~2.5x smaller for equivalent data (fewer metadata blocks, 32-bit defaults) | Larger due to 64-bit types, extra channels, and metadata |
| **Program ID** | `mf4-rs` | `amdf8.7.` |

### Feature Comparison

| Feature | mf4-rs | asammdf |
|---------|--------|---------|
| MDF versions | 4.1+ only | MDF 2.x, 3.x, 4.x (full spec) |
| Compression (`##DZ`) | Read (deflate + transposition; `Mdf`, `MdfIndex`, cut, merge, column conversion); writer does not compress | Full support (deflate + transposition) |
| VLSD channels | Read support via `##SD`/`##DL` chains | Full read/write support |
| Array channels (`##CA`) | Read: CN-template fixed-size arrays as element channels `Name[i][j]` (no writing; CG/DG templates, dynamic sizes and nested compositions unsupported) | Full read/write, arrays as n-D samples |
| MDF 4.2 `##LD`/`##DV`/`##DI` | Read (`Mdf`, `MdfIndex`, cut) and written by `to_column_oriented` for columns with invalid samples | ≥ 8.8.0: cannot parse `##LD`; ≤ 8.7.2: reads `##LD`, but `##LD`+`##DI` only for 1-byte values |
| Conversions | All 12 types implemented, chained resolution | All types, same spec coverage |
| Bus logging (CAN/LIN/FlexRay) | No bus-specific support | Full bus extraction and decoding |
| Attachments | Read embedded (incl. compressed, MD5-checked) and list external ones; write embedded (`add_attachment`); kept by cut/merge/column conversion | Read/write embedded and referenced files |
| Events/triggers | Not supported | Full support |
| Signal processing | `cut_mdf_by_time()`, `merge_files()` only | Cut, resample, filter, concatenate, stack |
| Export formats | JSON index only | CSV, HDF5, Excel, Parquet, MDF3 |
| Remote file access | `ByteRangeReader` trait (HTTP/S3 pluggable) | Not supported |
| JSON index system | Yes (unique to mf4-rs) | No equivalent |
| Byte range calculation | Yes (for HTTP range requests) | No equivalent |
| Data block auto-splitting | Yes (at 4MB boundary) | Yes |
| String channels (write) | `add_string_channel` / text types via `add_channel` (variable-length), in all three languages | Via numpy byte-string arrays |

### Python API Surface

| Class | mf4-rs | asammdf |
|-------|--------|---------|
| Reader | `Mdf` - name-based contract API (`groups`, `group`, `channel`, `read`→`Signal`, `values`→numpy, `time_range`, `conversion`, `__getitem__`) | `MDF` - 58+ methods |
| Writer | `MdfWriter` - 19 contract methods | `MDF.append()` + `Signal` (numpy-based) |
| Index | `MdfIndex` - name-based, source-aware (`from_url`/`source`), lazy `read`→`Signal` / `values`→numpy, windowed reads | No equivalent |

### Performance (100K records, 4 x f64 channels)

**Rust API (native, --release):**

| Operation | Time |
|-----------|------|
| `write_record()` loop | ~0.008s |
| `write_records()` bulk | ~0.013s |
| `write_records_u64()` bulk | ~0.009s |
| Read all channels | ~0.006s |

**Python API comparison (same data):**

Measured 2026-07 with 1M records × 4 f64 channels + time (see `review/bench.py`):

| Operation | mf4-rs Python bindings | asammdf |
|-----------|------------------------|---------|
| Write bulk (`write_columns` / `append+save`) | ~0.06s | ~0.3-0.5s |
| Write record-at-a-time loop | ~1.2-1.4 µs/record | n/a |
| Read 4 channels → numpy (`values` / `.samples`) | ~0.03-0.05s | ~0.1s |
| Read 4 channels → pandas Series (`read().to_series()`, DatetimeIndex) | ~0.15-0.19s | n/a (raw seconds only) |
| Cold single-channel read (JSON index vs open+get) | ~0.007s | ~0.03s |

`read()` builds numeric signals through a numpy fast path and `to_series()` constructs the
DatetimeIndex from a Rust-computed `datetime64[ns]` array; only channels with
text/bytes values fall back to per-object conversion. `Mdf.read`/`Mdf.values`
release the GIL during decoding.

### Recommended Improvements Based on Comparison

1. **64-bit float default**: `add_float_channel()` writes 64-bit; the generic `add_channel` with `FloatLE` still defaults to 32 bits via `default_bits()`
2. **Unsorted files via index**: index-based VLSD reads are now supported (string/byte-array VLSD channels resolve through `read()` / `values()`; `byte_ranges()` still refuses them). Unsorted data groups are still refused with a clear error; implementing them would unlock CANedge-style bus logs
