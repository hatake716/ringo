//! This module implements a wrapper around snix-eval's [EvalIO] type,
//! adding functionality which is required by snix-cli:
//!
//! 1. Handling the C++ Nix `__corepkgs__`-hack for nixpkgs bootstrapping.
//!
//! All uses of [EvalIO] in snix-cli must make use of this wrapper,
//! otherwise nixpkgs bootstrapping will not work.

use snix_eval::{EvalIO, FileType};
use std::ffi::{OsStr, OsString};
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

const COREPKGS_DIR: &str = "/__corepkgs__";
const COREPKGS_FETCHURL: &str = "/__corepkgs__/fetchurl.nix";
const COREPKGS_UNPACK_CHANNEL: &str = "/__corepkgs__/unpack-channel.nix";
const COREPKGS_BUILDENV: &str = "/__corepkgs__/buildenv.nix";
const COREPKGS_CONFIG: &str = "/__corepkgs__/config.nix";

const UNPACK_CHANNEL_NIX: &[u8] = br#"{ name, channelName, src }:
derivation {
  system = "builtin";
  builder = "builtin:unpack-channel";
  inherit name channelName src;
  preferLocalBuild = true;
}
"#;

const BUILDENV_NIX: &[u8] = br#"{ derivations, manifest, ignoreCollisions ? false, checkCollisionContents ? true }:
derivation {
  name = "user-environment";
  system = "builtin";
  builder = "builtin:buildenv";
  inherit derivations manifest ignoreCollisions checkCollisionContents;
  preferLocalBuild = true;
}
"#;

const CONFIG_NIX: &[u8] = br#"{
  nixStore = builtins.storeDir;
  nixDataDir = "/usr/share";
  nixLogDir = "/nix/var/log/nix";
  nixStateDir = "/nix/var/nix";
  nixConfDir = "/etc/nix";
  nixBinDir = "/usr/bin";
  nixVersion = builtins.nixVersion;
}
"#;

// TODO: Merge this together with SnixStoreIO?
pub struct SnixIO<T> {
    // Actual underlying [EvalIO] implementation.
    actual: T,
}

impl<T> SnixIO<T> {
    pub fn new(actual: T) -> Self {
        Self { actual }
    }
}

impl<T> EvalIO for SnixIO<T>
where
    T: AsRef<dyn EvalIO>,
{
    fn store_dir(&self) -> Option<String> {
        self.actual.as_ref().store_dir()
    }

    fn import_path(&self, path: &Path) -> io::Result<PathBuf> {
        self.actual.as_ref().import_path(path)
    }

    fn path_exists(&self, path: &Path) -> io::Result<bool> {
        if path == Path::new(COREPKGS_DIR)
            || path == Path::new(COREPKGS_FETCHURL)
            || path == Path::new(COREPKGS_UNPACK_CHANNEL)
            || path == Path::new(COREPKGS_BUILDENV)
            || path == Path::new(COREPKGS_CONFIG)
        {
            return Ok(true);
        }

        self.actual.as_ref().path_exists(path)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn io::Read>> {
        if path == Path::new(COREPKGS_FETCHURL) {
            return Ok(Box::new(Cursor::new(include_bytes!("fetchurl.nix"))));
        }
        if path == Path::new(COREPKGS_UNPACK_CHANNEL) {
            return Ok(Box::new(Cursor::new(UNPACK_CHANNEL_NIX)));
        }
        if path == Path::new(COREPKGS_BUILDENV) {
            return Ok(Box::new(Cursor::new(BUILDENV_NIX)));
        }
        if path == Path::new(COREPKGS_CONFIG) {
            return Ok(Box::new(Cursor::new(CONFIG_NIX)));
        }

        self.actual.as_ref().open(path)
    }

    fn file_type(&self, path: &Path) -> io::Result<FileType> {
        if path == Path::new(COREPKGS_DIR) {
            return Ok(FileType::Directory);
        }
        if path == Path::new(COREPKGS_FETCHURL)
            || path == Path::new(COREPKGS_UNPACK_CHANNEL)
            || path == Path::new(COREPKGS_BUILDENV)
            || path == Path::new(COREPKGS_CONFIG)
        {
            return Ok(FileType::Regular);
        }

        self.actual.as_ref().file_type(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<(bytes::Bytes, FileType)>> {
        if path == Path::new(COREPKGS_DIR) {
            return Ok(vec![
                (bytes::Bytes::from_static(b"buildenv.nix"), FileType::Regular),
                (bytes::Bytes::from_static(b"config.nix"), FileType::Regular),
                (bytes::Bytes::from_static(b"fetchurl.nix"), FileType::Regular),
                (
                    bytes::Bytes::from_static(b"unpack-channel.nix"),
                    FileType::Regular,
                ),
            ]);
        }

        self.actual.as_ref().read_dir(path)
    }

    fn get_env(&self, key: &OsStr) -> Option<OsString> {
        self.actual.as_ref().get_env(key)
    }
}
