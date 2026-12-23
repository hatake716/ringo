//! Native ROCm HIP environment wrapper (`strata-runtime`).

use std::env;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{self, Command};

fn prepend_env_path(key: &str, prefix: &str) {
    if prefix.is_empty() {
        return;
    }
    let val = match env::var(key) {
        Ok(existing) if !existing.is_empty() => format!("{prefix}:{existing}"),
        _ => prefix.to_string(),
    };
    unsafe { env::set_var(key, val) };
}

fn configure_runtime_env() {
    if let Ok(rocm_root) = env::var("STRATA_ROCM_ROOT")
        && !rocm_root.is_empty()
    {
        unsafe {
            env::set_var("ROCM_PATH", &rocm_root);
            env::set_var("HIP_PATH", &rocm_root);
            env::set_var("HIP_CLANG_PATH", format!("{rocm_root}/llvm/bin"));
            env::set_var("HIP_DEVICE_LIB_PATH", format!("{rocm_root}/amdgcn/bitcode"));
            env::set_var("DEVICE_LIB_PATH", format!("{rocm_root}/amdgcn/bitcode"));
            env::set_var("HIP_PLATFORM", "amd");
            env::set_var("HIP_COMPILER", "clang");
            env::set_var("HIP_RUNTIME", "rocclr");
            env::set_var("NIX_CC_USE_RESPONSE_FILE", "0");
        }
        prepend_env_path("CMAKE_PREFIX_PATH", &rocm_root);
        let rocm_bins = format!("{rocm_root}/bin:{rocm_root}/llvm/bin");
        prepend_env_path("PATH", &rocm_bins);
    }

    if let Ok(libs) = env::var("STRATA_RUNTIME_LIBRARIES")
        && !libs.is_empty()
    {
        prepend_env_path("LD_LIBRARY_PATH", &libs);
    }

    if let Ok(cc) = env::var("STRATA_GCC_BIN")
        && !cc.is_empty()
    {
        unsafe { env::set_var("CC", cc) };
    }
    if let Ok(cxx) = env::var("STRATA_GXX_BIN")
        && !cxx.is_empty()
    {
        unsafe { env::set_var("CXX", cxx) };
    }
    if env::var("SSL_CERT_FILE").map(|s| s.is_empty()).unwrap_or(true)
        && let Ok(ca) = env::var("STRATA_CA_BUNDLE")
        && !ca.is_empty()
    {
        unsafe { env::set_var("SSL_CERT_FILE", ca) };
    }
}

fn exec_command(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("Usage: strata-runtime COMMAND [ARGUMENT ...]");
        return 2;
    }
    if args[0] == "--zluda" {
        eprintln!("strata-runtime: --zluda has been removed; only ROCm HIP is supported");
        return 2;
    }
    configure_runtime_env();

    let prog = Path::new(&args[0]);
    let err = Command::new(prog).args(&args[1..]).exec();
    eprintln!("strata-runtime: failed to exec {}: {err}", prog.display());
    127
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    process::exit(exec_command(&args));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_or_zluda_flags() {
        assert_eq!(exec_command(&[]), 2);
        assert_eq!(exec_command(&["--zluda".to_string()]), 2);
        assert_eq!(
            exec_command(&["--zluda".to_string(), "echo".to_string()]),
            2
        );
    }
}
