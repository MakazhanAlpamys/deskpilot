//! `deskpilot-mcp`: an MCP server (stdio transport) that lets an AI client see
//! and operate a Windows application through `deskpilot-core`.
//!
//! Register it with Claude Code, scoped to one app's main window:
//!
//! ```text
//! claude mcp add deskpilot -- <path>/deskpilot-mcp.exe --title Notepad
//! ```
//!
//! Scope (required): `--pid <PID>`, `--title <TEXT>` or `--hwnd <HWND>`. The
//! window is resolved once at startup and pinned by HWND; there is no
//! whole-desktop mode. By default only UI Automation patterns are used
//! (Invoke / Value: no foreground stealing, no stray clicks); `--allow-physical`
//! also enables real mouse/keyboard input inside the pinned window.
//!
//! stdout carries only MCP JSON-RPC. Diagnostics go to stderr.

mod journal;
mod server;
mod worker;

use anyhow::Result;
use clap::{CommandFactory, Parser, error::ErrorKind};
use deskpilot_core::Target;
use rmcp::{ServiceExt, transport::stdio};

use server::{DeskPilotServer, Scope};
use worker::DeskWorker;

#[derive(Debug, Parser)]
#[command(
    name = "deskpilot-mcp",
    version,
    about = "MCP stdio server for the DeskPilot Windows computer-use engine"
)]
struct Cli {
    /// Restrict every observation and action to the main window of this process id.
    #[arg(long, value_name = "PID")]
    pid: Option<u32>,
    /// Restrict every observation and action to the window whose title contains TEXT (case-insensitive).
    #[arg(long, value_name = "TEXT")]
    title: Option<String>,
    /// Exact window handle (decimal) granted to the agent. Repeat to grant several
    /// windows; the agent switches between them with select_window.
    #[arg(long, value_name = "HWND")]
    hwnd: Vec<isize>,
    /// Full desktop mode: every visible window is granted, the session starts on
    /// the whole primary screen, real mouse/keyboard input is on, and the agent
    /// can list, select and launch applications.
    #[arg(long, conflicts_with_all = ["pid", "title", "hwnd"])]
    desktop: bool,
    /// Also allow real mouse/keyboard input (click x,y, type, key, scroll, drag).
    /// Off by default: the agent then acts only through UI Automation patterns.
    #[arg(long)]
    allow_physical: bool,
    /// Append one JSON line per tool call (sequence, time, tool, ok, elapsed ms;
    /// never arguments, field values or screenshots) to this file.
    #[arg(long, value_name = "FILE")]
    journal: Option<std::path::PathBuf>,
    /// Refuse further tool calls after this many (stops runaway loops).
    #[arg(long, value_name = "N", default_value_t = 200)]
    max_steps: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if !cli.desktop && cli.pid.is_none() && cli.title.is_none() && cli.hwnd.is_empty() {
        Cli::command()
            .error(
                ErrorKind::MissingRequiredArgument,
                "no scope: give --desktop (whole computer) or grant windows with --hwnd (repeatable), --pid or --title",
            )
            .exit();
    }
    deskpilot_core::init_dpi();
    let (scope, initial, allow_physical) = if cli.desktop {
        (Scope::Desktop, None, true)
    } else {
        // Resolve every grant to an exact HWND now, so the server can never drift
        // to another window that later matches the same pid/title.
        let mut granted: Vec<isize> = cli.hwnd.clone();
        if cli.pid.is_some() || cli.title.is_some() {
            let t = Target {
                pid: cli.pid,
                title_contains: cli.title.clone(),
                hwnd: None,
            };
            granted.push(t.find_hwnd()?);
        }
        granted.dedup();
        // Remember each window's owning process: a recycled handle is rejected later.
        let mut owned = Vec::with_capacity(granted.len());
        for h in &granted {
            let pid = deskpilot_core::win::owner(*h)
                .ok_or_else(|| anyhow::anyhow!("--hwnd {h} is not a valid window"))?;
            owned.push((*h, pid));
        }
        let first = Target {
            hwnd: Some(granted[0]),
            ..Default::default()
        };
        (Scope::Granted(owned), Some(first), cli.allow_physical)
    };
    let worker = DeskWorker::spawn(initial.clone(), allow_physical)?;
    let mode = if allow_physical {
        "semantic + physical input"
    } else {
        "semantic only (UIA patterns)"
    };
    eprintln!(
        "deskpilot-mcp: serving MCP over stdio, scope: {scope:?}, start: {initial:?}, mode: {mode}"
    );

    let journal = journal::Journal::new(cli.journal.as_deref(), cli.max_steps)?;
    let current = match initial.as_ref().and_then(|t| t.hwnd) {
        Some(h) => (h, deskpilot_core::win::owner(h).unwrap_or(0)),
        None => (0, 0),
    };
    let service = DeskPilotServer::new(worker, journal, scope, current)
        .serve(stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}
