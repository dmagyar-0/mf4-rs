use mf4_rs::*;
use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
fn show<T: std::fmt::Debug>(r: Result<T, MdfError>) -> String {
    match r {
        Ok(v) => {
            let s = format!("{v:?}");
            if s.len() > 200 {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                s.hash(&mut h);
                format!("{}..#{:x}", s.chars().take(80).collect::<String>(), h.finish())
            } else {
                s
            }
        }
        Err(e) => {
            let k = format!("{e:?}");
            format!("ERR {}", k.split(|c: char| !c.is_alphanumeric()).next().unwrap())
        }
    }
}
fn p(tag: &str, f: impl FnOnce() -> String) {
    let r = catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| "PANIC".into());
    println!("{tag}\t{r}");
}
macro_rules! reads {
    ($t:expr, $m:expr) => {{
        let (t, m) = ($t, $m);
        p(&format!("{t} groups"), || show(m.groups()));
        p(&format!("{t} start"), || show(Ok(m.start_time_ns())));
        p(&format!("{t} att"), || show(m.attachments()));
        for (g, info) in m.groups().unwrap_or_default().iter().enumerate().take(12) {
            let names: Vec<String> = info.channel_names.iter().take(10).cloned().collect();
            let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
            let n = info.record_count;
            if n > 300_000 {
                continue;
            }
            let range = m.time_range(refs.first().copied().unwrap_or(""), g);
            let (a, b) = match &range {
                Ok(Some(r)) => (r.start + (r.end - r.start) * 0.3, r.start + (r.end - r.start) * 0.6),
                _ => (0.0, 1.0),
            };
            let opts = [
                ("all", ReadOptions::new()),
                ("raw", ReadOptions::new().raw(true)),
                ("rec", ReadOptions::new().records(n / 3, n / 4)),
                ("time", ReadOptions::new().time(Some(a), Some(b))),
                ("from", ReadOptions::new().time(Some(b), None)),
            ];
            p(&format!("{t} {g} range"), || show(range));
            for (o, opt) in opts {
                let opt = opt.group(g);
                p(&format!("{t} {g} many {o}"), || show(m.read_many(&refs, &opt)));
                for c in &refs {
                    p(&format!("{t} {g} {c} read {o}"), || show(m.read(c, &opt)));
                    p(&format!("{t} {g} {c} values {o}"), || show(m.values(c, &opt)));
                }
            }
            for c in &refs {
                p(&format!("{t} {g} {c} conv"), || show(m.conversion(c, g)));
            }
        }
    }};
}
fn all(t: &str, path: &str) {
    match Mdf::from_file(path) {
        Ok(m) => reads!(&format!("{t} M"), &m),
        Err(e) => p(&format!("{t} open"), || show::<()>(Err(e))),
    }
    match MdfIndex::from_file(path) {
        Ok(m) => {
            reads!(&format!("{t} I"), &m);
            for (g, info) in m.groups().unwrap_or_default().iter().enumerate().take(12) {
                for c in info.channel_names.iter().take(10) {
                    p(&format!("{t} {g} {c} ranges"), || show(m.byte_ranges(c, g)));
                }
            }
        }
        Err(e) => p(&format!("{t} iopen"), || show::<()>(Err(e))),
    }
}
fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let mut a = std::env::args().skip(1);
    let out = a.next().unwrap();
    for f in a {
        let n = f.rsplit('/').next().unwrap().to_string();
        println!("FILE {n}");
        all(&n, &f);
        let r = Mdf::from_file(&f)
            .ok()
            .and_then(|m| m.time_range(m.channel_names().ok()?.first()?.as_str(), None).ok()?)
            .map_or((0.0, 1.0), |r| {
                (r.start + (r.end - r.start) * 0.2, r.start + (r.end - r.start) * 0.7)
            });
        let o = format!("{out}/o.mf4");
        for k in ["cut", "merge", "column"] {
            let _ = std::fs::remove_file(&o);
            let mut ok = false;
            p(&format!("{n} {k}"), || {
                let r = match k {
                    "cut" => cut_mdf_by_time(&f, &o, r.0, r.1),
                    "merge" => merge_files(&o, &f, &f),
                    _ => to_column_oriented(&f, &o, &ColumnOptions::default()).map(|_| ()),
                };
                ok = r.is_ok();
                show(r)
            });
            if ok {
                all(&format!("{n} {k}>"), &o)
            }
        }
    }
}
