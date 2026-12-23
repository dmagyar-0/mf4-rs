use mf4_rs::*;
fn mk(p: &str, n: usize) {
    let mut w = MdfWriter::new(p).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_time_channel(&g, "t").unwrap();
    w.add_float_channel(&g, "A").unwrap();
    w.start_data_block(&g).unwrap();
    let t: Vec<f64> = (0..n).map(|i| i as f64).collect();
    w.write_columns(&g, &[ColumnData::F64(&t), ColumnData::F64(&t)])
        .unwrap();
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
}
fn main() {
    std::fs::create_dir_all("/tmp/mf4-audit").unwrap();
    let a: Vec<String> = std::env::args().collect();
    let d = format!("/tmp/mf4-audit/{}", a[1]);
    std::fs::create_dir_all(&d).unwrap();
    let f = format!("{d}/a.mf4");
    let f2 = format!("{d}/b.mf4");
    mk(&f, 100000);
    mk(&f2, 100000);
    let sz = std::fs::metadata(&f).unwrap().len();
    println!("{} size before {sz}", a[1]);
    match a[1].as_str() {
        "cutbig" => {
            let mut w = MdfWriter::new(&f).unwrap();
            w.init_mdf_file().unwrap();
            let g = w.add_channel_group(Some("G")).unwrap();
            w.add_time_channel(&g, "t").unwrap();
            for i in 0..40 {
                w.add_float_channel(&g, &format!("c{i}")).unwrap();
            }
            w.start_data_block(&g).unwrap();
            let t: Vec<f64> = (0..20000).map(|i| i as f64).collect();
            let c: Vec<_> = (0..41).map(|_| ColumnData::F64(&t)).collect();
            w.write_columns(&g, &c).unwrap();
            w.finish_data_block(&g).unwrap();
            w.finalize().unwrap();
            println!("size {}", std::fs::metadata(&f).unwrap().len());
            println!("{:?}", mf4_rs::cut::cut_mdf_by_time(&f, &f, 0., 10.))
        }
        "colhard" => {
            let h = format!("{d}/h.mf4");
            let _ = std::fs::remove_file(&h);
            std::fs::hard_link(&f, &h).unwrap();
            println!(
                "{:?}",
                mf4_rs::to_column_oriented(&f, &h, &Default::default()).map(|_| ())
            )
        }
        "cut" => println!("{:?}", mf4_rs::cut::cut_mdf_by_time(&f, &f, 0., 10.)),
        "merge1" => println!("{:?}", mf4_rs::merge::merge_files(&f, &f, &f2)),
        "merge2" => println!("{:?}", mf4_rs::merge::merge_files(&f2, &f, &f2)),
        "column" => println!(
            "{:?}",
            mf4_rs::to_column_oriented(&f, &f, &Default::default()).map(|_| ())
        ),
        "trunc" => {
            let m = Mdf::from_file(&f).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&f)
                .unwrap()
                .set_len(4096)
                .unwrap();
            println!("{:?}", m.values("A", None).map(|v| v.len()))
        }
        "rewrite" => {
            let m = Mdf::from_file(&f).unwrap();
            let _w = MdfWriter::new(&f).unwrap();
            println!("{:?}", m.values("A", None).map(|v| v.len()))
        }
        "mutate" => {
            let m = Mdf::from_file(&f).unwrap();
            let a = m.values("A", None).unwrap().iter().sum::<f64>();
            use std::io::*;
            let mut h = std::fs::File::options().write(true).open(&f).unwrap();
            h.seek(SeekFrom::Start(100000)).unwrap();
            h.write_all(&vec![0x40; 8]).unwrap();
            println!(
                "same live Mdf: {a} -> {:?}",
                m.values("A", None).unwrap().iter().sum::<f64>()
            )
        }
        "mmapfull" => {
            let mut w = MdfWriter::new_mmap(&f2, 1000).unwrap();
            println!("init {:?}", w.init_mdf_file().is_ok());
            let mut r = w.add_channel_group(Some("G")).and_then(|g| {
                w.add_time_channel(&g, "t")?;
                w.start_data_block(&g)?;
                for i in 0..1000 {
                    w.write_record(&g, &[mf4_rs::DecodedValue::Float(i as f64)])?;
                }
                w.finish_data_block(&g)?;
                w.finalize()
            });
            println!("{:?}", r.as_mut().err().map(|e| e.to_string()));
            println!(
                "size0 {:?}",
                MdfWriter::new_mmap(&format!("{d}/z"), 0)
                    .map(|mut w| w.init_mdf_file().is_err())
                    .map_err(|e| e.to_string())
            )
        }
        _ => {}
    }
    println!("size after {}", std::fs::metadata(&f).unwrap().len());
}
