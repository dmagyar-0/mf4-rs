use mf4_rs::*;
use std::time::Instant;
fn blk(o: &mut Vec<u8>, id: &[u8], l: &[u64], d: &[u8]) -> u64 {
    while o.len() % 8 != 0 {
        o.push(0)
    }
    let a = o.len() as u64;
    o.extend_from_slice(id);
    o.extend([0; 4]);
    o.extend((24 + l.len() as u64 * 8 + d.len() as u64).to_le_bytes());
    o.extend((l.len() as u64).to_le_bytes());
    for x in l {
        o.extend(x.to_le_bytes())
    }
    o.extend_from_slice(d);
    a
}
fn cn(t: u8, s: u8, dt: u8, off: u32, bits: u32) -> Vec<u8> {
    let mut d = vec![t, s, dt, 0];
    d.extend(off.to_le_bytes());
    d.extend(bits.to_le_bytes());
    d.resize(72, 0);
    d
}
fn cg(cyc: u64, bytes: u32) -> Vec<u8> {
    let mut d = vec![0u8; 8];
    d.extend(cyc.to_le_bytes());
    d.extend([0; 8]);
    d.extend(bytes.to_le_bytes());
    d.extend([0; 4]);
    d
}
fn head() -> Vec<u8> {
    let p = "/tmp/mf4-audit/h.mf4";
    let mut w = MdfWriter::new(p).unwrap();
    w.init_mdf_file().unwrap();
    w.finalize().unwrap();
    let mut b = std::fs::read(p).unwrap();
    b.truncate(168);
    for i in 88..136 {
        b[i] = 0
    }
    b
}
fn rss() {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    for l in s.lines() {
        if l.starts_with("VmHWM") {
            println!("  {l}")
        }
    }
}
fn main() {
    std::fs::create_dir_all("/tmp/mf4-audit").unwrap();
    let a: Vec<String> = std::env::args().collect();
    let n: u64 = a[2].parse().unwrap();
    let mut o = head();
    let cgp;
    let mut dt = 0;
    match a[1].as_str() {
        "conv" => {
            // n levels, 8 refs each to the same next CC (value-to-text)
            let mut next = blk(&mut o, b"##TX", &[], b"leaf\0\0\0\0");
            for _ in 0..n {
                let mut d = vec![7u8, 0, 0, 0, 8, 0, 8, 0];
                d.extend([0; 16]);
                d.extend([0; 64]);
                let mut l = vec![0, 0, 0, 0];
                l.extend([next; 8]);
                next = blk(&mut o, b"##CC", &l, &d);
            }
            let nm = blk(&mut o, b"##TX", &[], b"A\0\0\0\0\0\0\0");
            let c = blk(
                &mut o,
                b"##CN",
                &[0, 0, nm, 0, next, 0, 0, 0],
                &cn(0, 0, 0, 0, 8),
            );
            dt = blk(&mut o, b"##DT", &[], &[1u8; 8]);
            cgp = blk(&mut o, b"##CG", &[0, c, 0, 0, 0, 0], &cg(8, 1));
        }
        "arr" => {
            let ca = {
                let mut d = vec![0u8, 0];
                d.extend(1u16.to_le_bytes());
                d.extend(0u32.to_le_bytes());
                d.extend(1i32.to_le_bytes());
                d.extend(0u32.to_le_bytes());
                d.extend(65536u64.to_le_bytes());
                blk(&mut o, b"##CA", &[0], &d)
            };
            let nm = blk(&mut o, b"##TX", &[], b"A\0\0\0\0\0\0\0");
            let mut nx = 0;
            for _ in 0..n {
                nx = blk(
                    &mut o,
                    b"##CN",
                    &[nx, ca, nm, 0, 0, 0, 0, 0],
                    &cn(0, 0, 0, 0, 8),
                );
            }
            cgp = blk(&mut o, b"##CG", &[0, nx, 0, 0, 0, 0], &cg(0, 65536));
        }
        "virt" => {
            let nm = blk(&mut o, b"##TX", &[], b"A\0\0\0\0\0\0\0");
            let c = blk(
                &mut o,
                b"##CN",
                &[0, 0, nm, 0, 0, 0, 0, 0],
                &cn(3, 1, 0, 0, 0),
            );
            cgp = blk(&mut o, b"##CG", &[0, c, 0, 0, 0, 0], &cg(n, 0));
        }
        "form" => {
            let mut s = "(".repeat(n as usize);
            s.push('X');
            s.push_str(&")".repeat(n as usize));
            s.push('\0');
            let f = blk(&mut o, b"##TX", &[], s.as_bytes());
            let mut d = vec![3u8, 0, 0, 0, 1, 0, 0, 0];
            d.extend([0; 16]);
            let cc = blk(&mut o, b"##CC", &[0, 0, 0, 0, f], &d);
            let nm = blk(&mut o, b"##TX", &[], b"A\0\0\0\0\0\0\0");
            let c = blk(
                &mut o,
                b"##CN",
                &[0, 0, nm, 0, cc, 0, 0, 0],
                &cn(0, 0, 0, 0, 8),
            );
            dt = blk(&mut o, b"##DT", &[], &[1u8; 8]);
            cgp = blk(&mut o, b"##CG", &[0, c, 0, 0, 0, 0], &cg(8, 1));
        }
        _ => panic!(),
    }
    let dg = blk(&mut o, b"##DG", &[0, cgp, dt, 0], &[0; 8]);
    o[88..96].copy_from_slice(&dg.to_le_bytes());
    if a.len() > 4 {
        std::fs::write(&a[4], &o).unwrap()
    }
    let t = Instant::now();
    println!("{} n={n} file {} bytes via {}", a[1], o.len(), a[3]);
    if a[3] == "mdf" {
        match Mdf::from_bytes(o) {
            Ok(m) => {
                println!("  open ok {:?}", t.elapsed());
                println!(
                    "  {:?}",
                    m.values("A", None)
                        .map(|v| (v.len(), v.first().copied()))
                        .map_err(|e| e.to_string())
                )
            }
            Err(e) => println!("  {e}"),
        }
    } else {
        match MdfIndex::from_bytes(o.clone()) {
            Ok(i) => {
                println!("  open ok {:?}", t.elapsed());
                struct S(Vec<u8>);
                impl mf4_rs::index::ByteRangeReader for S {
                    type Error = error::MdfError;
                    fn read_range(&mut self, o: u64, l: u64) -> Result<Vec<u8>, error::MdfError> {
                        Ok(self.0[o as usize..(o + l) as usize].to_vec())
                    }
                }
                println!(
                    "  {:?}",
                    i.open(S(o))
                        .values("A", None)
                        .map(|v| (v.len(), v.first().copied()))
                        .map_err(|e| e.to_string())
                )
            }
            Err(e) => println!("  {e}"),
        }
    }
    println!("  {:?}", t.elapsed());
    rss();
}
