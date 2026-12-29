mod package;
mod project;

use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use package::Manifest;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "cext",
    version,
    about = "Build and inspect mochiOS CEXT V1 transports"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create an independent Rust transport project.
    New {
        project: PathBuf,
        /// Pin the endpoint to a numbered slot. Automatic assignment is the default.
        #[arg(long)]
        slot: Option<usize>,
    },
    /// Run service tests on the host, optionally filtering by test name.
    Test {
        #[arg(default_value = ".")]
        project: PathBuf,
        #[arg(long)]
        filter: Option<String>,
    },
    /// Compile a transport and package its entry.mcx.
    Build { project: PathBuf, output: PathBuf },
    /// Validate the complete set of boot bundles.
    Check { stage: PathBuf },
    /// Write the binary boot index to stdout or a file.
    Index {
        stage: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Wrap a prebuilt ELF with its V1 declaration.
    Package {
        manifest: PathBuf,
        elf: PathBuf,
        output: PathBuf,
    },
    /// Export the relocatable SDK and this host tool.
    Export { output: PathBuf },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::New { project, slot } => project::create(&project, slot)?,
        Command::Test { project, filter } => project::test(&project, filter.as_deref())?,
        Command::Build { project, output } => project::build(&project, &output)?,
        Command::Check { stage } => {
            ensure!(
                !package::boot_index(&stage)?.is_empty(),
                "no boot bundles found"
            );
        }
        Command::Index { stage, output } => {
            let index = package::boot_index(&stage)?;
            match output {
                Some(path) => fs::write(path, index)?,
                None => io::stdout().lock().write_all(&index)?,
            }
        }
        Command::Package {
            manifest,
            elf,
            output,
        } => {
            let text = fs::read_to_string(manifest)?;
            let elf = package::read_image(&elf)?;
            package::verify_declaration(&elf, &text)?;
            fs::write(output, Manifest::parse(&text)?.encode(&elf)?)?;
        }
        Command::Export { output } => project::export(&output)?,
    }
    Ok(())
}
