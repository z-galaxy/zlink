#![doc(
    html_logo_url = "https://raw.githubusercontent.com/z-galaxy/zlink/3660d731d7de8f60c8d82e122b3ece15617185e4/data/logo.png"
)]
//! Code generation for Varlink interfaces.

use std::{
    fs,
    path::{Path, PathBuf},
    slice,
};
use zlink::idl::Interface;

#[cfg(doctest)]
mod doctests {
    // Book markdown checks. The other chapters are checked from the `zlink` crate; this one is
    // checked from here because its code-generation examples depend on this crate, which `zlink`
    // can't (dev-)depend on without creating a dependency cycle.
    doc_comment::doctest!("../../book/src/introspection.md");
}

mod codegen;
pub use codegen::CodeGenerator;
mod error;
pub use self::error::Error;
mod int_type;
pub use int_type::IntType;

/// Generate Rust code from a Varlink interface.
///
/// # Errors
///
/// - [`Error::Fmt`] - Writing to the internal output buffer failed.
pub fn generate_interface(interface: &Interface<'_>) -> Result<String, Error> {
    let mut generator = CodeGenerator::new();
    generator.generate_interface(interface, false)?;
    Ok(generator.output())
}

/// Generate Rust code from multiple Varlink interfaces.
///
/// # Errors
///
/// - [`Error::Fmt`] - Writing to the internal output buffer failed.
pub fn generate_interfaces(interfaces: &[Interface<'_>]) -> Result<String, Error> {
    generate_interfaces_with_int_type(interfaces, IntType::default())
}

/// Format generated Rust code using rustfmt.
///
/// # Errors
///
/// - [`Error::Io`] - Spawning or communicating with the `rustfmt` process failed.
/// - [`Error::InvalidUtf8`] - `rustfmt` produced output that was not valid UTF-8.
pub fn format_code(code: &str) -> Result<String, Error> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };

    let mut child = Command::new("rustfmt")
        .arg("--edition=2021")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(code.as_bytes())?;
    }

    let output = child.wait_with_output()?;

    if !output.status.success() {
        // If rustfmt fails, return the original code.
        eprintln!(
            "Warning: rustfmt failed: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        return Ok(code.to_string());
    }

    String::from_utf8(output.stdout).map_err(Error::from)
}

/// Configuration options for Varlink code generation.
///
/// See [`generate_files`] for an end-to-end usage example.
pub struct CodegenOptions {
    files: Vec<PathBuf>,
    output: Option<PathBuf>,
    multiple_files: bool,
    rustfmt: bool,
    int_type: IntType,
}

impl CodegenOptions {
    /// Create options for generating code from the given Varlink IDL `files`.
    pub fn new<F>(files: F) -> Self
    where
        F: IntoIterator<Item = PathBuf>,
    {
        Self {
            files: files.into_iter().collect(),
            output: None,
            multiple_files: false,
            rustfmt: false,
            int_type: IntType::default(),
        }
    }

    /// Set the output file path (defaults to stdout if not specified).
    pub fn with_output<P>(mut self, output: P) -> Self
    where
        P: Into<PathBuf>,
    {
        self.output = Some(output.into());
        self
    }

    /// Generate separate files for each interface (ignored if an output file is specified).
    ///
    /// Default value: false
    pub fn with_multiple_files(mut self, multiple_files: bool) -> Self {
        self.multiple_files = multiple_files;
        self
    }

    /// Set whether to format the generated Rust code using `rustfmt`.
    ///
    /// Default value: false
    pub fn with_rustfmt(mut self, rustfmt: bool) -> Self {
        self.rustfmt = rustfmt;
        self
    }

    /// Set the Rust integer type to generate for Varlink `int`.
    ///
    /// Default value: [`IntType::I64`]
    pub fn with_int_type(mut self, int_type: IntType) -> Self {
        self.int_type = int_type;
        self
    }

    /// The input Varlink IDL file(s).
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// The output file path, if one was specified.
    pub fn output(&self) -> Option<&Path> {
        self.output.as_deref()
    }

    /// Whether separate files per interface were requested (ignored if an output path is set).
    pub fn multiple_files(&self) -> bool {
        self.multiple_files
    }

    /// Whether the generated Rust code is formatted using `rustfmt`.
    pub fn rustfmt(&self) -> bool {
        self.rustfmt
    }

    /// The Rust integer type generated for Varlink `int`.
    pub fn int_type(&self) -> IntType {
        self.int_type
    }
}

/// Generate Rust source files from Varlink interface files.
///
/// This function reads Varlink interface definition files from [`CodegenOptions::files`], parses
/// them, generates corresponding Rust code, and handles output based on the configuration.
///
/// # Behavior
///
/// - With [`CodegenOptions::with_output`]: Generates a single file with all interfaces combined.
/// - With [`CodegenOptions::with_multiple_files`]`(true)` and no output path: Generates separate
///   `.rs` files for each interface in the current working directory. The output filename is
///   derived from the interface name (dots replaced with underscores and converted to lowercase).
/// - Otherwise: Writes the generated code to stdout.
///
/// # Arguments
///
/// * `config` - Code generation options containing input files, output configuration, and
///   formatting options.
///
/// # Returns
///
/// Returns `Ok(())` on successful code generation and output.
///
/// # Errors
///
/// This function will return an error if:
/// - [`Error::InvalidArgument`] - No input files were specified.
/// - [`Error::Io`] - File I/O failed (reading input, writing output or invoking `rustfmt`).
/// - [`Error::Zlink`] - A Varlink interface definition is malformed or invalid.
/// - [`Error::Fmt`] - Writing to the internal output buffer failed.
/// - [`Error::InvalidUtf8`] - `rustfmt` produced output that was not valid UTF-8.
///
/// # Examples
///
/// ```no_run
/// use zlink_codegen::CodegenOptions;
///
/// let config = CodegenOptions::new(["interface.varlink".into()])
///     .with_output("generated.rs")
///     .with_rustfmt(true);
/// zlink_codegen::generate_files(&config).expect("Failed to generate code");
/// ```
pub fn generate_files(config: &CodegenOptions) -> Result<(), Error> {
    use std::io::Write;

    if config.files.is_empty() {
        return Err(Error::InvalidArgument);
    }

    // Read and parse all interface files
    let file_contents = config
        .files
        .iter()
        .map(fs::read_to_string)
        .collect::<Result<Vec<_>, _>>()?;
    let interfaces = file_contents
        .iter()
        .map(|content| Interface::try_from(content.as_str()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(zlink::Error::from)?;

    let generate = |interfaces: &[Interface<'_>]| {
        let code = generate_interfaces_with_int_type(interfaces, config.int_type)?;

        if config.rustfmt {
            format_code(&code)
        } else {
            Ok(code)
        }
    };

    // Determine output mode
    if let Some(output_path) = &config.output {
        // Single output file mode
        fs::write(output_path, generate(&interfaces)?)?;
    } else if config.multiple_files {
        // Multiple output files mode - generate separate file for each interface
        for interface in &interfaces {
            // Generate output filename from interface name
            let filename = interface_to_filename(interface.name());
            let output_path = PathBuf::from(filename);

            fs::write(&output_path, generate(slice::from_ref(interface))?)?;
        }
    } else {
        // Stdout mode
        std::io::stdout().write_all(generate(&interfaces)?.as_bytes())?;
    }

    Ok(())
}

fn generate_interfaces_with_int_type(
    interfaces: &[Interface<'_>],
    int_type: IntType,
) -> Result<String, Error> {
    let mut generator = CodeGenerator::new().with_int_type(int_type);

    // Add module-level header for multiple interfaces.
    if interfaces.len() > 1 {
        generator.write_module_header()?;
    }

    for interface in interfaces {
        // Skip module header for all interfaces when generating multiple.
        let skip_header = interfaces.len() > 1;
        generator.generate_interface(interface, skip_header)?;
    }
    Ok(generator.output())
}

/// Convert an interface name to a filename.
///
/// The filename is converted to lowercase to comply with Rust's naming conventions.
///
/// For example: `"org.example.Interface"` → `"org_example_interface.rs"`
fn interface_to_filename(interface_name: &str) -> String {
    format!("{}.rs", interface_name.replace('.', "_").to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_interface_to_filename() {
        assert_eq!(
            interface_to_filename("org.example.Interface"),
            "org_example_interface.rs"
        );
        assert_eq!(
            interface_to_filename("com.example.MyService"),
            "com_example_myservice.rs"
        );
        assert_eq!(
            interface_to_filename("SimpleInterface"),
            "simpleinterface.rs"
        );
        assert_eq!(
            interface_to_filename("org.varlink.service"),
            "org_varlink_service.rs"
        );
    }
}
