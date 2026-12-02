#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    windows_bench::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("deskbench requires an interactive Windows desktop");
    std::process::exit(1);
}

#[cfg(any(windows, test))]
fn percentile(values: &mut [u64], rank: usize) -> u64 {
    values.sort_unstable();
    values[(values.len() * rank).div_ceil(100) - 1]
}

#[cfg(windows)]
mod windows_bench {
    use super::percentile;
    use anyhow::{Context, Result, bail, ensure};
    use deskpilot_core::{Target, capture_window_png};
    use desksure::desktop::{Desktop, Snapshot};
    use serde::Serialize;
    use serde_json::{Value, json};
    use std::fs::{self, File};
    use std::io::{BufRead, BufReader, Write};
    use std::path::Path;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const SAMPLE_FIXTURE: &[u8] = include_bytes!("../../fixtures/ap-intake.json");
    const TITLE: &str = "DeskSure | Intake Desk";
    const WARMUP_ROUNDS: usize = 5;

    #[derive(Serialize)]
    struct Sample {
        round: usize,
        method: &'static str,
        elapsed_us: u64,
        payload_bytes: usize,
    }

    #[derive(Serialize)]
    struct Summary {
        method: &'static str,
        samples: usize,
        p50_us: u64,
        p95_us: u64,
        p50_payload_bytes: u64,
        p95_payload_bytes: u64,
    }

    pub fn run() -> Result<()> {
        let mut args = std::env::args_os().skip(1);
        let mut rounds = 40;
        let mut upstream = None;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--samples") => {
                    rounds = args
                        .next()
                        .and_then(|value| value.into_string().ok())
                        .and_then(|value| value.parse::<usize>().ok())
                        .filter(|value| (1..=200).contains(value))
                        .context("--samples requires an integer from 1 to 200")?;
                }
                Some("--agent-desktop") if upstream.is_none() => {
                    let exe = args
                        .next()
                        .context("Missing agent-desktop executable path")?;
                    upstream = Some(fs::canonicalize(exe)?);
                }
                Some("-h" | "--help") => {
                    println!("deskbench [--samples 40] [--agent-desktop PATH_TO_EXE]");
                    return Ok(());
                }
                _ => bail!("Unknown deskbench option {arg:?}"),
            }
        }

        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let out = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("runs")
            .join(format!("bench-{stamp}-{}", std::process::id()));
        fs::create_dir_all(out.parent().context("Missing runs parent directory")?)?;
        fs::create_dir(&out)?;
        let fixture_path = out.join("scenario.json");
        fs::write(&fixture_path, SAMPLE_FIXTURE)?;

        let fixture_exe = std::env::current_exe()?.with_file_name("desksure.exe");
        let fixture = OwnedChild(
            Command::new(&fixture_exe)
                .arg("desk")
                .arg(&fixture_path)
                .arg(out.join("decisions.jsonl"))
                .spawn()
                .with_context(|| {
                    format!("Build the desksure binary beside {}", fixture_exe.display())
                })?,
        );
        let pid = fixture.0.id();
        let desktop = Desktop::attach(pid)?;
        ensure!(
            desktop.snapshot()?.title == TITLE,
            "Unexpected fixture window"
        );
        desktop.invoke(110).context("Open the first fixture case")?;
        desktop.invoke(122).context("Open fixture evidence")?;
        let frozen = desktop.snapshot()?;
        ensure!(
            frozen
                .controls
                .iter()
                .any(|control| control.id == 123 && control.text.contains("INV-8841-V2")),
            "Expected fixture evidence was not visible"
        );
        let target = Target {
            pid: Some(pid),
            title_contains: Some(TITLE.into()),
            ..Default::default()
        };
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        let hwnd = loop {
            match target.find_window() {
                Ok(window) => {
                    break window
                        .id()
                        .context("Identify the captured fixture window")?;
                }
                Err(_) if Instant::now() < ready_deadline => {
                    thread::sleep(Duration::from_millis(50))
                }
                Err(error) => {
                    return Err(error).context("Wait for the fixture's compositor bounds");
                }
            }
        };
        let mut png_size = (0, 0);
        let mut local = Vec::with_capacity(rounds * 2);

        for round in 0..WARMUP_ROUNDS + rounds {
            ensure!(
                target.find_window()?.id()? == hwnd,
                "The fixture window changed"
            );
            let semantic = || {
                timed(round, "desksure_win32_json", || {
                    let state = desktop.snapshot()?;
                    ensure!(state == frozen, "The visible fixture state changed");
                    Ok(serde_json::to_vec(&state)?.len())
                })
            };
            let mut png = || {
                timed(round, "same_window_png", || {
                    let image =
                        capture_window_png(pid).context("Capture the pinned fixture window")?;
                    let dimensions = png_dimensions(&image)?;
                    if png_size == (0, 0) {
                        png_size = dimensions;
                    }
                    ensure!(
                        png_size == dimensions,
                        "The fixture screenshot dimensions changed"
                    );
                    Ok(image.len())
                })
            };
            let samples = if round % 2 == 0 {
                [semantic()?, png()?]
            } else {
                [png()?, semantic()?]
            };
            if round >= WARMUP_ROUNDS {
                local.extend(samples);
            }
        }
        ensure!(
            desktop.snapshot()? == frozen,
            "The final fixture state changed"
        );
        let mut summaries = vec![
            summarize(&local, "desksure_win32_json"),
            summarize(&local, "same_window_png"),
        ];
        let upstream_result = upstream
            .as_deref()
            .map(|exe| compare_upstream(exe, &out, pid, &frozen, rounds))
            .transpose();
        let upstream = match upstream_result {
            Ok(Some((metadata, samples))) => {
                summaries.push(summarize(&samples, "vercel_agent_desktop_mcp"));
                local.extend(samples);
                metadata
            }
            Ok(None) => Value::Null,
            Err(error) => {
                eprintln!("Vercel comparison unavailable: {error:#}");
                serde_json::json!({"error": format!("{error:#}")})
            }
        };
        ensure!(
            desktop.snapshot()? == frozen,
            "The final fixture state changed"
        );

        for summary in &summaries {
            println!(
                "{}: p50 {} µs, p95 {} µs, p50 {} bytes, p95 {} bytes (n={})",
                summary.method,
                summary.p50_us,
                summary.p95_us,
                summary.p50_payload_bytes,
                summary.p95_payload_bytes,
                summary.samples
            );
        }
        let report = serde_json::json!({
            "schema_version": 1,
            "window": {"pid": pid, "native_id": hwnd, "title": TITLE, "png_width": png_size.0, "png_height": png_size.1, "case": "AP-041", "visible_controls": frozen.controls.len()},
            "measurement": {"warmup_rounds": WARMUP_ROUNDS, "samples_per_method": rounds, "percentile": "nearest rank", "time_unit": "microseconds", "os": std::env::consts::OS, "arch": std::env::consts::ARCH, "model_calls": 0, "local_order": "alternating first method by round", "profile": if cfg!(debug_assertions) { "debug" } else { "release" }},
            "upstream": upstream,
            "summaries": summaries,
            "samples": local,
        });
        let report_path = out.join("observations.json");
        let mut report_file = File::create_new(&report_path)?;
        serde_json::to_writer_pretty(&mut report_file, &report)?;
        writeln!(report_file)?;
        println!("Raw observations: {}", report_path.display());
        Ok(())
    }

    fn timed(
        round: usize,
        method: &'static str,
        operation: impl FnOnce() -> Result<usize>,
    ) -> Result<Sample> {
        let started = Instant::now();
        let payload_bytes = operation()?;
        Ok(Sample {
            round,
            method,
            elapsed_us: started.elapsed().as_micros() as u64,
            payload_bytes,
        })
    }

    fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
        ensure!(
            bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                && bytes.len() >= 24
                && &bytes[12..16] == b"IHDR",
            "Capture did not return a PNG image"
        );
        let width = u32::from_be_bytes(bytes[16..20].try_into()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into()?);
        ensure!(
            width > 0 && height > 0,
            "Capture returned an empty PNG image"
        );
        Ok((width, height))
    }

    fn summarize(samples: &[Sample], method: &'static str) -> Summary {
        let mut times: Vec<u64> = samples
            .iter()
            .filter(|sample| sample.method == method)
            .map(|sample| sample.elapsed_us)
            .collect();
        let mut sizes: Vec<u64> = samples
            .iter()
            .filter(|sample| sample.method == method)
            .map(|sample| sample.payload_bytes as u64)
            .collect();
        Summary {
            method,
            samples: times.len(),
            p50_us: percentile(&mut times, 50),
            p95_us: percentile(&mut times, 95),
            p50_payload_bytes: percentile(&mut sizes, 50),
            p95_payload_bytes: percentile(&mut sizes, 95),
        }
    }

    struct OwnedChild(Child);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn compare_upstream(
        exe: &Path,
        out: &Path,
        pid: u32,
        state: &Snapshot,
        rounds: usize,
    ) -> Result<(Value, Vec<Sample>)> {
        let start = Instant::now();
        let mut mcp = McpClient::spawn(exe, &out.join("agent-desktop-state"))?;
        let init = mcp.request(
            "initialize",
            json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "deskbench", "version": "1.0"}}),
        )?;
        mcp.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        let version = init["serverInfo"]["version"]
            .as_str()
            .context("Missing Vercel MCP version")?;
        let startup_us = start.elapsed().as_micros() as u64;

        let (inventory, _) = mcp.tool("desktop_list_windows", json!({"app": "desksure"}))?;
        let windows = inventory["data"]
            .as_array()
            .context("Invalid Vercel window inventory")?;
        let mut owner_windows = windows.iter().filter(|window| {
            window["pid"].as_u64() == Some(u64::from(pid)) && window["title"] == state.title
        });
        let window_id = owner_windows
            .next()
            .and_then(|window| window["id"].as_str())
            .context("Vercel did not find the fixture by its PID and title")?;
        ensure!(
            owner_windows.next().is_none(),
            "Vercel found several matching fixture windows"
        );
        let selector = json!({"window_id": window_id, "timeout_ms": 3000});

        let mut samples = Vec::with_capacity(rounds);
        let mut first_snapshot = None;
        let mut includes_evidence_reference = true;
        for round in 0..WARMUP_ROUNDS + rounds {
            let sample = timed(round, "vercel_agent_desktop_mcp", || {
                let (reply, bytes) = mcp.tool("desktop_snapshot", selector.clone())?;
                ensure!(
                    reply["data"]["complete"] != false,
                    "Vercel returned an incomplete snapshot"
                );
                let tree = reply["data"]["tree"].to_string();
                ensure!(
                    tree.contains("AP-041"),
                    "Vercel did not observe the expected fixture case"
                );
                includes_evidence_reference &= tree.contains("INV-8841-V2");
                Ok(bytes)
            })?;
            if round == 0 {
                first_snapshot = Some(sample.elapsed_us);
            }
            if round >= WARMUP_ROUNDS {
                samples.push(sample);
            }
        }
        let metadata = json!({
            "version": version,
            "transport": "persistent stdio MCP; tool result JSON envelope bytes without MCP wrapper",
            "window_id": window_id,
            "startup_and_init_us": startup_us,
            "first_snapshot_us": first_snapshot,
            "evidence_reference_visible": includes_evidence_reference,
            "warmup_rounds": WARMUP_ROUNDS,
            "order": "separate warmed block after local methods",
        });
        Ok((metadata, samples))
    }

    struct McpClient {
        _process: OwnedChild,
        stdin: ChildStdin,
        replies: Receiver<std::io::Result<String>>,
        next_id: u64,
    }

    impl McpClient {
        fn spawn(exe: &Path, state: &Path) -> Result<Self> {
            let mut process = OwnedChild(
                Command::new(exe)
                    .arg("mcp")
                    .env("AGENT_DESKTOP_HOME", state)
                    .env_remove("AGENT_DESKTOP_SESSION")
                    .env_remove("AGENT_DESKTOP_AGENT_ID")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .context("Start Vercel's agent-desktop MCP process")?,
            );
            let stdin = process
                .0
                .stdin
                .take()
                .context("Missing Vercel MCP input pipe")?;
            let stdout = process
                .0
                .stdout
                .take()
                .context("Missing Vercel MCP output pipe")?;
            let (sender, replies) = mpsc::sync_channel(1);
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
            Ok(Self {
                _process: process,
                stdin,
                replies,
                next_id: 0,
            })
        }

        fn send(&mut self, message: &Value) -> Result<()> {
            serde_json::to_writer(&mut self.stdin, message)?;
            writeln!(self.stdin)?;
            self.stdin.flush()?;
            Ok(())
        }

        fn request(&mut self, method: &str, params: Value) -> Result<Value> {
            self.next_id += 1;
            let id = self.next_id;
            self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let line = self
                    .replies
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
                let mut response: Value = serde_json::from_str(&line)?;
                if response["id"] == id {
                    ensure!(
                        response["error"].is_null(),
                        "Vercel MCP request {method} returned an error"
                    );
                    return Ok(response["result"].take());
                }
            }
        }

        fn tool(&mut self, name: &str, args: Value) -> Result<(Value, usize)> {
            let result = self.request("tools/call", json!({"name": name, "arguments": args}))?;
            let raw = result["content"][0]["text"]
                .as_str()
                .context("Missing Vercel MCP tool output")?;
            let reply: Value = serde_json::from_str(raw)
                .with_context(|| format!("Invalid Vercel {name} response"))?;
            ensure!(
                reply["ok"] == true,
                "Vercel {name} failed: {}",
                reply["error"]["code"]
            );
            Ok((reply, raw.len()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::percentile;

    #[test]
    fn uses_nearest_rank_for_unsorted_microseconds() {
        let mut times = [8, 7, 9, 5, 4, 1, 10, 3, 6, 2];
        assert_eq!(percentile(&mut times, 50), 5);
        assert_eq!(percentile(&mut times, 95), 10);
    }
}
