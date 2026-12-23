use mf4_rs::*;
fn main() {
    if std::env::args().nth(1).as_deref() == Some("self-ref") {
        return self_ref();
    }
    let d = std::path::PathBuf::from("/tmp/mf4-audit/panics");
    std::fs::create_dir_all(&d).unwrap();
    let p = |n: &str| d.join(n).to_str().unwrap().to_string();
    for f in [p("a.mf4"), p("b.mf4")] {
        let mut w = MdfWriter::new(&f).unwrap();
        w.init_mdf_file().unwrap();
        let g = w.add_channel_group(Some("G")).unwrap();
        w.set_channel_group_comment(&g, "hello comment").unwrap();
        w.add_time_channel(&g, "Time").unwrap();
        let c = w.add_float_channel(&g, "Speed").unwrap();
        w.add_linear_conversion(&c, 1.0, 2.0).unwrap();

        w.start_data_block(&g).unwrap();
        for i in 0..5 {
            w.write_record(
                &g,
                &[DecodedValue::Float(i as f64), DecodedValue::Float(1.0)],
            )
            .unwrap();
        }
        w.finish_data_block(&g).unwrap();
        w.finalize().unwrap();
    }
    let com = |f: &str| {
        Mdf::from_file(f).unwrap().groups().unwrap()[0]
            .comment
            .clone()
    };
    println!("source comment {:?}", com(&p("a.mf4")));
    match merge::merge_files(&p("m.mf4"), &p("a.mf4"), &p("b.mf4")) {
        Ok(_) => println!("merged comment {:?}", com(&p("m.mf4"))),
        Err(e) => println!("merge err {e}"),
    }
    let orig = std::fs::read(p("a.mf4")).unwrap();
    // corrupt conversion address of every CN
    let mut b = orig.clone();
    for i in 0..b.len() - 8 {
        if &orig[i..i + 4] == b"##CN" {
            b[i + 56..i + 64].copy_from_slice(&u64::MAX.to_le_bytes());
        }
    }
    println!(
        "conv addr corrupt: panicked={}",
        std::panic::catch_unwind(|| {
            let r = Mdf::from_bytes(b).map(|_| ());
            println!("{r:?}")
        })
        .is_err()
    );
    for i in 0..orig.len() - 8 {
        if &orig[i..i + 4] == b"##TX" {
            let mut b = orig.clone();
            b[i + 8..i + 16].copy_from_slice(&u64::MAX.to_le_bytes());
            let t = String::from_utf8_lossy(&orig[i + 24..i + 32]).to_string();
            let r = std::panic::catch_unwind(|| {
                let m = Mdf::from_bytes(b).unwrap();
                m.file_layout().map(|_| ()).map_err(|e| e.to_string())
            });
            println!("TX@{i} {t:?}: panicked={} {:?}", r.is_err(), r.ok());
        }
    }
}

/// SAFE-2: a value-to-text conversion whose default points back at itself.
/// Aborts the process (stack overflow), so it only runs when asked for.
fn self_ref() {
    std::fs::create_dir_all("/tmp/mf4-audit").unwrap();
    let p = "/tmp/mf4-audit/self_ref.mf4";
    let mut w = MdfWriter::new(p).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    w.add_time_channel(&g, "Time").unwrap();
    let c = w.add_int_channel(&g, "State").unwrap();
    w.add_value_to_text_conversion(&c, &[(1, "one")], "other")
        .unwrap();
    w.start_data_block(&g).unwrap();
    for i in 0..5u64 {
        w.write_record(
            &g,
            &[
                DecodedValue::Float(i as f64),
                DecodedValue::UnsignedInteger(7),
            ],
        )
        .unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
    let mut b = std::fs::read(p).unwrap();
    let at = b.windows(4).position(|x| x == b"##CC").unwrap();
    let links = u64::from_le_bytes(b[at + 16..at + 24].try_into().unwrap()) as usize;
    let last = at + 24 + (links - 1) * 8;
    b[last..last + 8].copy_from_slice(&(at as u64).to_le_bytes());
    std::fs::write(p, &b).unwrap();
    println!("wrote {p}; reading it...");
    println!(
        "read returned {:?}",
        Mdf::from_bytes(b)
            .unwrap()
            .read("State", None)
            .map(|s| s.len())
            .map_err(|e| e.to_string())
    );
}
