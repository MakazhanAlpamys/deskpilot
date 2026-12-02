//! `deskpilot`: command-line front end to deskpilot-core, for humans and for
//! testing the engine without any AI model.
//!
//! Examples:
//!   deskpilot windows
//!   deskpilot observe --out shot.png
//!   deskpilot observe --title Notepad --marks --out marked.png
//!   deskpilot observe --pid 1234 --json
//!   deskpilot act '{"action":"key","combo":"ctrl+s"}' --title Notepad

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use clap::{Args, Parser, Subcommand};
use deskpilot_core::{Action, Desk, ObserveOpts, Target};

const ACTION_EXAMPLE: &str = r#"{"action":"key","combo":"ctrl+s"}"#;
const ACTION_EXAMPLES_MORE: &str =
    r#"{"action":"click","x":100,"y":200}, {"action":"wait","ms":10}"#;

#[derive(Parser)]
#[command(
    name = "deskpilot",
    version,
    about = "Observe and act on the Windows desktop without an AI model"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List visible windows: HWND, PID, size, title.
    Windows,
    /// Print the UI element list of the foreground window (or the target), optionally saving a screenshot.
    Observe {
        #[command(flatten)]
        target: TargetArgs,
        /// Draw numbered boxes for the UI elements on the screenshot (visible only with --out).
        #[arg(long)]
        marks: bool,
        /// Save the downscaled screenshot as PNG to this file.
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Print the observation as JSON instead of the element list (no base64 PNG in the output).
        #[arg(long)]
        json: bool,
    },
    /// Perform one action given as JSON and print the ActResult as JSON.
    Act {
        /// Action JSON, e.g. '{"action":"key","combo":"ctrl+s"}'.
        action: String,
        #[command(flatten)]
        target: TargetArgs,
    },
}

#[derive(Args)]
struct TargetArgs {
    /// Exact window handle from the windows command.
    #[arg(long, conflicts_with_all = ["pid", "title"])]
    hwnd: Option<isize>,
    /// Restrict observation and actions to the window of this process id.
    #[arg(long, conflicts_with = "title")]
    pid: Option<u32>,
    /// Restrict to a window whose title contains this text (case-insensitive).
    #[arg(long)]
    title: Option<String>,
}

impl TargetArgs {
    fn to_target(&self) -> Option<Target> {
        if self.pid.is_none() && self.title.is_none() && self.hwnd.is_none() {
            return None;
        }
        Some(Target {
            pid: self.pid,
            title_contains: self.title.clone(),
            hwnd: self.hwnd,
        })
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Windows => cmd_windows(),
        Cmd::Observe {
            target,
            marks,
            out,
            json,
        } => cmd_observe(&target, marks, out.as_deref(), json),
        Cmd::Act { action, target } => return cmd_act(&action, &target),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn cmd_windows() -> Result<()> {
    deskpilot_core::init_dpi();
    let mut rows = deskpilot_core::win::windows();
    rows.retain(|window| !window.title.trim().is_empty());
    rows.sort_by_key(|window| window.title.to_lowercase());
    println!("{:>10}  {:>8}  {:>12}  TITLE", "HWND", "PID", "SIZE");
    for window in &rows {
        let [_, _, width, height] = window.rect;
        let size = format!("{width}x{height}");
        println!(
            "{:>10}  {:>8}  {size:>12}  {}",
            window.hwnd, window.pid, window.title
        );
    }
    eprintln!("{} visible window(s)", rows.len());
    Ok(())
}

#[cfg(not(windows))]
fn cmd_windows() -> Result<()> {
    Err(anyhow!("Desktop window inventory requires Windows"))
}

fn cmd_observe(target: &TargetArgs, marks: bool, out: Option<&Path>, json: bool) -> Result<()> {
    if marks && out.is_none() {
        eprintln!("note: --marks only affects the saved image; add --out FILE to keep it");
    }
    let mut desk = Desk::new()?;
    desk.target = target.to_target();
    let opts = ObserveOpts {
        screenshot: out.is_some() || marks,
        marks,
        ..ObserveOpts::default()
    };
    let mut obs = desk.observe(&opts)?;

    if let Some(path) = out {
        let b64 = obs
            .png_b64
            .as_deref()
            .ok_or_else(|| anyhow!("no screenshot was captured"))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .context("decode screenshot")?;
        std::fs::write(path, &bytes).with_context(|| format!("write {}", path.display()))?;
        eprintln!(
            "saved {} ({}x{}, {} bytes)",
            path.display(),
            obs.width,
            obs.height,
            bytes.len()
        );
    }

    if json {
        obs.png_b64 = None;
        println!("{}", serde_json::to_string_pretty(&obs)?);
    } else {
        print!("{}", obs.elements_text());
    }
    Ok(())
}

fn cmd_act(action_json: &str, target: &TargetArgs) -> ExitCode {
    let action: Action = match serde_json::from_str(action_json) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: invalid action JSON: {e}");
            eprintln!("  got:            {action_json}");
            eprintln!("  valid example:  {ACTION_EXAMPLE}");
            eprintln!("  more examples:  {ACTION_EXAMPLES_MORE}");
            return ExitCode::from(2);
        }
    };
    match run_act(&action, target) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run_act(action: &Action, target: &TargetArgs) -> Result<String> {
    let mut desk = Desk::new()?;
    desk.target = target.to_target();
    let res = desk.act(action)?;
    Ok(serde_json::to_string_pretty(&res)?)
}
