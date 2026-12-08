//! The `tidegate` binary: the server's commands, with nothing added ([`tidegate_server::cli::main`]).

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    tidegate_server::cli::main(&(), &arguments).await
}
