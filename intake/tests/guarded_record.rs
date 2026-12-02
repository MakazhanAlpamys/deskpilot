#![cfg(windows)]

use anyhow::{Context, Result, ensure};
use desksure::desktop::Desktop;
use desksure::scenario::{Decision, read_decisions};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn guarded_record_rejects_a_changed_amount_without_advancing() -> Result<()> {
    let run = TestRun::new()?;
    let scenario = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/ap-intake.json");
    let mut child = Command::new(env!("CARGO_BIN_EXE_desksure"))
        .arg("desk")
        .arg(scenario)
        .arg(&run.decisions)
        .arg("--guarded")
        .spawn()?;

    let result = check_guard(child.id(), &run.decisions);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn check_guard(pid: u32, log: &Path) -> Result<()> {
    let desktop = Desktop::attach(pid)?;
    let decision = Decision {
        case_id: "AP-041".into(),
        status: "Ready".into(),
        amount: "1140.00".into(),
        note: "Revised INV-8841-V2 matches receipt RCV-1138.".into(),
    };
    desktop.invoke(110)?;
    desktop.invoke(122)?;
    desktop.set_text(130, &decision.status)?;
    desktop.set_text(131, &decision.amount)?;
    desktop.set_text(132, &decision.note)?;

    desktop.invoke(140)?;
    ensure!(
        !log.try_exists()?,
        "a bare button click recorded a decision"
    );

    desktop.set_text(131, "1248.00")?;
    ensure!(
        desktop.record(140, &decision).is_err(),
        "changed amount was accepted"
    );
    ensure!(!log.try_exists()?, "rejected record wrote a decision");
    let snapshot = desktop.snapshot()?;
    let progress = snapshot
        .controls
        .iter()
        .find(|control| control.id == 102)
        .context("missing queue progress")?;
    ensure!(
        progress.text == "0 of 3 recorded",
        "rejected record advanced the queue"
    );

    desktop.set_text(131, &decision.amount)?;
    desktop.record(140, &decision)?;
    ensure!(
        read_decisions(log)? == vec![decision],
        "recorded decision differs from the guarded request"
    );
    Ok(())
}

struct TestRun {
    path: PathBuf,
    decisions: PathBuf,
}

impl TestRun {
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "desksure-guard-test-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        let decisions = path.join("decisions.jsonl");
        Ok(Self { path, decisions })
    }
}

impl Drop for TestRun {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.decisions);
        let _ = fs::remove_dir(&self.path);
    }
}
