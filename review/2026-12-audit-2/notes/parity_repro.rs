#[path = "../build.rs"] #[allow(dead_code)] mod build; use build::*; use mf4_rs::*;
fn cn(name: &str, ctype: u8, dt: u8, byteoff: u32, bits: u32) -> Cn { Cn { name: Some(name.into()), ctype, dt, byteoff, bits, sync: (ctype == 2) as u8, ..Default::default() } }
fn one(cns: Vec<Cn>, data: u32, inval: u32, recs: Vec<Vec<u8>>) -> File { File { start: 0, dgs: vec![Dg { rid: 0, store: 0, seed: 1, cgs: vec![Cg { name: Some("G".into()), cns, data, inval, recs, ..Default::default() }] }] } }
fn show(l: &str, b: &[u8], a: f64, z: f64) { let p = format!("{}/hand.mf4", env!("CARGO_MANIFEST_DIR")); let q = format!("{}/hando.mf4", env!("CARGO_MANIFEST_DIR")); std::fs::write(&p, b).unwrap(); let m = Mdf::from_file(&p).unwrap(); let i = MdfIndex::from_file(&p).unwrap(); let w = ReadOptions::new().time(Some(a), Some(z));
    println!("== {l} window {a}..{z}"); println!("read all   {:?}", m.read("v", None).map(|s| (s.timestamps.clone(), s.values_f64()))); 
    println!("Mdf window {:?}", m.read("v", &w).map(|s| (s.timestamps.clone(), s.values_f64()))); println!("idx window {:?}", i.read("v", &w).map(|s| (s.timestamps.clone(), s.values_f64())));
    println!("range {:?}", m.time_range("v", None));
    println!("cut        {:?}", cut_mdf_by_time(&p, &q, a, z).and_then(|_| Mdf::from_file(&q)?.read("v", None)).map(|s| (s.timestamps.clone(), s.values_f64()))); }
fn main() {
    let rec = |t: f64, v: u8, inv: Option<u8>| { let mut r = t.to_le_bytes().to_vec(); r.push(v); r.extend(inv); r };
    let t = [0., 1., 2., 3., 4., 5., 6., 7., 8., 9.];
    let f = one(vec![cn("t", 2, 4, 0, 64), cn("v", 0, 0, 8, 8)], 9, 0, t.iter().enumerate().map(|(i, &x)| rec(if i == 4 { f64::NAN } else { x }, i as u8, None)).collect()); show("one NaN time (record 4)", &f.bytes(), 2., 8.); show("one NaN time (record 4)", &f.bytes(), 6., 8.); 
    let mut m = cn("t", 2, 4, 0, 64); m.flags = 2; let f = one(vec![m.clone(), cn("v", 0, 0, 8, 8)], 9, 1, t.iter().enumerate().map(|(i, &x)| rec(x, i as u8, Some((i == 4) as u8))).collect()); show("record 4 has the master's invalidation bit", &f.bytes(), 2., 8.); show("same", &f.bytes(), 6., 8.); 
    let f = one(vec![m.clone(), cn("v", 0, 0, 8, 8)], 9, 1, t.iter().enumerate().map(|(i, &x)| rec(x, i as u8, Some((i == 0 || i == 9) as u8))).collect()); show("record 0 and 9 invalid", &f.bytes(), 2., 8.);
    m.flags = 1; let f = one(vec![m, cn("v", 0, 0, 8, 8)], 9, 0, t.iter().enumerate().map(|(i, &x)| rec(x, i as u8, None)).collect()); show("master all-invalid flag", &f.bytes(), 2., 8.);
    // links lost by cut / merge / column
    { let mut sz = cn("size", 0, 0, 8, 8); sz.unit = None; let mut ml = cn("text", 5, 7, 9, 32); ml.sync = 0; let syn = cn("sync", 4, 0, 8, 8);
      let mut by = one(vec![cn("t", 2, 4, 0, 64), sz, ml, syn], 13, 0, (0..4).map(|i| { let mut r = (i as f64).to_le_bytes().to_vec(); r.push(i as u8); r.extend(b"abcd"); r }).collect()).bytes();
      let mut o = Out { b: by.clone() }; let hc = o.block("##MD", &[], b"<HDcomment><TX>my file</TX></HDcomment>\0"); let dc = o.block("##TX", &[], b"dgcomm\0\0"); by = o.b;
      let find = |by: &[u8], id: &[u8], n: usize| (0..by.len() / 8).map(|i| i * 8).filter(|&i| by[i..].starts_with(id)).nth(n).unwrap();
      let put = |by: &mut Vec<u8>, at: usize, v: u64| by[at..at + 8].copy_from_slice(&v.to_le_bytes());
      let hd = find(&by, b"##HD", 0); put(&mut by, hd + 24 + 40, hc); let dg = find(&by, b"##DG", 0); put(&mut by, dg + 24 + 24, dc);
      let size = find(&by, b"##CN", 1) as u64; let mlsd = find(&by, b"##CN", 2); put(&mut by, mlsd + 24 + 40, size);
      std::fs::write("l.mf4", &by).unwrap(); cut_mdf_by_time("l.mf4", "lc.mf4", 0., 9.).unwrap(); merge_files("lm.mf4", "l.mf4", "l.mf4").unwrap(); let rep = to_column_oriented("l.mf4", "lo.mf4", &ColumnOptions::default()).unwrap();
      for f in ["l", "lc", "lm", "lo"] { let b = std::fs::read(format!("{f}.mf4")).unwrap(); println!("{f}: HD comment link {} DG comments {:?} CN (type, cn_data) {:?}", links(&b, b"##HD")[0][5], links(&b, b"##DG").iter().map(|l| l[3]).collect::<Vec<_>>(), (0..b.len() / 8).map(|i| i * 8).filter(|&i| b[i..].starts_with(b"##CN")).map(|i| (b[i + 24 + 64], u64::from_le_bytes(b[i + 64..i + 72].try_into().unwrap()))).collect::<Vec<_>>()) } println!("column skipped {:?}", rep.skipped_channels); }
    { let mut b = cn("bytes", 5, 10, 1, 32); b.sync = 0; let mut o = Out { b: one(vec![cn("size", 0, 0, 0, 8), b], 5, 0, vec![vec![0, 9, 9, 9, 9], vec![1, 7, 9, 9, 9], vec![3, 1, 2, 3, 9]]).bytes() };
      let f = |b: &[u8], n: usize| (0..b.len() / 8).map(|i| i * 8).filter(|&i| b[i..].starts_with(b"##CN")).nth(n).unwrap(); let (a, m) = (f(&o.b, 0) as u64, f(&o.b, 1)); o.b[m + 64..m + 72].copy_from_slice(&a.to_le_bytes()); println!("== MLSD size 0,1,3: {:?}", Mdf::from_bytes(o.b.clone()).unwrap().read("bytes", None).unwrap().values);
      let mut o = Out { b: one(vec![cn("t", 2, 4, 0, 64), cn("struct", 0, 10, 8, 32)], 12, 0, vec![vec![0; 12]; 2]).bytes() }; let n = o.text(&Some("member".into())); let mut d = vec![0, 0, 0, 0]; d.extend(8u32.to_le_bytes()); d.extend(16u32.to_le_bytes()); d.resize(72, 0); let c = o.block("##CN", &[0, 0, n, 0, 0, 0, 0, 0], &d); let p = f(&o.b, 1); o.b[p + 32..p + 40].copy_from_slice(&c.to_le_bytes()); std::fs::write("s.mf4", &o.b).unwrap(); cut_mdf_by_time("s.mf4", "sc.mf4", 0., 1.).unwrap(); let r = to_column_oriented("s.mf4", "so.mf4", &ColumnOptions::default()).unwrap();
      println!("== structure: names {:?}, index {:?}, CN blocks source {} cut {}, column skipped {:?}", Mdf::from_file("s.mf4").unwrap().channel_names(), MdfIndex::from_file("s.mf4").unwrap().channel_names(), links(&o.b, b"##CN").len(), links(&std::fs::read("sc.mf4").unwrap(), b"##CN").len(), r.skipped_channels); }
    // shared time names
    let mk = |n: &str, v: &str| one(vec![cn(n, 2, 4, 0, 64), cn(v, 0, 0, 8, 8)], 9, 0, t.iter().enumerate().map(|(i, &x)| rec(x, i as u8, None)).collect()).dgs.remove(0); let mut a = mk("time_a", "v"); a.cgs[0].name = Some("A".into()); let mut b = mk("time_b", "w"); b.cgs[0].name = Some("B".into());
    let by = File { start: 0, dgs: vec![a, b] }.bytes(); let (c, r) = mf4_rs::column::to_column_oriented_bytes(&by, &ColumnOptions::default()).unwrap(); let (s, c) = (Mdf::from_bytes(by).unwrap(), Mdf::from_bytes(c).unwrap());
    println!("== shared time axis: skipped {:?} shared {}", r.skipped_channels, r.shared_time_groups); println!("source {:?} {:?}", s.channel_names(), s.values("time_b", None).map(|v| v.len())); println!("column {:?} {:?} {:?}", c.channel_names(), c.values("time_b", None), c.values("time_b", &ReadOptions::new().group("B")));
}
pub fn links(b: &[u8], id: &[u8]) -> Vec<Vec<u64>> { let g = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap()); (0..b.len() / 8).map(|i| i * 8).filter(|&i| b[i..].starts_with(id)).map(|i| (0..g(i + 16) as usize).map(|k| g(i + 24 + k * 8)).collect()).collect() }
