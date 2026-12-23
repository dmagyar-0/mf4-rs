use mf4_rs::*;
use std::alloc::*;
use std::collections::BTreeMap;
use std::sync::{Mutex, atomic::*};
struct A;
static IN: AtomicBool = AtomicBool::new(false);
static BIG: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for A {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        BIG.fetch_max(l.size(), Ordering::Relaxed);
        if l.size() > 1 << 30 {
            if !IN.swap(true, Ordering::Relaxed) {
                let bt = std::backtrace::Backtrace::force_capture().to_string();
                let fr: Vec<&str> = bt
                    .lines()
                    .filter(|l| l.contains("/mf4-rs/src/"))
                    .take(3)
                    .collect();
                eprintln!(
                    "HUGE {} {}",
                    l.size(),
                    fr.join(" <- ").replace("             at ", "")
                );
            }
            return std::ptr::null_mut();
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static G: A = A;
static LAST: Mutex<String> = Mutex::new(String::new());
struct R(u64);
impl R {
    fn n(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}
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
fn names(v: Result<Vec<String>, error::MdfError>) -> Vec<String> {
    v.unwrap_or_default().into_iter().take(6).collect()
}
fn run(b: &[u8], out: &str) {
    if let Ok(m) = Mdf::from_bytes(b.to_vec()) {
        let _ = m.groups();
        let _ = m.file_layout();
        let _ = m.attachments();
        let _ = m.attachment_data(0);
        for n in names(m.channel_names()) {
            let _ = m.values(&n, None);
            let _ = m.read(&n, None);
            let _ = m.time_range(&n, None);
            let _ = m.conversion(&n, None);
            let _ = m.read(&n, &ReadOptions::new().time(Some(0.1), Some(0.3)));
            let _ = m.read(&n, &ReadOptions::new().records(1, 3));
        }
    }
    if let Ok(i) = MdfIndex::from_bytes(b.to_vec()) {
        let _ = i.groups();
        for n in names(i.channel_names()) {
            let _ = i.open(S(b.to_vec())).values(&n, None);
            let _ = i
                .open(S(b.to_vec()))
                .read(&n, &ReadOptions::new().time(Some(0.1), Some(0.3)));
            let _ = i.open(S(b.to_vec())).read(&n, None);
            let _ = i.byte_ranges(&n, None);
        }
    }
    if let Ok(i) = MdfIndex::from_range_reader(&mut S(b.to_vec()), b.len() as u64) {
        for n in names(i.channel_names()) {
            let _ = i.open(S(b.to_vec())).read(&n, None);
        }
    }
    if out.contains("fz_r") {
        return;
    }
    let _ = mf4_rs::column::to_column_oriented_bytes(b, &Default::default());
    std::fs::write(out, b).unwrap();
    let _ = mf4_rs::cut::cut_mdf_by_time(out, &format!("{out}.cut"), 0.1, 0.3);
    let _ = mf4_rs::merge::merge_files(&format!("{out}.mrg"), out, out);
}
fn main() {
    std::fs::create_dir_all("/tmp/mf4-audit").unwrap();
    let a: Vec<String> = std::env::args().collect();
    let secs: u64 = a[1].parse().unwrap();
    let tag = &a[2];
    let out = format!("/tmp/mf4-audit/fz_{tag}");
    std::panic::set_hook(Box::new(|i| {
        let l = i.location().unwrap();
        let p = i.payload();
        let m = p
            .downcast_ref::<String>()
            .cloned()
            .or(p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let fr: Vec<&str> = bt
            .lines()
            .filter(|l| l.contains("/mf4-rs/src/"))
            .take(3)
            .collect();
        println!(
            "AT {}:{} :: {} || {m}",
            l.file(),
            l.line(),
            fr.join(" <- ").replace("             at ", "")
        );
        *LAST.lock().unwrap() = format!(
            "{}:{} :: {}",
            l.file(),
            l.line(),
            fr.join(" <- ").replace("             at ", "")
        );
        LAST.lock().unwrap().push_str(&format!(" || {m}"));
    }));
    let seeds: Vec<(String, Vec<u8>)> = a[3..]
        .iter()
        .map(|p| (p.clone(), std::fs::read(p).unwrap()))
        .collect();
    let mut r = R(0x9e3779b97f4a7c15
        ^ (tag
            .bytes()
            .fold(7u64, |x, y| x.wrapping_mul(131) + y as u64)));
    let mut found: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for (p, b) in &seeds {
        let ok = std::panic::catch_unwind(|| run(b, &out)).is_ok();
        println!(
            "seed {p} {} ok={ok} {}",
            b.len(),
            if ok {
                String::new()
            } else {
                LAST.lock().unwrap().clone()
            }
        );
    }
    let t0 = std::time::Instant::now();
    let mut n = 0;
    let mut slow = (0u128, String::new());
    let mut big = 0;
    while t0.elapsed().as_secs() < secs {
        let (sp, s) = &seeds[r.n() as usize % seeds.len()];
        let mut b = s.clone();
        let hs: Vec<usize> = b
            .windows(4)
            .enumerate()
            .filter(|(i, w)| i % 8 == 0 && w[0] == b'#' && w[1] == b'#')
            .map(|x| x.0)
            .collect();
        let mut desc = sp.clone();
        for _ in 0..1 + r.n() % 3 {
            let o = if hs.len() > 0 && r.n() % 8 != 0 {
                hs[r.n() as usize % hs.len()] + 8 + (r.n() % 23) as usize * 8
            } else {
                64 + r.n() as usize % (b.len() - 64)
            };
            let o = o + if r.n() % 3 == 0 {
                (r.n() % 8) as usize
            } else {
                0
            };
            let w = [1usize, 2, 4, 8][r.n() as usize % 4];
            if o + w > b.len() {
                continue;
            }
            let v: u64 = match r.n() % 9 {
                0 => u64::MAX,
                1 => 0,
                2 => 1,
                3 => r.n() % 64,
                4 => r.n(),
                5 => i64::MAX as u64,
                6 => 1 << (r.n() % 64),
                7 => {
                    if hs.is_empty() {
                        3
                    } else {
                        hs[r.n() as usize % hs.len()] as u64
                    }
                }
                _ => u64::MAX - (r.n() % 64),
            };
            b[o..o + w].copy_from_slice(&v.to_le_bytes()[..w]);
            desc += &format!(" @{o}+{w}={v:#x}");
        }
        std::fs::write(format!("{out}.last"), &b).unwrap();
        std::fs::write(format!("{out}.desc"), &desc).unwrap();
        BIG.store(0, Ordering::Relaxed);
        let t = std::time::Instant::now();
        if std::panic::catch_unwind(|| run(&b, &out)).is_err() {
            let k = LAST.lock().unwrap().clone();
            let k = k.split(" || ").next().unwrap().to_string();
            let e = found.entry(k.clone()).or_insert_with(|| {
                let f = format!("/tmp/mf4-audit/crash_{tag}_{n}.mf4");
                std::fs::write(&f, &b).unwrap();
                (0, format!("{f} {desc} {}", LAST.lock().unwrap()))
            });
            e.0 += 1;
        }
        let e = t.elapsed().as_millis();
        if e > slow.0 {
            slow = (e, desc.clone());
            std::fs::write(format!("/tmp/mf4-audit/slow_{tag}.mf4"), &b).unwrap();
        }
        let bb = BIG.load(Ordering::Relaxed);
        if bb > big {
            big = bb;
            println!("bigalloc {bb} file {} {desc}", b.len());
            std::fs::write(format!("/tmp/mf4-audit/big_{tag}.mf4"), &b).unwrap();
        }
        n += 1;
        if n % 50 == 0 {
            println!("N {n}")
        }
    }
    println!("iters {n} slowest {slow:?} biggest alloc {big}");
    for (k, v) in found {
        println!("PANIC x{} {k}\n   {}", v.0, v.1);
    }
}
