#[cfg(windows)]
mod desk;
#[cfg(windows)]
mod model;
#[cfg(windows)]
mod run;

#[cfg(windows)]
mod scenario {
    pub use desksure::scenario::*;
}

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    let outcome = run::main();
    #[cfg(not(windows))]
    let outcome: anyhow::Result<()> = Err(anyhow::anyhow!(
        "DeskSure requires an interactive Windows desktop"
    ));

    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
