use std::env;
use std::fs;
use std::time::{Duration, Instant};

use super::*;
use crate::windows_fs::WindowsHome;

#[test]
#[ignore = "measures a generated fixture on a reference disk"]
fn benchmark_native_walker() {
    let files = positive_env("CCS_BENCH_FILES", 4096);
    let bytes = positive_env("CCS_BENCH_FILE_BYTES", 4096);
    let workers = positive_env("CCS_BENCH_WORKERS", 4).clamp(1, 8);
    let temp = tempfile::tempdir().expect("isolated benchmark directory");
    let fixture = temp.path().join("cache");
    fs::create_dir(&fixture).unwrap();
    let payload = vec![0x61; bytes];
    for (bucket, start) in (0..files).step_by(512).enumerate() {
        let directory = fixture.join(format!("bucket-{bucket:05}"));
        fs::create_dir(&directory).unwrap();
        for index in start..files.min(start + 512) {
            fs::write(directory.join(format!("blob-{index:07}")), &payload).unwrap();
        }
    }
    drop(payload);

    let home = WindowsHome::open_fixture(temp.path()).unwrap();
    let expected = (files as u64).checked_mul(bytes as u64).unwrap();
    let mut scan_time = Vec::new();
    let mut first_progress = Vec::new();
    let mut cancel_time = Vec::new();
    for sample in 0..21 {
        let root = home.root().open_dir("cache".as_ref()).unwrap();
        let start = Instant::now();
        let mut first = None;
        let report = walk(root, workers, &CancellationToken::default(), |totals| {
            if totals.entries != 0 {
                first.get_or_insert_with(|| start.elapsed());
            }
        });
        let elapsed = start.elapsed();
        assert_eq!(report.totals.logical_bytes, expected);
        assert_eq!(report.problem, None);
        if sample != 0 {
            scan_time.push(elapsed);
            first_progress.push(first.unwrap_or(elapsed));
        }
    }
    for _ in 0..20 {
        let root = home.root().open_dir("cache".as_ref()).unwrap();
        let token = CancellationToken::default();
        let mut cancelled_at = None;
        walk(root, workers, &token, |totals| {
            if totals.entries != 0 {
                cancelled_at = Some(Instant::now());
                token.cancel();
            }
        });
        if let Some(cancelled_at) = cancelled_at {
            cancel_time.push(cancelled_at.elapsed());
        }
    }
    println!(
        "fixture files={files} bytes_per_file={bytes} workers={workers} os={} arch={}",
        env::consts::OS,
        env::consts::ARCH,
    );
    print_percentiles("scan", &mut scan_time);
    print_percentiles("first_progress", &mut first_progress);
    print_percentiles("cancel_join", &mut cancel_time);
}

fn positive_env(name: &str, default: usize) -> usize {
    env::var(name).map_or(default, |value| {
        let value = value
            .parse::<usize>()
            .expect("benchmark setting must be an integer");
        assert!(value > 0, "{name} must be positive");
        value
    })
}

fn print_percentiles(label: &str, samples: &mut [Duration]) {
    if samples.is_empty() {
        println!("{label}: the fixture completed before the first progress sample");
        return;
    }
    samples.sort_unstable();
    let p50 = samples[(samples.len() * 50).div_ceil(100) - 1];
    let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
    println!(
        "{label} samples={} p50_ms={:.2} p95_ms={:.2}",
        samples.len(),
        p50.as_secs_f64() * 1000.0,
        p95.as_secs_f64() * 1000.0
    );
}
