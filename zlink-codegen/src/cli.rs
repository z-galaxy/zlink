use clap::{Parser, Subcommand};
use std::path::PathBuf;
use zlink_codegen::IntType;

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

    /// Rust integer type to generate for Varlink `int`.
    #[arg(long, global = true, default_value_t = IntType::I64, value_enum)]
    pub int_type: IntType,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_type_works_before_and_after_generate() {
        let before = Args::parse_from(["zlink-codegen", "--int-type", "u32", "generate", "a.idl"]);
        let Some(Command::Generate(before_gen)) = before.command else {
            panic!("expected generate subcommand");
        };
        assert_eq!(before_gen.int_type, IntType::U32);

        let after = Args::parse_from(["zlink-codegen", "generate", "--int-type", "u32", "a.idl"]);
        let Some(Command::Generate(after_gen)) = after.command else {
            panic!("expected generate subcommand");
        };
        assert_eq!(after_gen.int_type, IntType::U32);

        let direct = Args::parse_from(["zlink-codegen", "--int-type", "u32", "a.idl"]);
        assert!(direct.command.is_none());
        assert_eq!(direct.generate.int_type, IntType::U32);
    }
}
