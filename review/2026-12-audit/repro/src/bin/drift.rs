use mf4_rs::parsing::mdf_file::MdfFile;
use mf4_rs::*;
fn u64s(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes())
}
fn p(n: &str) -> String {
    format!("/tmp/mf4-audit/drift/{n}")
}
fn base(f: &str, n: u64) -> () {
    let mut w = MdfWriter::new(f).unwrap();
    w.init_mdf_file().unwrap();
    let g = w.add_channel_group(Some("G")).unwrap();
    w.set_channel_group_comment(&g, "group comment").unwrap();
    w.add_time_channel(&g, "Time").unwrap();
    w.add_int_channel(&g, "I").unwrap();
    w.start_data_block(&g).unwrap();
    for i in 0..n {
        w.write_record(
            &g,
            &[
                DecodedValue::Float(i as f64),
                DecodedValue::UnsignedInteger(i),
            ],
        )
        .unwrap();
    }
    w.finish_data_block(&g).unwrap();
    w.finalize().unwrap();
}
fn cg_cn(f: &str) -> (usize, Vec<usize>) {
    let m = MdfFile::parse_from_file(f).unwrap();
    let cg = &m.data_groups[0].channel_groups[0];
    let mut a = cg.block.first_ch_addr as usize;
    let mut v = vec![];
    while a != 0 {
        v.push(a);
        a = u64::from_le_bytes(m.bytes()[a + 24..a + 32].try_into().unwrap()) as usize;
    }
    (cg.addr as usize, v)
}
fn main() {
    std::fs::create_dir_all("/tmp/mf4-audit/drift").unwrap();
    let a = p("a.mf4");
    base(&a, 10);
    println!(
        "src comment {:?}",
        Mdf::from_file(&a)
            .unwrap()
            .group("G")
            .unwrap()
            .unwrap()
            .comment
    );
    cut_mdf_by_time(&a, &p("cut.mf4"), 2.0, 4.0).unwrap();
    merge_files(&p("m.mf4"), &a, &a).unwrap();
    for f in ["cut.mf4", "m.mf4"] {
        let m = Mdf::from_file(&p(f)).unwrap();
        println!(
            "{f}: comment {:?} n={}",
            m.group("G").unwrap().unwrap().comment,
            m.values("I", None).unwrap().len()
        );
    }
    // channel block: raw/limits/flags/precision
    let (cg, cn) = cg_cn(&a);
    let raw = std::fs::read(&a).unwrap();
    let mut b = raw.clone();
    let c = cn[1]; // data at 24+64=88: type,sync,dtype,bitoff,byteoff4,bitcount4,flags4 @100, inval 104, precision 108
    b[c + 100] = 0x08 | 0x04;
    b[c + 108] = 3;
    b[c + 112..c + 120].copy_from_slice(&1.5f64.to_le_bytes());
    b[c + 120..c + 128].copy_from_slice(&9.5f64.to_le_bytes());
    let f = p("flags.mf4");
    std::fs::write(&f, &b).unwrap();
    cut_mdf_by_time(&f, &p("cut2.mf4"), 2.0, 4.0).unwrap();
    merge_files(&p("m2.mf4"), &f, &f).unwrap();
    for x in ["flags.mf4", "cut2.mf4", "m2.mf4"] {
        let m = MdfFile::parse_from_file(&p(x)).unwrap();
        let k = &m.data_groups[0].channel_groups[0].raw_channels[1].block;
        println!(
            "{x} flags={:x} prec={} min={} max={}",
            k.flags, k.precision, k.min_raw_value, k.max_raw_value
        );
    }
    // big endian
    let mut b = raw.clone();
    b[cn[1] + 90] = 1;
    let f = p("be.mf4");
    std::fs::write(&f, &b).unwrap();
    println!(
        "BE cut {:?} merge {:?}",
        cut_mdf_by_time(&f, &p("cut3.mf4"), 2.0, 4.0),
        merge_files(&p("m3.mf4"), &f, &f)
    );
    // bit offset
    let mut b = raw.clone();
    b[cn[1] + 91] = 1;
    b[cn[1] + 96] = 16;
    let f = p("bo.mf4");
    std::fs::write(&f, &b).unwrap();
    println!(
        "bitoff cut {:?} merge {:?}",
        cut_mdf_by_time(&f, &p("cut3.mf4"), 2.0, 4.0),
        merge_files(&p("m3.mf4"), &f, &f)
    );
    // virtual master
    let mut b = raw.clone();
    b[cn[0] + 88] = 3;
    b[cn[0] + 90] = 0;
    let f = p("vm.mf4");
    std::fs::write(&f, &b).unwrap();
    let m = Mdf::from_file(&f).unwrap();
    println!(
        "virtual master: read window n={:?}",
        m.values("I", &ReadOptions::new().time(Some(2.0), Some(4.0)))
            .map(|v| v.len())
    );
    println!("cut {:?}", cut_mdf_by_time(&f, &p("cut4.mf4"), 2.0, 4.0));
    println!(
        " cut kept {:?}",
        Mdf::from_file(&p("cut4.mf4"))
            .unwrap()
            .values("I", None)
            .map(|v| v.len())
    );
    // master without sync type
    let mut b = raw.clone();
    b[cn[0] + 89] = 0;
    let f = p("nosync.mf4");
    std::fs::write(&f, &b).unwrap();
    cut_mdf_by_time(&f, &p("cut5.mf4"), 2.0, 4.0).unwrap();
    println!(
        "sync0: window {:?} cut {:?}",
        Mdf::from_file(&f)
            .unwrap()
            .values("I", &ReadOptions::new().time(Some(2.0), Some(4.0)))
            .map(|v| v.len()),
        Mdf::from_file(&p("cut5.mf4"))
            .unwrap()
            .values("I", None)
            .map(|v| v.len())
    );
    // cycles 0
    let mut b = raw.clone();
    u64s(&mut b, cg + 80, 0);
    let f = p("cyc.mf4");
    std::fs::write(&f, &b).unwrap();
    let m = Mdf::from_file(&f).unwrap();
    let ix = MdfIndex::from_file(&f).unwrap();
    let o = ReadOptions::new().time(Some(2.0), Some(4.0));
    let r = ReadOptions::new().records(2, 3);
    println!(
        "cycles=0: Mdf all {} win {:?} rec {:?} tr {:?}; Index all {} win {:?} rec {:?} tr {:?}",
        m.values("I", None).unwrap().len(),
        m.values("I", &o).map(|v| v.len()),
        m.values("I", &r).map(|v| v.len()),
        m.time_range("I", None),
        ix.values("I", None).unwrap().len(),
        ix.values("I", &o).map(|v| v.len()),
        ix.values("I", &r).map(|v| v.len()),
        ix.time_range("I", None)
    );
    // utf8 vlsd invalid text
    let f = p("s.mf4");
    {
        let mut w = MdfWriter::new(&f).unwrap();
        w.init_mdf_file().unwrap();
        let g = w.add_channel_group(Some("S")).unwrap();
        w.add_time_channel(&g, "Time").unwrap();
        w.add_string_channel(&g, "T").unwrap();
        w.start_data_block(&g).unwrap();
        w.write_record(
            &g,
            &[
                DecodedValue::Float(0.),
                DecodedValue::String("ABCDEFG".into()),
            ],
        )
        .unwrap();
        w.finish_data_block(&g).unwrap();
        w.finalize().unwrap();
    }
    let mut b = std::fs::read(&f).unwrap();
    let at = b.windows(7).position(|x| x == b"ABCDEFG").unwrap();
    b[at + 2] = 0xff;
    let f2 = p("s2.mf4");
    std::fs::write(&f2, &b).unwrap();
    merge_files(&p("ms.mf4"), &f2, &f2).unwrap();
    cut_mdf_by_time(&f2, &p("cs.mf4"), 0., 1.).unwrap();
    let has = |f: &str, n: &[u8]| {
        std::fs::read(p(f))
            .unwrap()
            .windows(n.len())
            .any(|x| x == n)
    };
    println!(
        "bad utf8: merge writes literal placeholder={} keeps bytes={} | cut keeps={}",
        has("ms.mf4", b"<Invalid UTF8>"),
        has("ms.mf4", b"AB\xffDEFG"),
        has("cs.mf4", b"AB\xffDEFG")
    );
    // forged TX len on CG name
    let mut b = raw.clone();
    let tx = u64::from_le_bytes(b[cg + 40..cg + 48].try_into().unwrap()) as usize;
    println!("name id {:?}", std::str::from_utf8(&b[tx..tx + 4]));
    u64s(&mut b, tx + 8, u64::MAX - 10);
    let r = std::panic::catch_unwind(|| FileLayout::from_bytes(&b).map(|l| l.blocks.len()));
    println!("cg name forged layout {:?}", r.map_err(|_| "PANIC"));
    let mut b = raw.clone();
    let tx = u64::from_le_bytes(b[cn[1] + 40..cn[1] + 48].try_into().unwrap()) as usize;
    u64s(&mut b, tx + 8, u64::MAX - 10);
    let r = std::panic::catch_unwind(|| FileLayout::from_bytes(&b).map(|l| l.blocks.len()));
    println!("cn name forged layout {:?}", r.map_err(|_| "PANIC"));
    println!(
        "Mdf forged {:?}",
        Mdf::from_bytes(b).unwrap().read("I", None).map(|_| ())
    );
}
