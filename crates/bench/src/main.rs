//! Tidegate's benchmark (`docs/benchmarks.md`).
//!
//! `seed` makes multi-tenant organizations through the store, with as much history
//! as asked for, and writes the plan the load needs: each organization's id, keys, meters, and
//! budgets. `run` drives the server's HTTP API from that plan with a closed loop of concurrent
//! callers for a while, and reports each operation's throughput and latency, and, when it can
//! see them, the CPU the server and Postgres spent per request and what each statement cost.
//! `tools/bench.sh` runs the whole matrix in containers. `sample` gives the development
//! organization a month of data, for `pnpm dev`.
//!
//! A tool, not the server: every failure ends the run, so failures are `eyre` reports, and it
//! reads the clock itself, since timing is its job.

mod load;
mod measure;
mod sample;
mod seed;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Tidegate's benchmark.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Makes multi-tenant organizations with history, and writes the load's plan.
    Seed(seed::Args),
    /// Drives the server with one scenario and reports what it measured.
    Run(load::Args),
    /// Gives the development organization a month of sample data, or tops up its history.
    Sample(sample::Args),
}

/// The plan `seed` writes and `run` reads, by default.
pub fn default_plan() -> PathBuf {
    PathBuf::from("bench-plan.json")
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    match Cli::parse().command {
        Command::Seed(args) => seed::seed(args).await,
        Command::Run(args) => load::run(args).await,
        Command::Sample(args) => sample::sample(args).await,
    }
}
