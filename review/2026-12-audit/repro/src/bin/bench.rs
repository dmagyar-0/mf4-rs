use mf4_rs::blocks::common::DataType;
use mf4_rs::parsing::decoder::DecodedValue as V;
use mf4_rs::writer::ColumnData;
use mf4_rs::*;
use std::hint::black_box as bb;
use std::time::Instant;
const N: usize = 1_000_000;
fn t<R>(name: &str, k: usize, bytes: f64, vals: f64, mut f: impl FnMut() -> R) {
    let filt = std::env::args().nth(2).unwrap_or_default();
    if !filt.is_empty() && !filt.split(',').any(|x| name.contains(x)) {
        return;
    }
    let mut v: Vec<f64> = (0..k)
        .map(|_| {
            let s = Instant::now();
            let r = f();
            let e = s.elapsed().as_secs_f64();
            bb(&r);
            drop(r);
            e
        })
        .collect();
    v.sort_by(f64::total_cmp);
    let (mi, md) = (v[0], v[k / 2]);
    println!(
        "{name:38} min {:9.3}ms med {:9.3}ms  {:7.0} MB/s {:8.2} ns/val",
        mi * 1e3,
        md * 1e3,
        bytes / md / 1e6,
        md * 1e9 / vals
    );
}
fn main() {
    let d = std::env::args().nth(1).unwrap();
    let p = |n: &str| format!("{d}/{n}.mf4");
    let time: Vec<f64> = (0..N).map(|i| i as f64 * 0.001).collect();
    let cols: Vec<Vec<f64>> = (0..4)
        .map(|c| {
            (0..N)
                .map(|i| ((i * (c + 3)) % 1000) as f64 * 0.37)
                .collect()
        })
        .collect();
    let fw = |out: &str, rec: bool| -> Result<(), MdfError> {
        let mut w = MdfWriter::new(out)?;
        w.init_mdf_file()?;
        let g = w.add_channel_group(Some("G"))?;
        w.add_time_channel(&g, "Time")?;
        for c in 0..4 {
            w.add_float_channel(&g, &format!("F{c}"))?;
        }
        w.start_data_block(&g)?;
        if rec {
            let mut r = vec![V::Float(0.); 5];
            for i in 0..N {
                r[0] = V::Float(time[i]);
                for c in 0..4 {
                    r[c + 1] = V::Float(cols[c][i]);
                }
                w.write_record(&g, &r)?;
            }
        } else {
            let mut cs = vec![ColumnData::F64(&time)];
            for c in &cols {
                cs.push(ColumnData::F64(c));
            }
            w.write_columns(&g, &cs)?;
        }
        w.finish_data_block(&g)?;
        w.finalize()
    };
    fw(&p("f"), false).unwrap();
    fw(&p("f2"), false).unwrap();
    let ints: Vec<u64> = (0..N as u64).map(|i| i * 7 % 60000).collect();
    (|| -> Result<(), MdfError> {
        let mut w = MdfWriter::new(&p("i"))?;
        w.init_mdf_file()?;
        let g = w.add_channel_group(Some("I"))?;
        w.add_time_channel(&g, "Time")?;
        for c in 0..4 {
            let id = w.add_channel(&g, &format!("I{c}"), DataType::UnsignedIntegerLE)?;
            w.add_linear_conversion(&id, -40., 0.1)?;
        }
        w.start_data_block(&g)?;
        let cs = vec![
            ColumnData::F64(&time),
            ColumnData::U64(&ints),
            ColumnData::U64(&ints),
            ColumnData::U64(&ints),
            ColumnData::U64(&ints),
        ];
        w.write_columns(&g, &cs)?;
        w.finish_data_block(&g)?;
        w.finalize()
    })()
    .unwrap();
    let strs: Vec<String> = (0..N).map(|i| format!("message {}", i % 5000)).collect();
    let sw = |out: &str| -> Result<(), MdfError> {
        let mut w = MdfWriter::new(out)?;
        w.init_mdf_file()?;
        let g = w.add_channel_group(Some("S"))?;
        w.add_time_channel(&g, "Time")?;
        w.add_string_channel(&g, "S")?;
        w.start_data_block(&g)?;
        for i in 0..N {
            w.write_record(&g, &[V::Float(time[i]), V::String(strs[i].clone())])?;
        }
        w.finish_data_block(&g)?;
        w.finalize()
    };
    sw(&p("s")).unwrap();
    let ww = |out: &str, nc: usize| -> Result<(), MdfError> {
        let mut w = MdfWriter::new(out)?;
        w.init_mdf_file()?;
        let g = w.add_channel_group(Some("W"))?;
        w.add_time_channel(&g, "Time")?;
        for c in 0..nc {
            w.add_float_channel(&g, &format!("Channel_{c}"))?;
        }
        w.start_data_block(&g)?;
        let cs: Vec<ColumnData> = (0..nc + 1).map(|_| ColumnData::F64(&time[..100])).collect();
        w.write_columns(&g, &cs)?;
        w.finish_data_block(&g)?;
        w.finalize()
    };
    ww(&p("w"), 2000).unwrap();
    let gw = |out: &str, ng: usize| -> Result<(), MdfError> {
        let mut w = MdfWriter::new(out)?;
        w.init_mdf_file()?;
        for k in 0..ng {
            let g = w.add_channel_group(Some(&format!("G{k}")))?;
            w.add_time_channel(&g, "Time")?;
            w.add_float_channel(&g, &format!("C{k}"))?;
            w.start_data_block(&g)?;
            w.write_columns(
                &g,
                &[ColumnData::F64(&time[..100]), ColumnData::F64(&time[..100])],
            )?;
            w.finish_data_block(&g)?;
        }
        w.finalize()
    };
    gw(&p("g"), 2000).unwrap();
    let sz = |n: &str| std::fs::metadata(p(n)).unwrap().len() as f64;
    let n = N as f64;
    let fs = 40. * n;
    let o = p("out");
    t("write_record loop f64", 7, fs, 5. * n, || {
        fw(&o, true).unwrap()
    });
    t("write_columns f64", 7, fs, 5. * n, || {
        fw(&o, false).unwrap()
    });
    t("LB fs::write 40MB", 7, fs, 5. * n, || {
        std::fs::write(&o, vec![1u8; 40 * N]).unwrap()
    });
    t("LB interleave+BufWriter", 7, fs, 5. * n, || {
        use std::io::Write;
        let mut f = std::fs::File::create(&o).unwrap();
        let mut b = vec![0u8; 4 * 1024 * 1000];
        let rp = b.len() / 40;
        let mut r = 0;
        while r < N {
            let m = rp.min(N - r);
            for j in 0..m {
                let q = &mut b[j * 40..j * 40 + 40];
                q[0..8].copy_from_slice(&time[r + j].to_le_bytes());
                for c in 0..4 {
                    q[8 + c * 8..16 + c * 8].copy_from_slice(&cols[c][r + j].to_le_bytes());
                }
            }
            f.write_all(&b[..m * 40]).unwrap();
            r += m;
        }
    });
    t("write_record VLSD string", 5, sz("s"), 2. * n, || {
        sw(&o).unwrap()
    });
    t("write wide 2000ch", 7, sz("w"), 2000., || {
        ww(&o, 2000).unwrap()
    });
    t("write wide 8000ch", 3, 1., 8000., || ww(&o, 8000).unwrap());
    t("write 2000 groups", 7, sz("g"), 2000., || {
        gw(&o, 2000).unwrap()
    });
    t("open f64", 21, 1., 1., || Mdf::from_file(&p("f")).unwrap());
    let m = Mdf::from_file(&p("f")).unwrap();
    t("LB strided f64 copy", 15, 8. * n, n, || {
        let f = std::fs::File::open(p("f")).unwrap();
        let mm = unsafe { memmap2::Mmap::map(&f) }.unwrap();
        let mut v: Vec<f64> = Vec::with_capacity(N);
        v.extend(
            mm[1024..]
                .chunks_exact(40)
                .map(|r| f64::from_le_bytes(r[8..16].try_into().unwrap())),
        );
        v
    });
    let f = std::fs::File::open(p("f")).unwrap();
    let mm = unsafe { memmap2::Mmap::map(&f) }.unwrap();
    t("LB strided f64 copy (mapped)", 15, 8. * n, n, || {
        let mut v: Vec<f64> = Vec::with_capacity(N);
        v.extend(
            mm[1024..]
                .chunks_exact(40)
                .map(|r| f64::from_le_bytes(r[8..16].try_into().unwrap())),
        );
        v
    });
    t(
        "LB strided f64 copy (mapped,4 thr x5)",
        15,
        40. * n,
        5. * n,
        || {
            std::thread::scope(|s| {
                (0..5usize)
                    .map(|c| {
                        let mm = &mm;
                        s.spawn(move || {
                            let mut v: Vec<f64> = Vec::with_capacity(N);
                            v.extend(mm[1024..].chunks_exact(40).map(|r| {
                                f64::from_le_bytes(r[c * 8..c * 8 + 8].try_into().unwrap())
                            }));
                            v
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|h| h.join().unwrap())
                    .collect::<Vec<_>>()
            })
        },
    );
    t("Mdf::values one f64", 15, 8. * n, n, || {
        m.values("F1", None).unwrap()
    });
    let fn_ = ["Time", "F0", "F1", "F2", "F3"];
    t("Mdf::values all f64", 9, 40. * n, 5. * n, || {
        fn_.iter()
            .map(|c| m.values(c, None).unwrap())
            .collect::<Vec<_>>()
    });
    t(
        "Mdf::values all f64 (caller threads)",
        9,
        40. * n,
        5. * n,
        || {
            std::thread::scope(|s| {
                let h: Vec<_> = fn_
                    .iter()
                    .map(|c| {
                        let m = &m;
                        s.spawn(move || m.values(c, None).unwrap())
                    })
                    .collect();
                h.into_iter().map(|h| h.join().unwrap()).collect::<Vec<_>>()
            })
        },
    );
    t("Mdf::read one f64", 9, 16. * n, 2. * n, || {
        m.read("F1", None).unwrap()
    });
    t("Mdf::read_many 4 f64", 7, 40. * n, 5. * n, || {
        m.read_many(&fn_[1..], None).unwrap()
    });
    let mi = Mdf::from_file(&p("i")).unwrap();
    t("Mdf::values one int+linear", 15, 8. * n, n, || {
        mi.values("I1", None).unwrap()
    });
    t("Mdf::read one int+linear", 9, 16. * n, 2. * n, || {
        mi.read("I1", None).unwrap()
    });
    let ms = Mdf::from_file(&p("s")).unwrap();
    t("Mdf::read VLSD string", 7, sz("s"), n, || {
        ms.read("S", None).unwrap()
    });
    let ro = ReadOptions::new().time(Some(500.), Some(501.));
    t("Mdf::values 1s window (1001)", 21, 8008., 1001., || {
        m.values("F1", &ro).unwrap()
    });
    let wn: Vec<String> = (0..2000).map(|c| format!("Channel_{c}")).collect();
    t("wide open", 15, sz("w"), 2000., || {
        Mdf::from_file(&p("w")).unwrap()
    });
    let mw = Mdf::from_file(&p("w")).unwrap();
    mw.values("Time", None).unwrap();
    t("wide values each of 2000", 7, 1.6e6, 2000., || {
        wn.iter()
            .map(|c| mw.values(c, None).unwrap().len())
            .sum::<usize>()
    });
    t("wide read each of 2000", 7, 1.6e6, 2000., || {
        wn.iter()
            .map(|c| mw.read(c, None).unwrap().len())
            .sum::<usize>()
    });
    t("wide read_many 2000", 7, 1.6e6, 2000., || {
        mw.read_many(&wn, None).unwrap()
    });
    let gn: Vec<String> = (0..2000).map(|c| format!("C{c}")).collect();
    let mg = Mdf::from_file(&p("g")).unwrap();
    mg.values("Time", None).unwrap();
    t("groups2000 values each", 5, 1.6e6, 2000., || {
        gn.iter()
            .map(|c| mg.values(c, None).unwrap().len())
            .sum::<usize>()
    });
    t("groups2000 index build", 7, 1., 2000., || {
        MdfIndex::from_file(&p("g")).unwrap()
    });
    t("index build f64", 15, 1., 1., || {
        MdfIndex::from_file(&p("f")).unwrap()
    });
    t("index build wide", 15, 1., 2000., || {
        MdfIndex::from_file(&p("w")).unwrap()
    });
    let iw = MdfIndex::from_file(&p("w")).unwrap();
    let js = p("json");
    iw.save(&js).unwrap();
    println!(
        "wide json {} B, mf4 {}",
        std::fs::metadata(&js).unwrap().len(),
        sz("w")
    );
    t("index save wide", 9, 1., 2000., || iw.save(&js).unwrap());
    t("index load wide", 9, 1., 2000., || {
        MdfIndex::load(&js).unwrap()
    });
    t("index wide values each", 5, 1.6e6, 2000., || {
        wn.iter()
            .map(|c| iw.values(c, None).unwrap().len())
            .sum::<usize>()
    });
    t("index wide read_many", 5, 1.6e6, 2000., || {
        iw.read_many(&wn, None).unwrap()
    });
    let ix = MdfIndex::from_file(&p("f")).unwrap();
    t("MdfIndex::values one f64", 15, 8. * n, n, || {
        ix.values("F1", None).unwrap()
    });
    t("MdfIndex::read one f64", 9, 16. * n, 2. * n, || {
        ix.read("F1", None).unwrap()
    });
    t("MdfIndex::values 1s window", 21, 8008., 1001., || {
        ix.values("F1", &ro).unwrap()
    });
    let ii = MdfIndex::from_file(&p("i")).unwrap();
    t("MdfIndex::values int+linear", 15, 8. * n, n, || {
        ii.values("I1", None).unwrap()
    });
    let is = MdfIndex::from_file(&p("s")).unwrap();
    t("MdfIndex::read VLSD", 7, sz("s"), n, || {
        is.read("S", None).unwrap()
    });
    t("cut f64 10%", 7, sz("f"), n, || {
        cut_mdf_by_time(&p("f"), &o, 100., 200.).unwrap()
    });
    t("cut f64 90%", 7, sz("f"), n, || {
        cut_mdf_by_time(&p("f"), &o, 50., 950.).unwrap()
    });
    t("cut VLSD 50%", 5, sz("s"), n, || {
        cut_mdf_by_time(&p("s"), &o, 250., 750.).unwrap()
    });
    t("merge f64", 5, 2. * sz("f"), 10. * n, || {
        merge_files(&o, &p("f"), &p("f2")).unwrap()
    });
    t("merge VLSD", 5, 2. * sz("s"), 4. * n, || {
        merge_files(&o, &p("s"), &p("s")).unwrap()
    });
    t("LB read+write 80MB", 7, 2. * sz("f"), 10. * n, || {
        let mut a = std::fs::read(p("f")).unwrap();
        a.extend(std::fs::read(p("f2")).unwrap());
        std::fs::write(&o, a).unwrap()
    });
    t("to_column f64", 7, sz("f"), 5. * n, || {
        to_column_oriented(&p("f"), &o, &ColumnOptions::default()).unwrap()
    });
    t("to_column wide", 7, sz("w"), 2000., || {
        to_column_oriented(&p("w"), &o, &ColumnOptions::default()).unwrap()
    });
    println!(
        "VmHWM: {}",
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|l| l.starts_with("VmHWM"))
            .unwrap()
    );
}
