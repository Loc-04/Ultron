//! Generate (or check) the Web and Python wire contract artifacts.
//!
//! The contract itself lives in `ultron::api_contract`; this example only
//! writes the rendered files, so there is exactly one place to change a
//! shape.
//!
//! ```text
//! cargo run --no-default-features --example api_contract              # print JSON
//! cargo run --no-default-features --example api_contract -- --write   # regenerate
//! cargo run --no-default-features --example api_contract -- --check   # drift gate
//! cargo run --no-default-features --example api_contract -- --print web/src/api/wire.generated.ts
//! ```
//!
//! `--print` exists for the container build, where only some of the output
//! directories are mounted.

use std::path::PathBuf;
use std::process::ExitCode;

use ultron::api_contract::{contract_json, generated_files, workspace_root};

fn main() -> ExitCode {
    let mut write = false;
    let mut check = false;
    let mut print: Option<String> = None;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--write" => write = true,
            "--check" => check = true,
            "--print" => print = arguments.next(),
            "-h" | "--help" => {
                println!("usage: api_contract [--write|--check|--print <path>]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    if let Some(path) = print {
        match generated_files().into_iter().find(|file| file.path == path) {
            Some(file) => {
                print!("{}", file.contents);
                return ExitCode::SUCCESS;
            }
            None => {
                eprintln!("no generated artifact at {path:?}");
                return ExitCode::from(2);
            }
        }
    }

    if write && check {
        eprintln!("--write and --check are mutually exclusive");
        return ExitCode::from(2);
    }

    if !write && !check {
        println!("{}", contract_json());
        return ExitCode::SUCCESS;
    }

    let root = workspace_root();
    let mut stale = Vec::new();
    for file in generated_files() {
        let path: PathBuf = root.join(file.path);
        if write {
            if let Some(parent) = path.parent() {
                if let Err(error) = std::fs::create_dir_all(parent) {
                    eprintln!("could not create {}: {error}", parent.display());
                    return ExitCode::FAILURE;
                }
            }
            match std::fs::write(&path, &file.contents) {
                Ok(()) => println!("wrote {}", path.display()),
                // A read-only mount (the container checks the Web types
                // read-only) is not a drift: the checked-in file is compared
                // by `--check` and by the contract test instead.
                Err(error) if error.kind() == std::io::ErrorKind::ReadOnlyFilesystem => {
                    match std::fs::read_to_string(&path) {
                        Ok(existing) if existing == file.contents => {
                            eprintln!("unchanged {}: read-only mount", path.display());
                        }
                        _ => {
                            eprintln!("{} is stale on a read-only mount; regenerate with --print", path.display());
                            return ExitCode::FAILURE;
                        }
                    }
                }
                Err(error) => {
                    eprintln!("could not write {}: {error}", path.display());
                    return ExitCode::FAILURE;
                }
            }
        } else {
            match std::fs::read_to_string(&path) {
                Ok(existing) if existing == file.contents => {}
                Ok(_) => stale.push(file.path),
                Err(error) => {
                    eprintln!("could not read {}: {error}", path.display());
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    if write {
        return ExitCode::SUCCESS;
    }

    if check {
        if stale.is_empty() {
            println!("the generated wire contract is up to date");
            return ExitCode::SUCCESS;
        }
        eprintln!("the generated wire contract has drifted: {}", stale.join(", "));
        eprintln!("regenerate with: cargo run --no-default-features --example api_contract -- --write");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
