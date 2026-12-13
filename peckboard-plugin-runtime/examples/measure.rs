//! `cargo run --release --manifest-path peckboard-plugin-runtime/Cargo.toml --example measure -- <component>... [--runs N]`
//!
//! Foundation measurements for `design/plugin-runtime/foundation-report.md`,
//! per component (each must have an `echo` and a `spin {ms}` op on hook
//! `mcp.tool.invoke`, like the SDK fixtures):
//!
//! - cold compile: `load` with an empty code cache (process cache cleared);
//! - cached load: `load` with the code cache on disk (process cache cleared);
//! - new instance: `warm` on a freshly loaded plugin (instantiate + `setup`),
//!   code cache warm;
//! - pooled call: one `echo` call on an idle pooled instance (mean of 200);
//! - idle instance RSS: growth of the process's resident memory per idle
//!   instance, from 8 instances created by 8 overlapping calls;
//! - component size.
//!
//! Each figure is taken `--runs` times (default 5); median and worst are
//! printed with `/proc/loadavg` before and after. Linux only for RSS.

use std::sync::Arc;
use std::time::{Duration, Instant};

use peckboard_plugin_runtime::manifest::Grant;
use peckboard_plugin_runtime::manifest::section::read_manifest;
use peckboard_plugin_runtime::{
    CallOptions, LoadSpec, MemoryAudit, Plugin, PluginHost, StubHost, clear_memory_cache,
};

fn loadavg() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|_| "n/a".into())
}

fn rss_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn summary(label: &str, unit: &str, mut v: Vec<f64>) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = v[v.len() / 2];
    let worst = v[v.len() - 1];
    let all: Vec<String> = v.iter().map(|x| format!("{x:.2}")).collect();
    println!(
        "  {label:<22} median {median:>9.2} {unit}  worst {worst:>9.2} {unit}  (runs: {})",
        all.join(", ")
    );
}

async fn load(host: &PluginHost, bytes: &[u8], concurrency: Option<u8>) -> Arc<Plugin> {
    let mut manifest = read_manifest(bytes).expect("manifest");
    if let Some(c) = concurrency {
        manifest.concurrency = c;
    }
    let grant = Grant::full(&manifest);
    host.load(LoadSpec {
        bytes: bytes.to_vec(),
        manifest: Some(manifest),
        grant,
        api: Arc::new(StubHost),
        audit: Arc::new(MemoryAudit::new()),
    })
    .await
    .expect("load")
}

fn opts() -> CallOptions {
    CallOptions {
        timeout: Some(Duration::from_secs(30)),
        context: None,
    }
}

async fn measure(path: &str, runs: usize) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    println!(
        "{path}: {} bytes ({:.2} MB)",
        bytes.len(),
        bytes.len() as f64 / 1e6
    );
    println!("  load before: {}", loadavg());

    let mut cold = Vec::new();
    let mut cached = Vec::new();
    let mut instance = Vec::new();
    let mut call = Vec::new();
    let mut idle_rss = Vec::new();
    for _ in 0..runs {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = PluginHost::builder().cache_dir(dir.path()).build();

        clear_memory_cache();
        let t = Instant::now();
        let p = load(&host, &bytes, None).await;
        cold.push(ms(t.elapsed()));
        p.unload().await;

        clear_memory_cache();
        let t = Instant::now();
        let p = load(&host, &bytes, None).await;
        cached.push(ms(t.elapsed()));
        p.unload().await;

        let p = load(&host, &bytes, None).await;
        let t = Instant::now();
        p.warm().await.expect("warm");
        instance.push(ms(t.elapsed()));
        let echo = r#"{"op":"echo"}"#;
        p.call("mcp.tool.invoke", echo, opts()).await.expect("echo");
        let n = 200;
        let t = Instant::now();
        for _ in 0..n {
            p.call("mcp.tool.invoke", echo, opts()).await.expect("echo");
        }
        call.push(ms(t.elapsed()) * 1000.0 / n as f64);
        p.unload().await;

        // 8 overlapping calls create 8 instances; they then sit idle.
        let p = load(&host, &bytes, Some(8)).await;
        let before = rss_bytes().unwrap_or(0);
        let calls: Vec<_> = (0..8)
            .map(|_| {
                let p = p.clone();
                tokio::spawn(async move {
                    p.call("mcp.tool.invoke", r#"{"op":"spin","ms":300}"#, opts())
                        .await
                })
            })
            .collect();
        for c in calls {
            c.await.expect("join").expect("spin");
        }
        assert_eq!(p.idle_instances(), 8, "8 idle instances");
        let after = rss_bytes().unwrap_or(0);
        idle_rss.push(after.saturating_sub(before) as f64 / 8.0 / (1024.0 * 1024.0));
        p.unload().await;
    }
    summary("cold compile", "ms", cold);
    summary("cached load", "ms", cached);
    summary("new instance", "ms", instance);
    summary("pooled call", "µs", call);
    summary("idle instance RSS", "MiB", idle_rss);
    println!("  load after:  {}", loadavg());
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut runs = 5usize;
    let mut paths = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--runs" {
            runs = it.next().and_then(|n| n.parse().ok()).expect("--runs N");
        } else {
            paths.push(a.clone());
        }
    }
    if paths.is_empty() {
        eprintln!("usage: measure <component>... [--runs N]");
        std::process::exit(2);
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    println!(
        "cpus: {}",
        std::thread::available_parallelism().map_or(0, |n| n.get())
    );
    rt.block_on(async {
        for p in &paths {
            measure(p, runs).await;
        }
    });
}
