---
paths:
  - "src/api/**"
  - "src/types.rs"
  - "src/signal.rs"
  - "src/error.rs"
  - "src/lib.rs"
---

# Reader API layer

- `Mdf` (`mdf.rs`) - Whole-file reader; wraps `MdfFile`. Contract methods: `from_file` / `from_bytes` / `from_url` (`http` feature), `groups()`, `group(name)`, `channel(name, group)`, `channel_names()`, `start_time_ns()`, `read(name, options)`, `read_many(names, options)`, `values(name, options)`, `time_range(name, group)`, `conversion(name, group)`, `attachments()` → `Vec<AttachmentInfo>`, `attachment_data(index)` → `Vec<u8>`, `file_layout()`. Lookups with a group search **every** group carrying that name (column-oriented files have one group per signal, all named after the source group), then the time groups those reference under another name (a shared time axis carries only one source group's name). `group(name)` merges a column file's per-signal groups (and untimed one-channel groups of the same name) back into the source group (`types::logical_group_members` / `merge_group_infos`, shared with `MdfIndex`); `groups()` stays physical. Names are read once per file into a lookup table (`Lookup`: names by group, first channel by name, groups by name); an unreadable name block is re-read by the lookup that reaches it, so it still reports its error. Reads go through `Channel::prepare` → `PreparedChannel` (records located, VLSD stream located, conversion resolved once) and decode **only the records a window selects** (`Mdf::record_window`: a time window is searched on the master with `types::search_time_window`, probing single records, exactly as `MdfIndex` does); `time_range` decodes two records. `read_many` shares decoded time axes and located windows between its channels (`Batch`) and reads large selections on several threads.
- `src/types.rs` - the contract's plain data types: `GroupInfo`, `ChannelInfo` (both with `source: Option<SourceInfo>`), `SourceInfo` (`##SI`: name, path, comment, `source_type` / `bus_type` names, `simulated`; read leniently — an unreadable `##SI` is `None` — by `parsing::source_info`, which re-exports it), `ConversionInfo` (`From<&ConversionBlock>`), `TimeRange`, `ReadOptions` (builder: `.group()`, `.time()`, `.records()`, `.raw()` — skip the channel's conversion; timestamps and time windows stay physical), plus the crate-internal `Window` (validated `ReadOptions`), `resolve_records` and `search_time_window`. All bindings serialise these same structs.
- `Signal` (`src/signal.rs`) - `{ name, unit, timestamps: Vec<f64>, values: Vec<Option<DecodedValue>> }`, with `values_f64()` / `has_timestamps()`.
- Underneath the contract (Rust-only block access): `Mdf::channel_groups()` → `ChannelGroup` (`channel_group.rs`: `name()`, `comment()`, `source()`, `channels()`, `master_channel()` — local master, or the MDF 4.2 remote master via `cg_cg_master` — `read(name)`, `info()`) → `Channel` (`channel.rs`: `name()`, `unit()`, `comment()`, `source()`, `conversion()`, `decoded_values()` → `Vec<Option<DecodedValue>>`, `values()` → `Vec<f64>`, `info()`). `Mdf::find_channel(name, group)` returns a `Channel`.
- All block-wrapper types carry lifetime `'a` tied to the memory-mapped file owned by `Mdf`
- `src/lib.rs` declares the `api` and `parsing` modules inline: add new submodules there. The crate-root `pub use` list is part of the contract (`module_exports.rust` in `docs/api-contract.json`).
- Errors (`src/error.rs`):
  - `ChannelNotFound { name, group }` - Raised by every data operation for an unknown channel (the contract's one error rule); build with `MdfError::channel_not_found(name, group)`
  - `InvalidArgument` - Unusable `ReadOptions` (mixed windows, record window past the end) or an unknown data-type name
