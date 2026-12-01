//! How long the name index takes to build from nothing on a real folder or drive (the first start of HyperSearch), how big it is,
//! and how fast it searches then. Only lists folders; it reads and changes no file.
//! `cargo run --release -p rf-win --example index_build -- C:\ [pattern]`

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rf_win::nameindex::Index;

fn private_mb() -> f64 {
    rf_win::bench::process_memory(std::process::id()).map_or(0.0, |m| m.1 as f64 / 1048576.0)
}

fn main() {
    let mut a = std::env::args().skip(1);
    let root = PathBuf::from(a.next().expect("folder or drive"));
    let pattern = a.next().unwrap_or_else(|| "notepad".into());
    let before = private_mb();
    let t = Instant::now();
    let ix = Index::build(&root, &AtomicBool::new(false));
    let built = t.elapsed();
    println!(
        "{}: {} entries, {} different names, built in {:.1} s ({:.0} entries/s); index {} MB, process +{:.0} MB",
        root.display(),
        ix.live(),
        ix.distinct_names(),
        built.as_secs_f64(),
        ix.live() as f64 / built.as_secs_f64().max(0.001),
        ix.memory() >> 20,
        private_mb() - before
    );
    for p in [pattern.as_str(), "*.dll", "config"] {
        let t = Instant::now();
        let hits = ix.search(p, None, false, 10_000).unwrap_or_default();
        println!(
            "search {p:?}: {} hits in {:.1} ms",
            hits.len(),
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
}
