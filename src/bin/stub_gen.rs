//! Generate Python type stubs (`.pyi`) for the `mf4_rs` Python module.
//!
//! Run with:
//!     cargo run --features stubs --bin stub_gen
//!
//! Reads the `#[gen_stub_*]`-annotated declarations in `src/python.rs` and
//! emits a `.pyi` file inside the Python source tree configured in
//! `pyproject.toml` (`[tool.maturin] python-source`). Commit the generated
//! file together with any signature changes.
//!
//! The exception classes, which the macros do not know, are added here.

use std::path::Path;

const STUB: &str = "python/mf4_rs/_mf4_rs.pyi";

const EXCEPTIONS: &str = r#"
class MdfException(Exception):
    r"""
    Base class of every error raised by mf4_rs.
    """
    ...

class ChannelNotFoundError(MdfException):
    r"""
    Raised by data operations (``read``, ``values``, ``time_range``,
    ``conversion``, ``byte_ranges``) when the named channel does not exist.
    Metadata lookups (``group``, ``channel``) return ``None`` instead.
    """
    ...
"#;

fn main() -> pyo3_stub_gen::Result<()> {
    let stub = mf4_rs::python::stub_info()?;
    let modules = stub.modules.values().filter(|m| !m.is_empty());
    let text: String = modules.map(ToString::to_string).collect();
    // `StubInfo::generate` would write a package `_mf4_rs/__init__.pyi`.
    let text = text.replacen(
        "__all__ = [\n",
        "__all__ = [\n    \"MdfException\",\n    \"ChannelNotFoundError\",\n",
        1,
    );
    std::fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(STUB),
        text.trim_end().to_string() + "\n" + EXCEPTIONS,
    )?;
    Ok(())
}
