use clap::Parser;

/// `fusor <semver> (<git sha>)`, printed by `fusor --version`.
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("FUSOR_GIT_SHA"), ")");

/// Fusor: a terminal coding agent where a frontier lead model delegates
/// token-heavy work to cheaper sidekick models.
#[derive(Parser)]
#[command(name = "fusor", version = VERSION)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}
