//! Writing an output file without touching what is there until it is complete.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::MdfError;

/// Create the file at `output` with `write`, replacing an existing one only
/// when `write` succeeds.
///
/// `write` gets a new temporary file in the output's directory, which is then
/// renamed to `output`. So `output` may be one of the files `write` reads
/// (also through a symbolic or hard link): truncating a file that is memory
/// mapped would destroy the input and kill the process with `SIGBUS`. On an
/// error, nothing is left behind and an existing file keeps its contents.
///
/// `write` must drop every mapping of the inputs before it returns: Windows
/// refuses to replace a mapped file.
///
/// An output that exists but is not a regular file (a device or a pipe)
/// cannot be replaced, so it is written directly.
pub(crate) fn replace_file<T>(
    output: &Path,
    write: impl FnOnce(File) -> Result<T, MdfError>,
) -> Result<T, MdfError> {
    // Follow a symbolic link, so that its target is replaced and not the link.
    let target = match std::fs::canonicalize(output) {
        Ok(path) => path,
        Err(_) => match std::fs::read_link(output) {
            // A dangling link: create the file it names.
            Ok(link) => directory_of(output).join(link),
            Err(_) => output.to_path_buf(),
        },
    };

    let mut permissions = None;
    if target.exists() {
        // Fails for a directory and for a file the caller may not write.
        let existing = OpenOptions::new().write(true).open(&target)?;
        let metadata = existing.metadata()?;
        if !metadata.is_file() {
            return write(existing);
        }
        permissions = Some(metadata.permissions());
    }

    let (file, temp) = TempFile::create_in(directory_of(&target))?;
    let result = write(file)?;
    if let Some(permissions) = permissions {
        std::fs::set_permissions(&temp.0, permissions)?;
    }
    std::fs::rename(&temp.0, &target)?;
    Ok(result)
}

fn directory_of(path: &Path) -> &Path {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// Removes the file when dropped. After the rename the name no longer exists,
/// so dropping does nothing.
struct TempFile(PathBuf);

impl TempFile {
    fn create_in(dir: &Path) -> Result<(File, TempFile), MdfError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        loop {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!(".mf4-rs-{}-{n}.tmp", std::process::id()));
            // `create_new` never opens a file (or link) someone else made.
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((file, TempFile(path))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
