use clap::Parser;

/// Your AIs agree before your code collides.
#[derive(Parser)]
#[command(name = "truce", version)]
struct Cli {}

fn main() {
    Cli::parse();
}
