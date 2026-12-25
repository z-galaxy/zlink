use clap::{Parser, Subcommand};
use std::path::PathBuf;

/// Generate Rust code from Varlink IDL files.
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Command>,

    #[command(flatten)]
    pub generate: Generate,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Generate code from Varlink IDL file(s).
    Generate(Generate),
}

/// What to generate code from, and how, both with the `generate` command and without a command.
#[derive(clap::Args, Debug)]
pub struct Generate {
    /// Input Varlink IDL file(s).
    #[arg(value_name = "FILES", num_args = 1..)]
    pub files: Vec<PathBuf>,

    /// Output file path (defaults to stdout if not specified).
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Generate separate files for each interface (ignored if --output is specified).
    #[arg(short = 'm', long)]
    pub multiple_files: bool,

    /// Format the generated Rust code using rustfmt.
    #[arg(short = 'f', long)]
    pub rustfmt: bool,
}
