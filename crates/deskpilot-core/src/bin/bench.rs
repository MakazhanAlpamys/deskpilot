//! Offline benchmark for deskpilot-core observation. No API key and no actions:
//! it only takes screenshots and reads the UI Automation tree.
//!
//! Usage: bench [--pid N | --title S] [--runs 10]
//! Prints a markdown table and writes bench-results.json to the current directory.

use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Result, anyhow};
use clap::Parser;
use deskpilot_core::{Desk, ObserveOpts, Target, vision};
use serde_json::json;

const MAX_ELEMENTS: usize = 150;

#[derive(Parser)]
#[command(
    name = "bench",
    about = "Offline benchmark of deskpilot-core observe (no API key, no actions)"
)]
struct Cli {
    /// Restrict to the window of this process id.
    #[arg(long, conflicts_with = "title")]
    pid: Option<u32>,
    /// Restrict to a window whose title contains this text (case-insensitive).
    #[arg(long)]
    title: Option<String>,
    /// Number of timed runs per measurement.
    #[arg(long, default_value_t = 10)]
    runs: usize,
}

struct Stats {
    median: f64,
    p90: f64,
}

/// Median (mean of the two middle values for even counts) and p90 (nearest-rank).
fn stats(samples: &[f64]) -> Stats {
    let mut v = samples.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    let median = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    let rank = ((0.9 * n as f64).ceil() as usize).clamp(1, n);
    Stats {
        median,
        p90: v[rank - 1],
    }
}

fn time_ms<T>(f: impl FnOnce() -> Result<T>) -> Result<(f64, T)> {
    let t0 = Instant::now();
    let out = f()?;
    Ok((t0.elapsed().as_secs_f64() * 1000.0, out))
}

/// Size of the primary monitor in physical pixels (call after Desk::new, which sets DPI awareness).
fn primary_monitor_size() -> Result<(u32, u32)> {
    let mons = xcap::Monitor::all().map_err(|e| anyhow!("monitors: {e}"))?;
    let m = mons
        .iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or(mons.first())
        .ok_or_else(|| anyhow!("no monitor found"))?;
    let w = m.width().map_err(|e| anyhow!("monitor width: {e}"))?;
    let h = m.height().map_err(|e| anyhow!("monitor height: {e}"))?;
    Ok((w, h))
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    if cli.runs == 0 {
        return Err(anyhow!("--runs must be at least 1"));
    }
    let target = if cli.pid.is_none() && cli.title.is_none() {
        None
    } else {
        Some(Target {
            pid: cli.pid,
            title_contains: cli.title.clone(),
            ..Default::default()
        })
    };
    let target_desc = match &target {
        Some(t) => format!("{t:?}"),
        None => "whole primary screen (UIA: foreground window)".to_string(),
    };

    let mut desk = Desk::new()?;
    desk.target = target;

    // Warm-up (not timed): loads the UIA client and caches screen geometry, so run 1 is not an outlier.
    desk.observe(&ObserveOpts::default())?;

    let full_opts = ObserveOpts {
        screenshot: true,
        marks: false,
        max_elements: MAX_ELEMENTS,
        delta: false,
    };
    let uia_opts = ObserveOpts {
        screenshot: false,
        marks: false,
        max_elements: MAX_ELEMENTS,
        delta: false,
    };

    let mut full_ms = Vec::with_capacity(cli.runs);
    let mut shot_ms = Vec::with_capacity(cli.runs);
    let mut uia_ms = Vec::with_capacity(cli.runs);
    let mut last_obs = None;
    for _ in 0..cli.runs {
        let (ms, obs) = time_ms(|| desk.observe(&full_opts))?;
        full_ms.push(ms);
        last_obs = Some(obs);
        let (ms, _shot) = time_ms(|| desk.screenshot())?;
        shot_ms.push(ms);
        let (ms, _uia) = time_ms(|| desk.observe(&uia_opts))?;
        uia_ms.push(ms);
    }
    let obs = last_obs.ok_or_else(|| anyhow!("no observation was taken"))?;

    // Payload comparison for one observation.
    let text = obs.elements_text();
    let text_len = text.len();
    let text_tokens_est = text_len / 4;
    let shot_tokens = vision::visual_tokens(obs.width, obs.height);
    let (full_w, full_h) = primary_monitor_size()?;
    let full_tokens = vision::visual_tokens(full_w, full_h);

    let f = stats(&full_ms);
    let s = stats(&shot_ms);
    let u = stats(&uia_ms);

    println!(
        "Target: {target_desc}  |  runs: {}  |  elements: {}",
        cli.runs,
        obs.elements.len()
    );
    println!();
    println!(
        "| {:<44} | {:>10} | {:>10} |",
        "Measurement", "median ms", "p90 ms"
    );
    println!("|{:-<46}|{:->12}|{:->12}|", "", ":", ":");
    println!(
        "| {:<44} | {:>10.1} | {:>10.1} |",
        "Full observe (screenshot + UIA)", f.median, f.p90
    );
    println!(
        "| {:<44} | {:>10.1} | {:>10.1} |",
        "Screenshot only (capture + downscale)", s.median, s.p90
    );
    println!(
        "| {:<44} | {:>10.1} | {:>10.1} |",
        "UIA element snapshot only (no screenshot)", u.median, u.p90
    );
    println!();
    println!(
        "| {:<44} | {:>14} | {:>12} |",
        "Payload (one observation)", "size", "tokens"
    );
    println!("|{:-<46}|{:->16}|{:->14}|", "", ":", ":");
    println!(
        "| {:<44} | {:>14} | {:>12} |",
        "Screenshot, downscaled (model space)",
        format!("{}x{}", obs.width, obs.height),
        shot_tokens
    );
    println!(
        "| {:<44} | {:>14} | {:>12} |",
        "Screenshot, full resolution (primary)",
        format!("{full_w}x{full_h}"),
        full_tokens
    );
    println!(
        "| {:<44} | {:>14} | {:>12} |",
        format!("Element list text ({} elements)", obs.elements.len()),
        format!("{text_len} B"),
        format!("~{text_tokens_est}")
    );
    println!();
    println!("Visual tokens = ceil(w/28) * ceil(h/28) (vision::visual_tokens).");
    println!(
        "Element tokens are an ESTIMATE: elements_text().len() / 4, assuming ~4 characters per token."
    );

    let out = json!({
        "target": target_desc,
        "runs": cli.runs,
        "unit": "ms",
        "percentile_method": "median; p90 nearest-rank",
        "timings_ms": {
            "full_observe_with_screenshot": {"median": f.median, "p90": f.p90, "samples": full_ms},
            "screenshot_only": {"median": s.median, "p90": s.p90, "samples": shot_ms},
            "uia_only_no_screenshot": {"median": u.median, "p90": u.p90, "samples": uia_ms},
        },
        "payload": {
            "screenshot_downscaled": {"width": obs.width, "height": obs.height, "visual_tokens": shot_tokens},
            "screenshot_full_resolution": {"width": full_w, "height": full_h, "visual_tokens": full_tokens},
            "element_list": {
                "elements": obs.elements.len(),
                "bytes": text_len,
                "tokens_estimate": text_tokens_est,
                "estimate_method": "elements_text().len() / 4 (~4 chars per token)",
            },
        },
    });
    std::fs::write("bench-results.json", serde_json::to_string_pretty(&out)?)
        .map_err(|e| anyhow!("write bench-results.json: {e}"))?;
    let abs = std::env::current_dir()
        .map(|d| d.join("bench-results.json"))
        .unwrap_or_default();
    eprintln!("wrote {}", abs.display());
    Ok(())
}
