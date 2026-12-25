use clap::Parser;
use zlink_codegen::{CodegenOptions, Error};

mod cli;
use cli::{Args, Command, Generate};

fn main() -> Result<(), Error> {
    let args = Args::parse();

    // Handle the case where no command is provided (use files directly).
    let Generate {
        files,
        output,
        multiple_files,
        rustfmt,
    } = match args.command {
        Some(Command::Generate(generate)) => generate,
        None => args.generate,
    };

    if files.is_empty() {
        eprintln!("Error: No input files specified");
        eprintln!("Usage: zlink-codegen <FILES>... [OPTIONS]");
        std::process::exit(1);
    }

    // Create configuration from command-line arguments
    let config = CodegenOptions {
        files,
        output,
        multiple_files,
        rustfmt,
    };

    // Generate the files
    zlink_codegen::generate_files(&config)?;

    Ok(())
}
