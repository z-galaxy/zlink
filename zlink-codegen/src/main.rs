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
        int_type,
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
    let mut config = CodegenOptions::new(files)
        .with_multiple_files(multiple_files)
        .with_rustfmt(rustfmt)
        .with_int_type(int_type);
    if let Some(output) = output {
        config = config.with_output(output);
    }

    // Generate the files
    zlink_codegen::generate_files(&config)?;

    Ok(())
}
