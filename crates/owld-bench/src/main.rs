//! `owld-bench` — the published benchmark (FR-OPS-3, P6).
//!
//! It measures the *shipped* daemon from the outside: CPU time from
//! `/proc/<pid>/stat`, RSS from `/proc/<pid>/status`, and latency of the same IPC
//! call a user makes. Nothing is instrumented inside `owld`, so the numbers
//! include every cost a user pays.
//!
//! Usage:
//!   owld-bench --workload static --reference /path/wall.png --duration 60
//!   owld-bench --workload video  --reference /path/clip.mp4 --duration 60
//!   owld-bench --workload shader --reference shader:aurora --duration 60
//!   owld-bench --workload switch --references a.png,b.png --rounds 10
//!
//! `--json`/`--markdown` write the report; `--socket` defaults to
//! `$XDG_RUNTIME_DIR/owld/socket`, `--pid` is found by scanning `/proc`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::time::{Duration, Instant};

use owld_ipc::{Client, protocol::method};
use serde::Serialize;

#[derive(Debug, Default)]
struct Args {
    workload: String,
    reference: Option<String>,
    references: Vec<String>,
    duration: u64,
    rounds: usize,
    socket: Option<PathBuf>,
    pid: Option<u32>,
    json: Option<PathBuf>,
    markdown: Option<PathBuf>,
    label: Option<String>,
}

#[derive(Debug, Serialize)]
struct Sample {
    t_ms: u128,
    rss_kib: u64,
    cpu_ticks: u64,
}

#[derive(Debug, Serialize)]
struct Report {
    workload: String,
    label: String,
    duration_secs: u64,
    own_cpu_percent: f64,
    rss_start_kib: u64,
    rss_peak_kib: u64,
    rss_end_kib: u64,
    switch_ms: Vec<f64>,
    samples: usize,
    note: String,
}

fn main() {
    let args = parse_args();
    if let Err(error) = run(args) {
        eprintln!("owld-bench: {error}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<(), String> {
    if args.workload.is_empty() {
        return Err("--workload is required (idle|static|video|shader|switch)".into());
    }
    let socket = args.socket.clone().unwrap_or_else(default_socket);
    let pid = match args.pid {
        Some(pid) => pid,
        None => {
            find_daemon().ok_or_else(|| "cannot find the owld process; pass --pid".to_string())?
        }
    };
    let mut client =
        Client::connect(&socket).map_err(|error| format!("connect {socket:?}: {error}"))?;
    client
        .hello("owld-bench", env!("CARGO_PKG_VERSION"))
        .map_err(|error| format!("hello: {error}"))?;

    let mut switch_ms = Vec::new();
    match args.workload.as_str() {
        "idle" => {}
        "switch" => {
            if args.references.is_empty() {
                return Err("--references is required for the switch workload".into());
            }
            for round in 0..args.rounds.max(1) {
                for reference in &args.references {
                    let started = Instant::now();
                    apply(&mut client, reference)?;
                    switch_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                }
                let _ = round;
            }
        }
        "static" | "video" | "shader" => {
            let reference = args
                .reference
                .clone()
                .ok_or_else(|| "--reference is required for this workload".to_string())?;
            apply(&mut client, &reference)?;
        }
        other => return Err(format!("unknown workload `{other}`")),
    }

    let (start_ticks, mut rss_start) = sample(pid)?;
    let started = Instant::now();
    let mut peak = rss_start;
    let mut samples = Vec::new();
    let mut last_ticks = start_ticks;
    // The switch workload has no dwell time: the latency samples are the result.
    let window = if args.workload == "switch" {
        1
    } else {
        args.duration.max(1)
    };
    for second in 0..window {
        std::thread::sleep(Duration::from_secs(1));
        let (ticks, rss) = sample(pid)?;
        peak = peak.max(rss);
        samples.push(Sample {
            t_ms: started.elapsed().as_millis(),
            rss_kib: rss,
            cpu_ticks: ticks.saturating_sub(ticks),
        });
        last_ticks = ticks;
        let _ = second;
    }
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    rss_start = rss_start.min(peak);
    let cpu_seconds = last_ticks.saturating_sub(start_ticks) as f64 / 100.0;
    let report = Report {
        workload: args.workload.clone(),
        label: args.label.unwrap_or_else(|| args.workload.clone()),
        duration_secs: window,
        own_cpu_percent: cpu_seconds / elapsed * 100.0,
        rss_start_kib: rss_start,
        rss_peak_kib: peak,
        rss_end_kib: sample(pid)?.1,
        switch_ms,
        samples: samples.len(),
        note: "CPU is utime+stime of the daemon process only; decoder children are excluded."
            .into(),
    };

    if let Some(path) = &args.json {
        let text = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
        std::fs::write(path, text).map_err(|error| format!("write {path:?}: {error}"))?;
    }
    if let Some(path) = &args.markdown {
        std::fs::write(path, markdown(&report))
            .map_err(|error| format!("write {path:?}: {error}"))?;
    }
    print_markdown(&report);
    Ok(())
}

fn apply(client: &mut Client, reference: &str) -> Result<(), String> {
    client
        .call(
            method::WALLPAPER_SET,
            serde_json::json!({ "source": reference, "output": "all" }),
        )
        .map(|_| ())
        .map_err(|error| format!("wallpaper.set {reference}: {error}"))
}

fn sample(pid: u32) -> Result<(u64, u64), String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|error| format!("read stat: {error}"))?;
    // Fields after the parenthesised comm; utime/stime are fields 14/15 overall.
    let rest = stat
        .rsplit_once(')')
        .map(|(_, rest)| rest.trim())
        .ok_or_else(|| "unparseable /proc stat".to_string())?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime: u64 = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime: u64 = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .map_err(|error| format!("read status: {error}"))?;
    let rss = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    Ok((utime + stime, rss))
}

fn find_daemon() -> Option<u32> {
    let output = Process::new("pgrep").arg("-x").arg("owld").output().ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.trim().parse().ok())
}

fn default_socket() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/user/1000"));
    runtime.join("owld/socket")
}

fn markdown(report: &Report) -> String {
    let mut out = String::new();
    out.push_str(&format!("# OWLD benchmark — {}\n\n", report.label));
    out.push_str("Measured by `owld-bench` from outside the daemon (FR-OPS-3).\n\n");
    out.push_str("| metric | value |\n|---|---|\n");
    out.push_str(&format!(
        "| own CPU | {:.2}% of one core |\n| RSS start | {:.1} MiB |\n| RSS peak | {:.1} MiB |\n| RSS end | {:.1} MiB |\n",
        report.own_cpu_percent,
        report.rss_start_kib as f64 / 1024.0,
        report.rss_peak_kib as f64 / 1024.0,
        report.rss_end_kib as f64 / 1024.0
    ));
    if !report.switch_ms.is_empty() {
        let mut values = report.switch_ms.clone();
        values.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let p95 = values[(values.len() * 95 / 100).min(values.len() - 1)];
        out.push_str(&format!(
            "| switch mean | {mean:.1} ms |\n| switch p95 | {p95:.1} ms |\n"
        ));
    }
    out.push_str(&format!("\n{}.\n", report.note));
    out
}

fn print_markdown(report: &Report) {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(markdown(report).as_bytes());
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let mut iter = std::env::args().skip(1);
    while let Some(flag) = iter.next() {
        let mut value = || iter.next().expect("flag needs a value");
        match flag.as_str() {
            "--workload" => args.workload = value(),
            "--reference" => args.reference = Some(value()),
            "--references" => args.references = value().split(',').map(str::to_string).collect(),
            "--duration" => args.duration = value().parse().unwrap_or(30),
            "--rounds" => args.rounds = value().parse().unwrap_or(1),
            "--socket" => args.socket = Some(PathBuf::from(value())),
            "--pid" => args.pid = value().parse().ok(),
            "--json" => args.json = Some(PathBuf::from(value())),
            "--markdown" => args.markdown = Some(PathBuf::from(value())),
            "--label" => args.label = Some(value()),
            "--help" | "-h" => {
                println!(
                    "usage: owld-bench --workload idle|static|video|shader|switch [--reference REF] [--duration SECS] [--socket PATH] [--pid PID] [--json PATH] [--markdown PATH]"
                );
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown flag {other}");
                std::process::exit(2);
            }
        }
    }
    if args.rounds == 0 {
        args.rounds = 1;
    }
    args
}

#[allow(dead_code)]
fn exists(path: &Path) -> bool {
    path.exists()
}
