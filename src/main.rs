use std::process::ExitCode;

use clap::Parser;
use qgate::cli::{Cli, EXIT_ERROR, run};

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    qgate::cli::supervise_if_asked();
    start()
}

#[tokio::main]
async fn start() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("qgate: error: {error:#}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}
