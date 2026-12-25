---
paths:
  - "src/python.rs"
  - "src/bin/stub_gen.rs"
  - "python/**"
  - "pyproject.toml"
  - "tests/*.py"
---

# Python bindings (`src/python.rs`)

- Wheels are built with the `abi3` feature (`[tool.maturin]` in `pyproject.toml`): the bindings (`pyo3`) plus PyO3's stable ABI from Python 3.8 on. Do not put `abi3-py38` on `pyo3` itself: the stub generator needs a 3.10 API. The API is listed in `docs/API.md`.
- Wrapper structs are named `Py…` (`PyMDF`, `PyMdfIndex`, `PyMdfWriter`, `PySignal`); `#[pyclass(name = "…")]` drops the prefix for Python.
- Keep them thin: convert arguments (`ReadOptions::from_parts`), call the Rust contract method, convert the result (`PySignal::new`, `conversion_to_py`, `time_range_to_py`). No lookup or decoding logic belongs here.
- `write_record` goes through the core `write_plain_record`, which checks the open block and the value count and asks the binding for each value; the binding keeps no per-group state
- `MdfWriter` (struct `PyMdfWriter`) - delegates to the Rust contract writer; IDs are the Rust ids. `write_record(group, values)` takes **plain Python values**, classified into `PlainValue` and coerced per channel data type by the core `simple::record_value` (shared with wasm; booleans, fractions into integer channels and out-of-range values are refused); `write_columns(group, columns)` infers each numpy array's dtype (`float64` / `float32` / `uint64` / `int64`). Also `set_start_time`, `add_linear_conversion`, `add_value_to_text_conversion`. `add_channel(group, name, data_type)` takes the canonical data-type **string** (`DataType::from_name`).
- `Signal` (struct `PySignal`) - `name`, `unit`, `timestamps` (numpy `float64`), `values` (numpy `float64`, or an `object` array for text/bytes), `__len__`, `to_series()` (pandas Series; `DatetimeIndex` from a Rust-computed `datetime64[ns]` array when the file has a start time)
- Exceptions: `MdfException` (base) and `ChannelNotFoundError(MdfException)`, mapped in `impl From<MdfError> for PyErr`
- File errors name the file: `MdfError::at_path` (opening, creating) and `in_file` (parsing) in the core
- Everything that reads or writes files releases the GIL (`py.detach`). `from_bytes` copies the bytes first and does not
- There are **no** `DecodedValue` / `DataType` wrapper classes and no `create_*` helper functions any more.
- Every method or function with optional arguments needs `#[pyo3(signature = (…, x=None))]`; PyO3 has no implicit default for `Option<T>`. `src/bin/stub_gen.rs` adds only the exception classes, which the macros do not know.
- Index reads and `Mdf.read` / `Mdf.values` release the GIL while decoding; keep it that way.
- `PyMDF` boxes the `Mdf` to avoid lifetime issues.

## Stubs

The Python wheel ships `.pyi` type stubs (`python/mf4_rs/_mf4_rs.pyi` and `python/mf4_rs/__init__.pyi`) so IDEs can show parameter names, types, and `///` docstrings on hover. They are generated from the `#[gen_stub_*]` macros in `src/python.rs` by a `stub_gen` binary. **Commit the regenerated stubs whenever you change a Python-facing signature or docstring.**

```bash
cargo run --features stubs --bin stub_gen
```

When adding a new `#[pyclass]`, `#[pymethods]`, or `#[pyfunction]`, place a matching `#[cfg_attr(feature = "stubs", gen_stub_pyclass)]` / `gen_stub_pymethods` / `gen_stub_pyfunction` **immediately above** the pyo3 attribute. The `stubs` feature exists only for the generator; it is not part of the wheels.
