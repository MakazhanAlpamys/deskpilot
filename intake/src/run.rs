use crate::{desk, model};
use anyhow::{Context, Result, bail, ensure};
use desksure::desktop::{Control, Desktop, Snapshot};
use desksure::scenario::{Decision, Scenario, Verification, read_decisions, verify};
use serde::Serialize;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const TITLE: &str = "DeskSure | Intake Desk";
const PROGRESS: i32 = 102;
const POLICY: i32 = 107;
const OPEN_NEXT: i32 = 110;
const CASE_TITLE: i32 = 120;
const OVERVIEW: i32 = 121;
const OPEN_EVIDENCE: i32 = 122;
const EVIDENCE: i32 = 123;
const STATUS: i32 = 130;
const AMOUNT: i32 = 131;
const NOTE: i32 = 132;
const RECORD: i32 = 140;
const STATUS_LINE: i32 = 150;
const SAMPLE: &[u8] = include_bytes!("../fixtures/ap-intake.json");

const USAGE: &str = "DeskSure | Windows accounts payable intake\n\n\
    desksure demo [--out NEW_DIR] [--scenario FILE] [--model MODEL] [--keep-open] [--no-capture]\n\
    desksure verify --out RUN_DIR [--scenario FILE]\n\n\
    Default model: haiku. A demo run creates a fresh output directory.";

pub fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    match command.as_ref().and_then(|value| value.to_str()) {
        Some("demo") => demo(Options::parse(args, true)?),
        Some("verify") => {
            let options = Options::parse(args, false)?;
            let out = options.out.context("verify requires --out RUN_DIR")?;
            let scenario_file = options
                .scenario
                .unwrap_or_else(|| out.join("scenario.json"));
            let scenario = Scenario::load(&scenario_file)?;
            let report = verify(&scenario, &read_decisions(&out.join("decisions.jsonl"))?);
            print_report(&report);
            ensure!(report.passed, "Outcome verification failed");
            Ok(())
        }
        Some("desk") => {
            let scenario =
                Scenario::load(Path::new(&args.next().context("Missing desk scenario")?))?;
            let decisions = args.next().context("Missing desk decision log path")?;
            let mode = args.next();
            let guarded = mode.as_deref() == Some(std::ffi::OsStr::new("--guarded"));
            ensure!(
                (mode.is_none() || guarded) && args.next().is_none(),
                "Unexpected arguments to desk"
            );
            desk::run(&scenario, Path::new(&decisions), guarded)
        }
        None if command.is_none() => {
            println!("{USAGE}");
            Ok(())
        }
        Some("--help" | "-h" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!("Unknown command. Run desksure --help"),
    }
}

#[derive(Default)]
struct Options {
    out: Option<PathBuf>,
    scenario: Option<PathBuf>,
    model: Option<String>,
    keep_open: bool,
    no_capture: bool,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = OsString>, demo: bool) -> Result<Self> {
        let mut options = Self::default();
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--out") if options.out.is_none() => {
                    options.out = Some(args.next().context("Missing --out directory")?.into());
                }
                Some("--scenario") if options.scenario.is_none() => {
                    options.scenario = Some(args.next().context("Missing --scenario path")?.into());
                }
                Some("--model") if demo && options.model.is_none() => {
                    let model = args
                        .next()
                        .and_then(|s| s.into_string().ok())
                        .context("Missing --model name")?;
                    ensure!(
                        model.len() <= 80
                            && !model.starts_with('-')
                            && !model.is_empty()
                            && model
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric()
                                    || matches!(b, b'-' | b'_' | b'.')),
                        "Invalid Claude model name"
                    );
                    options.model = Some(model);
                }
                Some("--keep-open") if demo && !options.keep_open => options.keep_open = true,
                Some("--no-capture") if demo && !options.no_capture => options.no_capture = true,
                _ => bail!("Unknown or repeated argument {arg:?}. Run desksure --help"),
            }
        }
        Ok(options)
    }
}

fn demo(options: Options) -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let out = options
        .out
        .unwrap_or_else(|| PathBuf::from(format!("runs/{stamp}-{}", std::process::id())));
    if let Some(parent) = out.parent().filter(|path| !path.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(&out).with_context(|| format!("Create new run directory {}", out.display()))?;
    let out = fs::canonicalize(out)?;
    let scenario_path = out.join("scenario.json");
    if let Some(source) = options.scenario {
        Scenario::load(&source)?;
        fs::copy(source, &scenario_path)?;
    } else {
        fs::write(&scenario_path, SAMPLE)?;
    }
    let scenario = Scenario::load(&scenario_path)?;
    let decisions_path = out.join("decisions.jsonl");
    File::create_new(&decisions_path)?;
    let captures = (!options.no_capture).then(|| out.join("captures"));
    if let Some(directory) = &captures {
        fs::create_dir(directory)?;
    }
    let model = options.model.as_deref().unwrap_or("haiku");
    let mut trace = Trace::open(&out.join("trace.jsonl"))?;
    trace.event(
        None,
        "run_started",
        0,
        json!({ "case_count": scenario.cases.len(), "model_requested": model, "captures_enabled": captures.is_some() }),
    )?;
    println!("DeskSure | {} cases | Claude {model}", scenario.cases.len());
    println!("Run directory: {}", out.display());

    let mut child = DeskChild(
        Command::new(std::env::current_exe()?)
            .arg("desk")
            .arg(&scenario_path)
            .arg(&decisions_path)
            .arg("--guarded")
            .spawn()
            .context("Launch the intake window")?,
    );
    let result = drive(
        &scenario,
        &decisions_path,
        captures.as_deref(),
        model,
        child.0.id(),
        &mut trace,
    );
    if let Err(error) = &result {
        trace.event(
            None,
            "run_failed",
            0,
            json!({ "error": format!("{error:#}") }),
        )?;
    }

    let metrics = trace.metrics();
    write_json(&out.join("timings.json"), &metrics)?;
    let records = if decisions_path.try_exists()? {
        read_decisions(&decisions_path)?
    } else {
        Vec::new()
    };
    let report = verify(&scenario, &records);
    write_json(&out.join("verification.json"), &report)?;
    print_report(&report);
    trace.event(
        None,
        "outcome_verified",
        0,
        json!({ "passed": report.passed, "case_count": report.cases.len() }),
    )?;
    println!(
        "Local UI p50 {:.2} ms, p95 {:.2} ms ({} samples). Claude wall time {:.2} s ({} calls).",
        metrics.ui_p50_us as f64 / 1000.0,
        metrics.ui_p95_us as f64 / 1000.0,
        metrics.ui_actions,
        metrics.claude_total_us as f64 / 1_000_000.0,
        metrics.claude_calls
    );
    result?;
    ensure!(report.passed, "Outcome verification failed");
    if options.keep_open {
        println!("Close the intake window when finished reviewing.");
        ensure!(
            child.0.wait()?.success(),
            "The intake window exited with an error"
        );
    }
    Ok(())
}

fn drive(
    scenario: &Scenario,
    decisions_path: &Path,
    captures: Option<&Path>,
    model_name: &str,
    pid: u32,
    trace: &mut Trace,
) -> Result<()> {
    let started = Instant::now();
    let desktop = Desktop::attach(pid)?;
    let mut view = desktop.snapshot()?;
    ensure!(
        view.title == TITLE,
        "Unexpected target window {:?}",
        view.title
    );
    trace.event(
        None,
        "target_attached",
        micros(started),
        json!({ "pid": pid, "title": view.title }),
    )?;
    capture(pid, captures, "00-queue.png", None, trace)?;
    let policy = value(&view, POLICY)?.replace("\r\n", "\n");
    ensure!(
        !policy.trim().is_empty(),
        "Policy is missing from the queue window"
    );

    let mut history = Vec::with_capacity(scenario.cases.len());
    for (index, case) in scenario.cases.iter().enumerate() {
        let id = case.id.as_str();
        view = perform(&desktop, &view, trace, id, OPEN_NEXT, "open_case", || {
            desktop.invoke(OPEN_NEXT)
        })?;
        ensure!(
            value(&view, CASE_TITLE)?
                .split_once("  ·  ")
                .is_some_and(|(opened, _)| opened == id),
            "Opened case differs from the visible queue order"
        );
        ensure!(
            !view.controls.iter().any(|control| control.id == EVIDENCE),
            "Supporting evidence opened before requested"
        );
        view = perform(
            &desktop,
            &view,
            trace,
            id,
            OPEN_EVIDENCE,
            "open_supporting_documents",
            || desktop.invoke(OPEN_EVIDENCE),
        )?;
        let observed = model::Observation {
            case_id: id,
            header: value(&view, CASE_TITLE)?,
            overview: value(&view, OVERVIEW)?,
            evidence: value(&view, EVIDENCE)?,
        };
        ensure!(
            !observed.overview.trim().is_empty() && !observed.evidence.trim().is_empty(),
            "Case {id} is missing visible source text"
        );
        println!("{id} | opened supporting documents | waiting for Claude");
        trace.event(Some(id), "case_observed", 0, json!({ "header": observed.header, "overview": observed.overview, "evidence": observed.evidence }))?;
        capture(pid, captures, &format!("case-{id}.png"), Some(id), trace)?;

        let started = Instant::now();
        let reply = model::decide(model_name, &policy, &observed, &history)
            .with_context(|| format!("Plan decision for {id}"));
        let model_us = micros(started);
        trace.claude_us.push(model_us);
        if let Err(error) = &reply {
            trace.event(
                Some(id),
                "claude_call_failed",
                model_us,
                json!({ "error": format!("{error:#}") }),
            )?;
        }
        let reply = reply?;
        let remembered = model::RememberedCase::new(&observed, &reply.decision);
        trace.usage.add(&reply.usage);
        trace.claude_list_price_usd += reply.list_price_usd.unwrap_or_default();
        trace.event(
            Some(id),
            "claude_decision",
            model_us,
            json!({
                "model": reply.model, "api_ms": reply.api_ms, "usage": reply.usage,
                "input_total": reply.usage.input_total(), "list_price_usd": reply.list_price_usd, "prompt_bytes": reply.prompt_bytes,
                "earlier_cases": history.len(), "decision": reply.decision,
            }),
        )?;

        view = enter(&desktop, view, trace, &reply.decision)?;
        view = perform(
            &desktop,
            &view,
            trace,
            id,
            RECORD,
            "record_decision",
            || desktop.record(RECORD, &reply.decision),
        )?;
        let progress = format!("{} of {} recorded", index + 1, scenario.cases.len());
        ensure!(
            value(&view, PROGRESS)? == progress,
            "Decision for {id} was not recorded: {}",
            value(&view, STATUS_LINE)?
        );
        let records = read_decisions(decisions_path)?;
        ensure!(
            records.len() == index + 1 && records.last() == Some(&reply.decision),
            "Persisted decision for {id} differs from the visible form"
        );
        trace.event(
            Some(id),
            "record_verified",
            0,
            json!({ "progress": progress, "decision": reply.decision }),
        )?;
        history.push(remembered);
        println!(
            "{id} | {} {} | recorded and read back",
            reply.decision.status, reply.decision.amount
        );
    }
    capture(pid, captures, "99-complete.png", None, trace)?;
    Ok(())
}

fn capture(
    pid: u32,
    directory: Option<&Path>,
    name: &str,
    case_id: Option<&str>,
    trace: &mut Trace,
) -> Result<()> {
    let Some(directory) = directory else {
        return Ok(());
    };
    let started = Instant::now();
    let image = loop {
        match deskpilot_core::capture_window_png(pid) {
            Err(_) if started.elapsed() < std::time::Duration::from_millis(500) => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            result => break result,
        }
    };
    match image {
        Ok(bytes) => {
            fs::write(directory.join(name), &bytes)?;
            trace.event(
                case_id,
                "window_captured",
                micros(started),
                json!({ "path": format!("captures/{name}"), "bytes": bytes.len() }),
            )
        }
        Err(error) => trace.event(
            case_id,
            "capture_failed",
            micros(started),
            json!({ "error": error.to_string() }),
        ),
    }
}

fn perform(
    desktop: &Desktop,
    expected: &Snapshot,
    trace: &mut Trace,
    case: &str,
    id: i32,
    label: &str,
    action: impl FnOnce() -> Result<()>,
) -> Result<Snapshot> {
    let started = Instant::now();
    check_unchanged(desktop, expected)?;
    action().with_context(|| format!("Invoke {label} on {case}"))?;
    let after = desktop.snapshot()?;
    let elapsed_us = micros(started);
    trace.ui_us.push(elapsed_us);
    trace.event(
        Some(case),
        "ui_action",
        elapsed_us,
        json!({ "action": label, "control": id }),
    )?;
    Ok(after)
}

fn enter(
    desktop: &Desktop,
    mut view: Snapshot,
    trace: &mut Trace,
    decision: &Decision,
) -> Result<Snapshot> {
    for (id, label, desired) in [
        (STATUS, "set_status", &decision.status),
        (AMOUNT, "set_amount", &decision.amount),
        (NOTE, "set_rationale", &decision.note),
    ] {
        let started = Instant::now();
        check_unchanged(desktop, &view)?;
        desktop.set_text(id, desired)?;
        control_mut(&mut view, id)?.text.clone_from(desired);
        check_unchanged(desktop, &view).with_context(|| format!("Verify {label}"))?;
        let elapsed_us = micros(started);
        trace.ui_us.push(elapsed_us);
        trace.event(
            Some(&decision.case_id),
            "ui_action",
            elapsed_us,
            json!({ "action": label, "control": id }),
        )?;
    }
    Ok(view)
}

fn check_unchanged(desktop: &Desktop, expected: &Snapshot) -> Result<()> {
    ensure!(
        &desktop.snapshot()? == expected,
        "The intake window changed after observation. Run a fresh demo to avoid recording against stale data"
    );
    Ok(())
}

fn value(view: &Snapshot, id: i32) -> Result<&str> {
    view.controls
        .iter()
        .find(|c| c.id == id)
        .map(|c| c.text.as_str())
        .with_context(|| format!("Expected visible control {id}"))
}

fn control_mut(view: &mut Snapshot, id: i32) -> Result<&mut Control> {
    view.controls
        .iter_mut()
        .find(|c| c.id == id)
        .with_context(|| format!("Expected visible control {id}"))
}

fn print_report(report: &Verification) {
    for case in &report.cases {
        let status = if case.issues.is_empty() {
            "PASS"
        } else {
            "FAIL"
        };
        let issues = case.issues.join("; ");
        println!("{status} {} {issues}", case.case_id);
    }
    for issue in &report.issues {
        println!("FAIL {issue}");
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = File::create_new(path)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    writeln!(file)?;
    Ok(())
}

fn micros(started: Instant) -> u64 {
    started.elapsed().as_micros().try_into().unwrap_or(u64::MAX)
}

struct DeskChild(Child);

impl Drop for DeskChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Trace {
    file: File,
    start: Instant,
    ui_us: Vec<u64>,
    claude_us: Vec<u64>,
    usage: model::Usage,
    claude_list_price_usd: f64,
}

#[derive(Serialize)]
struct Metrics {
    ui_actions: usize,
    ui_p50_us: u64,
    ui_p95_us: u64,
    claude_calls: usize,
    claude_total_us: u64,
    claude_input_total: u64,
    claude_usage: model::Usage,
    claude_list_price_usd: f64,
    run_total_us: u64,
}

impl Trace {
    fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            file: File::create_new(path)?,
            start: Instant::now(),
            ui_us: Vec::new(),
            claude_us: Vec::new(),
            usage: model::Usage::default(),
            claude_list_price_usd: 0.0,
        })
    }

    fn event(
        &mut self,
        case_id: Option<&str>,
        kind: &str,
        elapsed_us: u64,
        data: Value,
    ) -> Result<()> {
        let event = json!({ "at_us": micros(self.start), "elapsed_us": elapsed_us, "case_id": case_id, "kind": kind, "data": data });
        serde_json::to_writer(&mut self.file, &event)?;
        writeln!(self.file)?;
        Ok(())
    }

    fn metrics(&self) -> Metrics {
        let mut times = self.ui_us.clone();
        times.sort_unstable();
        let percentile = |n: usize| {
            times
                .get((times.len() * n).div_ceil(100).saturating_sub(1))
                .copied()
                .unwrap_or_default()
        };
        Metrics {
            ui_actions: times.len(),
            ui_p50_us: percentile(50),
            ui_p95_us: percentile(95),
            claude_calls: self.claude_us.len(),
            claude_total_us: self.claude_us.iter().sum(),
            claude_input_total: self.usage.input_total(),
            claude_usage: self.usage,
            claude_list_price_usd: self.claude_list_price_usd,
            run_total_us: micros(self.start),
        }
    }
}
