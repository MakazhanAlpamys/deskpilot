#![windows_subsystem = "windows"]

#[cfg(windows)]
pub(crate) use deskpilot_app::runner;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn launch() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(mode) = args.next() else {
        return ui::run();
    };
    // Display diagnostics when invoked from an existing terminal.
    unsafe {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
    if mode == "--help" || mode == "-h" {
        println!("DeskPilot | deskpilot-app [run HWND TASK [--physical]]");
        return Ok(());
    }
    anyhow::ensure!(mode == "run", "Expected run HWND TASK [--physical]");
    let handle: isize = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("Missing HWND"))?
        .parse()?;
    let prompt = args.next().ok_or_else(|| anyhow::anyhow!("Missing task"))?;
    let physical = match args.next().as_deref() {
        None => false,
        Some("--physical") if args.next().is_none() => true,
        _ => anyhow::bail!("Expected run HWND TASK [--physical]"),
    };
    let window = deskpilot_core::win::windows()
        .into_iter()
        .find(|w| w.hwnd == handle)
        .ok_or_else(|| anyhow::anyhow!("Window {handle} is not visible"))?;
    let (send, recv) = std::sync::mpsc::channel();
    let _run = runner::start(vec![(handle, window.title)], physical, prompt, send)?;
    for event in recv {
        match event {
            runner::AgentEvent::Step(step) => eprintln!("{step}"),
            runner::AgentEvent::Done(summary) => {
                println!("{}", serde_json::to_string_pretty(&summary)?);
                return Ok(());
            }
            runner::AgentEvent::Failed(error) => anyhow::bail!("{error}"),
        }
    }
    anyhow::bail!("Agent process ended without reporting a result")
}

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    let outcome = launch();
    #[cfg(not(windows))]
    let outcome: anyhow::Result<()> = Err(anyhow::anyhow!("DeskPilot requires Windows"));

    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
