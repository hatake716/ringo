use std::env;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub fn util_linux(name: &str) -> PathBuf {
    Path::new(option_env!("GOOGLEBOOK_UTIL_LINUX").unwrap_or("/run/current-system/sw/bin"))
        .join(name)
}

// Nix pins these assets. A binary installed by hand can also use the VM's
// original directory layout, where the asset links sit beside the wrappers.
pub fn asset(configured: Option<&str>, relative: &str) -> io::Result<PathBuf> {
    if let Some(path) = configured {
        return Path::new(path).canonicalize();
    }
    let exe = env::current_exe()?;
    exe.with_file_name(relative).canonicalize()
}

pub fn exec(command: &mut Command) -> io::Result<()> {
    let error = command.exec();
    Err(io::Error::new(
        error.kind(),
        format!("{}: {error}", command.get_program().to_string_lossy()),
    ))
}

pub fn report(name: &str, result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{name}: {error}");
            ExitCode::FAILURE
        }
    }
}
