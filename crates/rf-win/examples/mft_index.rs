//! The name index of a whole volume built from its MFT, against the same index built by walking the folders: time, memory, entries.
//! Needs administrator rights (the volume is read). Reads, changes nothing.
//! `cargo run --release -p rf-win --example mft_index -- C: [--walk]`

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rf_win::nameindex::Index;

fn private_mb() -> f64 {
    rf_win::bench::process_memory(std::process::id()).map_or(0.0, |m| m.1 as f64 / 1048576.0)
}

fn main() -> anyhow::Result<()> {
    let mut a = std::env::args().skip(1);
    let volume = a.next().unwrap_or_else(|| "C:".into());
    let walk_too = a.next().as_deref() == Some("--walk");
    let root = PathBuf::from(format!("{volume}\\"));
    let cancel = AtomicBool::new(false);
    let journal = rf_win::usn::query(&root).map(|j| (j.id, j.next));
    let before = private_mb();
    let t = Instant::now();
    let table = rf_win::mft::read_volume(&volume, &cancel)?;
    let read = t.elapsed();
    println!(
        "{volume}: MFT read in {:.2} s: {} records, {} names, table {} MB (process +{:.0} MB)",
        read.as_secs_f64(),
        table.entries.iter().filter(|e| e.used()).count(),
        table.links.len(),
        table.memory() >> 20,
        private_mb() - before
    );
    let t = Instant::now();
    let ix = Index::from_mft(&root, &table, journal, &cancel);
    println!(
        "index built in {:.2} s: {} entries, {} MB",
        t.elapsed().as_secs_f64(),
        ix.live(),
        ix.memory() >> 20
    );
    drop(table);
    for p in ["notepad", "*.dll", "config"] {
        let t = Instant::now();
        let hits = ix.search(p, None, false, 10_000).unwrap_or_default();
        println!(
            "search {p:?}: {} hits in {:.1} ms",
            hits.len(),
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
    if walk_too {
        let t = Instant::now();
        let w = Index::build(&root, &cancel);
        println!(
            "walk: {} entries in {:.2} s",
            w.live(),
            t.elapsed().as_secs_f64()
        );
    }
    Ok(())
}
