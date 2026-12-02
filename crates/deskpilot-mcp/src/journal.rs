//! Action journal and step budget for the MCP server.
//!
//! Every tool call is appended to an optional JSONL file with ONLY metadata:
//! sequence number, time, tool name, ok/error and elapsed ms. Arguments,
//! results, field values and screenshots are never written, so the journal
//! cannot leak application content. A step budget stops runaway agents: after
//! `max_steps` tool calls, further calls are refused with a clear message.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use serde_json::json;

pub struct Journal {
    file: Option<Mutex<File>>,
    max_steps: u64,
    steps: Mutex<u64>,
}

impl Journal {
    pub fn new(path: Option<&Path>, max_steps: u64) -> Result<Self> {
        let file = match path {
            Some(p) => {
                if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir)?;
                }
                Some(Mutex::new(
                    OpenOptions::new().create(true).append(true).open(p)?,
                ))
            }
            None => None,
        };
        Ok(Self {
            file,
            max_steps,
            steps: Mutex::new(0),
        })
    }

    /// Reserve one step; errors when the budget is used up.
    pub fn begin(&self, tool: &str) -> Result<u64> {
        let mut n = self.steps.lock().unwrap_or_else(|e| e.into_inner());
        if *n >= self.max_steps {
            bail!(
                "step budget exhausted: {} tool calls used (--max-steps); stop and report what was done (refused: {tool})",
                self.max_steps
            );
        }
        *n += 1;
        Ok(*n)
    }

    /// Append one metadata record. Log write errors never fail the tool call.
    pub fn record(&self, step: u64, tool: &str, ok: bool, elapsed_ms: u64) {
        let Some(f) = &self.file else { return };
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let line =
            json!({ "seq": step, "ts_ms": ts, "tool": tool, "ok": ok, "elapsed_ms": elapsed_ms });
        if let Ok(mut f) = f.lock() {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn budget_and_metadata_only_log() {
        let dir = std::env::temp_dir().join(format!("deskpilot-journal-{}", std::process::id()));
        let path = dir.join("run.jsonl");
        let j = Journal::new(Some(&path), 2).unwrap();
        let s1 = j.begin("observe").unwrap();
        j.record(s1, "observe", true, 12);
        let s2 = j.begin("fill").unwrap();
        j.record(s2, "fill", false, 5);
        assert!(
            j.begin("invoke")
                .unwrap_err()
                .to_string()
                .contains("step budget exhausted")
        );
        let lines: Vec<Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["seq"], 2);
        assert_eq!(lines[1]["ok"], false);
        let keys: Vec<&String> = lines[0].as_object().unwrap().keys().collect();
        assert_eq!(
            keys.len(),
            5,
            "only seq, ts_ms, tool, ok, elapsed_ms: {keys:?}"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn no_file_is_fine() {
        let j = Journal::new(None, 1000).unwrap();
        for _ in 0..100 {
            j.begin("observe").unwrap();
        }
        j.record(1, "observe", true, 1);
    }
}
