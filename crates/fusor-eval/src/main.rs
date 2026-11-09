use clap::Parser;

/// Runs Fusor over a sample task set and records the outcome and cost of each task.
#[derive(Parser)]
#[command(name = "fusor-eval", version)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}
