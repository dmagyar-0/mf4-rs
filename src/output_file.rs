//! Writing an output file without touching what is there until it is complete.

use std::fs::{File, Metadata, OpenOptions};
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
/// An output that exists but is not a regular file (a device) cannot be
/// replaced, so it is written directly; that fails where it cannot seek (a pipe). So is an existing file in a
/// directory where the caller may not create or replace files, unless it is
/// one of the `inputs`; a failed write then does lose its old contents.
pub(crate) fn replace_file<T>(
    output: &Path,
    inputs: &[&Path],
    write: impl FnOnce(File) -> Result<T, MdfError>,
) -> Result<T, MdfError> {
    let failed = |e| MdfError::at_path(e, "write", output);
    let target = resolve_links(output)?;
    let mut existing = None;
    if target.exists() {
        // Fails for a directory and for a file the caller may not write.
        let file = OpenOptions::new().write(true).open(&target).map_err(failed)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return write(file);
        }
        existing = Some(metadata);
    }
    let may_overwrite = |e: &std::io::Error| {
        e.kind() == std::io::ErrorKind::PermissionDenied
            && existing
                .as_ref()
                .is_some_and(|m| !inputs.iter().any(|i| may_be_same_file(i, m)))
    };

    let (file, temp) = match TempFile::create_in(directory_of(&target), existing.is_some()) {
        Ok(created) => created,
        Err(e) if may_overwrite(&e) => {
            let file = OpenOptions::new().write(true).truncate(true).open(&target);
            return write(file.map_err(failed)?);
        }
        Err(e) => return Err(failed(e)),
    };
    let result = write(file)?;
    if let Some(metadata) = &existing {
        keep_owner(&temp.0, metadata);
        std::fs::set_permissions(&temp.0, metadata.permissions())?;
    }
    match std::fs::rename(&temp.0, &target) {
        // E.g. another user's file in a sticky directory.
        Err(e) if may_overwrite(&e) => {
            std::fs::copy(&temp.0, &target)?;
        }
        renamed => renamed?,
    }
    Ok(result)
}

/// The file `output` names once every symbolic link is followed, so that the
/// target is replaced and not a link. The target need not exist.
fn resolve_links(output: &Path) -> Result<PathBuf, MdfError> {
    if let Ok(path) = std::fs::canonicalize(output) {
        return Ok(path);
    }
    let mut path = output.to_path_buf();
    for _ in 0..40 {
        match std::fs::read_link(&path) {
            Ok(link) => path = directory_of(&path).join(link),
            Err(_) => return Ok(path),
        }
    }
    Err(std::io::Error::other(format!("too many symbolic links at '{}'", output.display())).into())
}

/// Whether `input` is, or cannot be ruled out to be, the file `output`
/// describes.
#[cfg(unix)]
fn may_be_same_file(input: &Path, output: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(input).map_or(true, |m| (m.dev(), m.ino()) == (output.dev(), output.ino()))
}

#[cfg(not(unix))]
fn may_be_same_file(_: &Path, _: &Metadata) -> bool {
    true
}

/// Give the file at `path` the owner of the file it replaces, if allowed.
#[cfg(unix)]
fn keep_owner(path: &Path, replaced: &Metadata) {
    use std::os::unix::fs::MetadataExt;
    let _ = std::os::unix::fs::chown(path, Some(replaced.uid()), Some(replaced.gid()));
}

#[cfg(not(unix))]
fn keep_owner(_: &Path, _: &Metadata) {}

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
    /// With `private`, only the owner may read the file: what it replaces may
    /// be private, and gives it its permissions only at the end.
    fn create_in(dir: &Path, private: bool) -> std::io::Result<(File, TempFile)> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        loop {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!(".mf4-rs-{}-{n}.tmp", std::process::id()));
            // `create_new` never opens a file (or link) someone else made.
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            if private {
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            }
            #[cfg(not(unix))]
            let _ = private;
            match options.open(&path) {
                Ok(file) => return Ok((file, TempFile(path))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn a_private_file_is_replaced_by_a_private_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let mode = replace_file(&path, &[], |file| Ok(file.metadata()?.mode() & 0o777)).unwrap();
        assert_eq!(mode, 0o600);
    }
}
