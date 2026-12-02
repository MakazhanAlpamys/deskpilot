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

use server::DeskPilotServer;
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
    /// Exact window handle (decimal) of the target window.
    #[arg(long, value_name = "HWND")]
    hwnd: Option<isize>,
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
    if cli.pid.is_none() && cli.title.is_none() && cli.hwnd.is_none() {
        Cli::command()
            .error(
                ErrorKind::MissingRequiredArgument,
                "no target: give --pid, --title or --hwnd; the server only ever acts on one app window",
            )
            .exit();
    }
    deskpilot_core::init_dpi();
    // Pin the exact window now, so the server can never drift to another window
    // that later matches the same pid/title.
    let mut target = Target {
        pid: cli.pid,
        title_contains: cli.title,
        hwnd: cli.hwnd,
    };
    let hwnd = target.find_hwnd()?;
    target.hwnd = Some(hwnd);
    let scope = format!("{target:?}");
    let worker = DeskWorker::spawn(Some(target), cli.allow_physical)?;
    let mode = if cli.allow_physical {
        "semantic + physical input"
    } else {
        "semantic only (UIA patterns)"
    };
    eprintln!("deskpilot-mcp: serving MCP over stdio, pinned target: {scope}, mode: {mode}");

    let journal = journal::Journal::new(cli.journal.as_deref(), cli.max_steps)?;
    let service = DeskPilotServer::new(worker, journal).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
