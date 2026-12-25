//! `cut`, `merge` and `to_column_oriented` may write onto one of their inputs
//! (same path, symbolic link or hard link), and a failed call leaves an
//! existing output untouched. Truncating a mapped input destroyed it and could
//! kill the process with SIGBUS.

use std::path::Path;

use mf4_rs::{ColumnData, ColumnOptions, Mdf, MdfError, MdfWriter, cut_mdf_by_time, merge_files, to_column_oriented};

const N: usize = 60_000;

fn write(path: &Path, first: f64) {
    let mut w = MdfWriter::new(path.to_str().unwrap()).unwrap();
    w.init_mdf_file().unwrap();
    w.set_start_time(1_700_000_000_000_000_000).unwrap(); // merged as they are
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_time_channel(&g, "t").unwrap();
    w.add_float_channel(&g, "A").unwrap();
    w.start_data_block(&g).unwrap();
    let t: Vec<f64> = (0..N).map(|i| first + i as f64).collect();
    let a: Vec<f64> = t.iter().map(|t| t * 2.0).collect();
    w.write_columns(&g, &[ColumnData::F64(&t), ColumnData::F64(&a)])
        .unwrap();
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
}

fn values(path: &Path) -> Vec<f64> {
    Mdf::from_file(path.to_str().unwrap())
        .unwrap()
        .values("A", None)
        .unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

type Op = fn(&str, &str, &str) -> Result<(), MdfError>;

/// Every operation as `(input, other input, output)`, with the values of `A`
/// it must produce.
fn operations() -> Vec<(&'static str, Op, Vec<f64>)> {
    let all = |from: usize, n: usize| (from..from + n).map(|i| i as f64 * 2.0);
    vec![
        (
            "cut",
            |i, _, o| cut_mdf_by_time(i, o, 10.0, 50_000.0),
            all(10, 49_991).collect(),
        ),
        ("merge first", |i, x, o| merge_files(o, i, x), all(0, 2 * N).collect()),
        (
            "merge second",
            |i, x, o| merge_files(o, x, i),
            all(N, N).chain(all(0, N)).collect(),
        ),
        (
            "column",
            |i, _, o| to_column_oriented(i, o, &ColumnOptions::default()).map(|_| ()),
            all(0, N).collect(),
        ),
    ]
}

#[test]
fn output_may_be_the_input() {
    for (name, op, expected) in operations() {
        for via in ["path", "symlink", "hardlink"] {
            let dir = tempfile::tempdir().unwrap();
            let [input, other, link] = ["a.mf4", "b.mf4", "link.mf4"].map(|n| dir.path().join(n));
            write(&input, 0.0);
            write(&other, N as f64);
            let output = match via {
                "path" => &input,
                #[cfg(unix)]
                "symlink" => {
                    std::os::unix::fs::symlink("a.mf4", &link).unwrap();
                    &link
                }
                "hardlink" => {
                    std::fs::hard_link(&input, &link).unwrap();
                    &link
                }
                _ => continue,
            };
            let before = names(dir.path());
            op(
                input.to_str().unwrap(),
                other.to_str().unwrap(),
                output.to_str().unwrap(),
            )
            .unwrap_or_else(|e| panic!("{name} via {via}: {e}"));

            assert_eq!(values(output), expected, "{name} via {via}");
            assert_eq!(names(dir.path()), before, "{name} via {via}: leftover files");
            if via == "symlink" {
                // The link still is one, and the file it names was replaced.
                assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
                assert_eq!(values(&input), expected);
            }
            if via == "hardlink" {
                assert_eq!(values(&input).len(), N, "{name}: the input's own name keeps its data");
            }
        }
    }
}

#[test]
fn a_failed_call_keeps_the_existing_output() {
    for (name, op, _) in operations() {
        let dir = tempfile::tempdir().unwrap();
        let [input, other, output] = ["bad.mf4", "b.mf4", "out.mf4"].map(|n| dir.path().join(n));
        // Metadata is intact, but the data block is cut off, so the error
        // comes after writing has started.
        write(&input, 0.0);
        let len = std::fs::metadata(&input).unwrap().len();
        std::fs::File::options()
            .write(true)
            .open(&input)
            .unwrap()
            .set_len(len / 2)
            .unwrap();
        write(&other, 0.0);
        std::fs::write(&output, b"keep me").unwrap();
        let before = names(dir.path());
        let r = op(
            input.to_str().unwrap(),
            other.to_str().unwrap(),
            output.to_str().unwrap(),
        );
        assert!(r.is_err(), "{name}");
        assert_eq!(std::fs::read(&output).unwrap(), b"keep me", "{name}");
        assert_eq!(names(dir.path()), before, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn output_file_details_are_kept() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let [input, output] = ["a.mf4", "out.mf4"].map(|n| dir.path().join(n));
    write(&input, 0.0);
    let cut = |o: &Path| cut_mdf_by_time(input.to_str().unwrap(), o.to_str().unwrap(), 0.0, 9.0);

    // The permissions of a replaced file.
    std::fs::write(&output, b"old").unwrap();
    std::fs::set_permissions(&output, PermissionsExt::from_mode(0o640)).unwrap();
    cut(&output).unwrap();
    assert_eq!(output.metadata().unwrap().permissions().mode() & 0o777, 0o640);

    // A dangling link creates the file it names.
    let link = dir.path().join("dangling.mf4");
    std::os::unix::fs::symlink("new.mf4", &link).unwrap();
    cut(&link).unwrap();
    assert_eq!(values(&dir.path().join("new.mf4")).len(), 10);

    // A device is written to, not replaced; a directory is an error.
    cut(Path::new("/dev/null")).unwrap();
    assert!(!Path::new("/dev/null").metadata().unwrap().is_file());
    assert!(cut(dir.path()).is_err());
}

/// Every link of a chain is followed, also when the file at its end does not
/// exist yet, and a loop of links is an error.
#[cfg(unix)]
#[test]
fn dangling_links_are_followed() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n);
    write(&at("in.mf4"), 0.0);
    symlink("new.mf4", at("l1")).unwrap();
    symlink("l1", at("l2")).unwrap();
    symlink("b", at("a")).unwrap();
    symlink("a", at("b")).unwrap();
    let cut =
        |to: &str| mf4_rs::cut::cut_mdf_by_time(at("in.mf4").to_str().unwrap(), at(to).to_str().unwrap(), 0.0, 1e9);
    cut("l2").unwrap();
    assert_eq!(values(&at("new.mf4")), values(&at("in.mf4")));
    assert!(at("l1").symlink_metadata().unwrap().is_symlink());
    assert!(cut("a").is_err());
    assert!(at("b").symlink_metadata().unwrap().is_symlink());
}
