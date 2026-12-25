# CLAUDE.md

`mf4-rs` reads, writes, indexes, cuts, merges and column-converts ASAM MDF 4 measurement files. It is a Rust crate (edition 2024) with Python bindings (PyO3, `src/python.rs`) and WebAssembly/TypeScript bindings (`src/wasm.rs` + `js/`), released together to crates.io, PyPI and npm.

Details for each area are in `.claude/rules/*.md` and load when you open a matching file. If you only search an area, or edit it from the shell, read its rule file first:

| Rule file | Covers |
|---|---|
| `api.md` | `src/api/`, `types.rs`, `signal.rs`, `error.rs`, `lib.rs` |
| `writer.md` | `src/writer/` |
| `blocks-parsing.md` | `src/blocks/` (incl. conversions), `src/parsing/` |
| `index.md` | `src/index/`, `src/io/` (range readers, HTTP), `fragments.rs` |
| `file-operations.md` | `column.rs`, `cut.rs`, `merge.rs`, `attachment.rs` |
| `python-bindings.md` | `src/python.rs`, stubs, `python/`, Python tests |
| `wasm-typescript.md` | `src/wasm.rs`, `js/` |
| `tests.md` | `tests/` |

**Keeping this file short:** when a feature adds knowledge that the code does not make obvious, put it in the matching rule file. Add to this file only what applies to every task. Don't record line counts, test lists or method lists; they go stale.

Open findings from the December 2026 audit (safety, duplication, architecture, speed) are in `review/2026-12-audit/README.md`, with evidence, fixes and a status per finding. Update the status when you resolve one. A second audit, with the decisions still open, is in `review/2026-12-audit-2/README.md`.

## Commit and PR titles

PRs are squash-merged, so **the PR title becomes the commit on `main`**, and `.github/workflows/release.yml` parses it to compute the version bump, then tags and publishes to all three registries. `.github/workflows/pr-title.yml` lints it.

Format: `<type>(<optional scope>)<!>: <description>`. The description is imperative and starts with an alphanumeric character.

| Type | Release |
|---|---|
| any `<type>!:` (a `BREAKING CHANGE:` footer in the PR body does not count) | major |
| `feat` (user-visible addition to the Rust, Python or TypeScript API) | minor |
| `fix`, `perf` | patch |
| `chore`, `docs`, `refactor`, `test`, `ci`, `build`, `style` | none |

- Mark a change as breaking only when a public API changes incompatibly.
- **Never hand-edit** the `version` fields in `Cargo.toml`, `pyproject.toml`, `js/package.json` or `js/package-lock.json`, or add release sections to `CHANGELOG.md`. The release workflow owns them.

## Cross-language API contract

Rust, Python and TypeScript expose **one API**: the same `Mdf`, `MdfIndex` and `MdfWriter` classes, methods, types and behaviour. It is specified in `docs/API.md` and, machine-readable in snake_case, in `docs/api-contract.json` (TypeScript camelCases it). A contract test per language checks names against the JSON, and behaviour against `tests/contract/golden.json` using the calls in `tests/contract/scenario.json`.

1. **Never add, rename or remove a public method, property, type field, function or export in one language only.** Change `docs/api-contract.json` and `docs/API.md` first, then Rust (`src/api/mdf.rs`, `src/index/`, `src/writer/mdf_writer/simple.rs`, `src/types.rs`), `src/python.rs` (regenerate the stubs) and `src/wasm.rs` + `js/src/`, then run all three contract tests.
2. A name that can only exist in one language (Rust `channel_groups`, TypeScript `dispose`, Python `Signal.to_series`) goes under that language's `extra` in the contract.
3. **The bindings are thin shells.** Lookups, windows, time ranges, conversions, channel bookkeeping and `write_record` coercion (`simple::record_value`) live in the Rust core. Bindings only convert arguments and results.
4. The vocabulary is fixed:
   - `read` → `Signal` (values + timestamps); `values` → plain `f64` numbers (`NaN` for invalid or non-numeric).
   - `group` is always an option, never a required positional argument or an `_in` suffix. It is a group name **or** a position in `groups()` (Rust `GroupRef`, Python `str | int`, TypeScript `string | number`); a position is the only way to reach a group whose name is missing or repeated.
   - Metadata lookups (`group`, `channel`) return nothing for an unknown name. Data operations fail with *channel not found* (`MdfError::ChannelNotFound` / `ChannelNotFoundError`).
5. Rust has no optional arguments, so they are passed explicitly: `channel("Speed", None)`, `channel("Speed", "Engine")`, `channel("Speed", 2usize)`, `read("Speed", None)`, `read("Speed", &options)`. Do **not** add `_with` / `_in` variants of contract methods. Zero-argument accessors are methods in Rust and TypeScript, properties in Python.
6. Regenerate the golden file (`UPDATE_GOLDEN=1 cargo test --test api_contract`) only for intended changes, and add a case to `scenario.json` for new behaviour.

## Build and test

CI (`.github/workflows/tests.yml`) runs all three suites on every PR and before a release, and the lints and `cargo audit` on every PR.

```bash
# Rust: always run after a code change. The http feature adds the URL-read tests.
cargo test --features http
cargo fmt && cargo clippy --all-targets --features http -- -D warnings   # CI gates, also with pyo3 and wasm
cargo test --test api_contract        # contract only

# Python: run after changing the bindings or the file format.
python3 -m venv .venv && source .venv/bin/activate
pip install maturin asammdf pandas numpy
maturin develop --release
python tests/test_api_contract.py     # contract; the other tests/test_*.py run the same way
cargo run --features stubs --bin stub_gen   # commit the stubs; CI fails when they are stale

# TypeScript: run after changing src/wasm.rs or js/. Needs wasm-pack and the
# wasm32-unknown-unknown target; npm test covers both the Node and web builds.
cargo check --features wasm           # quick compile check
cd js && npm ci
npm run build:wasm && npm run build:wasm:web && npm run build && npm run build:web
npm test
```

## Invariants that apply everywhere

- **Stay lazy.** Files are memory-mapped; metadata calls never decode sample data. Only `read` / `values` (and `Channel::decoded_values()` / `values()`) do.
- **A group's data blocks are one byte stream.** Data may be split over many blocks, and a record may straddle two of them. Iterate with `RecordSections::for_each` (in memory) or `RecordCarry` (sections fed one at a time), never block by block.
- **`Mdf` and `MdfIndex` must give identical results** for the same file, including windows, invalid samples, VLSD, compressed and array channels.
- **Never trust the file.** Corrupt, truncated or cyclic block chains must give an error (or be skipped where the rule file says so), never a panic, an endless loop or an unbounded allocation.
- **Writing** is little-endian with 8-byte-aligned blocks; reading supports both byte orders.
- asammdf is the interoperability reference. Tested differences are in `docs/asammdf-comparison.md`; its `##LD` and array-channel bugs are in `file-operations.md` and `tests.md`.
