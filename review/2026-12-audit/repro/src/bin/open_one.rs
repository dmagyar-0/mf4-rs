use mf4_rs::*;
struct S(Vec<u8>);
impl mf4_rs::index::ByteRangeReader for S {
    type Error = error::MdfError;
    fn read_range(&mut self, o: u64, l: u64) -> Result<Vec<u8>, error::MdfError> {
        o.checked_add(l)
            .and_then(|e| self.0.get(o as usize..e as usize))
            .map(|s| s.to_vec())
            .ok_or(error::MdfError::InvalidArgument("r".into()))
    }
}
fn main() {
    std::fs::create_dir_all("/tmp/mf4-audit").unwrap();
    let a: Vec<String> = std::env::args().collect();
    let f = &a[2];
    let b = std::fs::read(f).unwrap();
    match a[1].as_str() {
        "read" => {
            let m = Mdf::from_file(f).unwrap();
            for n in m.channel_names().unwrap() {
                eprintln!("read {n}");
                let _ = m.values(&n, None);
                let _ = m.read(&n, None);
            }
        }
        "layout" => {
            let m = Mdf::from_file(f).unwrap();
            let _ = m.file_layout();
        }
        "index" => {
            let _ = MdfIndex::from_file(f);
        }
        "range" => {
            let i = MdfIndex::from_range_reader(&mut S(b.clone()), b.len() as u64).unwrap();
            for n in i.channel_names().unwrap() {
                let _ = i.open(S(b.clone())).values(&n, None);
            }
        }
        "cut" => println!(
            "{:?}",
            cut::cut_mdf_by_time(f, "/tmp/mf4-audit/o.mf4", 0.1, 0.3)
        ),
        "merge" => println!("{:?}", merge::merge_files("/tmp/mf4-audit/o.mf4", f, f)),
        "column" => println!(
            "{:?}",
            to_column_oriented(f, "/tmp/mf4-audit/o.mf4", &Default::default()).map(|_| ())
        ),
        "columnb" => println!(
            "{:?}",
            column::to_column_oriented_bytes(&b, &Default::default()).map(|_| ())
        ),
        _ => {}
    }
}
