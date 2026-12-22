---
paths:
  - "src/python.rs"
  - "src/bin/stub_gen.rs"
  - "python/**"
  - "pyproject.toml"
  - "tests/*.py"
---

# Python bindings (`src/python.rs`)

- Built with the `pyo3` feature (`[tool.maturin]` in `pyproject.toml`), PyO3 0.21. The API is listed in `docs/API.md`.
- Wrapper structs are named `Py…` (`PyMDF`, `PyMdfIndex`, `PyMdfWriter`, `PySignal`); `#[pyclass(name = "…")]` drops the prefix for Python.
- Keep them thin: convert arguments (`ReadOptions::from_parts`), call the Rust contract method, convert the result (`PySignal::new`, `conversion_to_py`, `time_range_to_py`). No lookup or decoding logic belongs here.
- `PyMdfWriter` keeps only a per-group cache of channel data types (`record_types`, filled by `start_data_block`) to coerce plain Python values in `write_record`
- `MdfWriter` (struct `PyMdfWriter`) - delegates to the Rust contract writer; IDs are the Rust ids. `write_record(group, values)` takes **plain Python values**, classified into `PlainValue` and coerced per channel data type by the core `simple::record_value` (shared with wasm; booleans, fractions into integer channels and out-of-range values are refused); `write_columns(group, columns)` infers each numpy array's dtype (`float64` / `float32` / `uint64` / `int64`). Also `set_start_time`, `add_linear_conversion`, `add_value_to_text_conversion`. `add_channel(group, name, data_type)` takes the canonical data-type **string** (`DataType::from_name`).
- `Signal` (struct `PySignal`) - `name`, `unit`, `timestamps` (numpy `float64`), `values` (numpy `float64`, or an `object` array for text/bytes), `__len__`, `to_series()` (pandas Series; `DatetimeIndex` from a Rust-computed `datetime64[ns]` array when the file has a start time)
- Exceptions: `MdfException` (base) and `ChannelNotFoundError(MdfException)`, mapped in `impl From<MdfError> for PyErr`
- There are **no** `DecodedValue` / `DataType` wrapper classes and no `create_*` helper functions any more.
- pyo3-stub-gen 0.7 cannot handle `#[pyo3(signature = …)]` defaults, so trailing `Option<T>` arguments rely on PyO3 0.21's implicit `None` default and `src/bin/stub_gen.rs` post-processes the stub to add `= None` and the exception classes.
- Index reads and `Mdf.read` / `Mdf.values` release the GIL while decoding; keep it that way.
- `PyMDF` boxes the `Mdf` to avoid lifetime issues.

## Stubs

The Python wheel ships `.pyi` type stubs (`python/mf4_rs/_mf4_rs.pyi` and `python/mf4_rs/__init__.pyi`) so IDEs can show parameter names, types, and `///` docstrings on hover. They are generated from the `#[gen_stub_*]` macros in `src/python.rs` by a `stub_gen` binary. **Commit the regenerated stubs whenever you change a Python-facing signature or docstring.**

```bash
cargo run --features pyo3 --bin stub_gen
```

When adding a new `#[pyclass]`, `#[pymethods]`, or `#[pyfunction]`, place a matching `#[gen_stub_pyclass]` / `#[gen_stub_pymethods]` / `#[gen_stub_pyfunction]` (or `#[gen_stub_pyclass_enum]` for complex enums) **immediately above** the pyo3 attribute. `#[gen_stub_pymethods]` cannot be combined with `#[gen_stub_pyclass_enum]` in pyo3-stub-gen 0.7 — leave the `#[pymethods]` impl for a complex enum unannotated (its variants still appear in the stub).
