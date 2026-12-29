//! C++ Nix-compatible exit/error codes and OS-language diagnostic formatting for RNIX.
//!
//! Ensures every CLI failure emits:
//! 1. The clean C++ Nix-compatible primary error message (preserving original English
//!    text and avoiding duplicate `error: error[...]` prefixes).
//! 2. A localized diagnostic block in the OS-configured language (`LC_ALL` > `LC_MESSAGES`
//!    > `LANG` / `LANGUAGE`, falling back to `90-ringo-locale.conf` and `/etc/locale.conf`):
//!    - C++ Nix-compliant error code (and category, plus Snix eval code `[E0xx]` when applicable)
//!    - Clear explanation of what went wrong
//!    - Concrete, numbered steps to fix or diagnose the issue
//!
//! Exit codes strictly follow C++ Nix conventions:
//! - `1`: General / evaluation / parse / CLI / store / flake / network / daemon / I/O error
//! - `100`: Generic build failure (builder non-zero exit, missing output, outputChecks, etc.)
//! - `101`: Build timeout (`timeout` exceeded)
//! - `102`: Hash mismatch (fixed-output / content-addressed derivation `outputHash` mismatch)
//! - `104`: Not deterministic (`--check` rebuild produced a different hash)
//! - `100..=111`: Bitwise OR combination when `--keep-going` encounters multiple build failure kinds
//! - `1..=7` (`nix store verify` / `nix-store --verify`): `1` corrupted/missing, `2` untrusted, `4` other

use std::env;
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use nix_compat::nix_daemon::types::BuildStatus;
use snix_eval::ErrorKind as EvalErrorKind;

pub const EXIT_GENERAL: u8 = 1;
pub const EXIT_BUILD_GENERIC: u8 = 100;
pub const EXIT_BUILD_TIMEOUT: u8 = 101;
pub const EXIT_BUILD_HASH_MISMATCH: u8 = 102;
pub const EXIT_BUILD_NOT_DETERMINISTIC: u8 = 104;

pub const VERIFY_CORRUPTED: u8 = 1;
#[allow(dead_code)]
pub const VERIFY_UNTRUSTED: u8 = 2;
#[allow(dead_code)]
pub const VERIFY_OTHER: u8 = 4;

/// Supported diagnostic output languages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Ja,
    En,
}

/// Structured error carried inside `io::Error` so RNIX can preserve C++ Nix exit codes
/// and exact diagnostic context across layers without losing information.
#[derive(Debug, Clone)]
pub struct RnixError {
    pub exit_code: u8,
    pub kind: RnixErrorKind,
    pub raw_message: String,
}

#[derive(Debug, Clone)]
pub enum RnixErrorKind {
    Eval {
        snix_code: &'static str,
        detail: EvalDetail,
    },
    Build {
        status_code: u8,
        builder_exit_code: Option<i32>,
        drv_path: Option<String>,
        expected_hash: Option<String>,
        got_hash: Option<String>,
    },
    CombinedBuild {
        status_code: u8,
        count: usize,
    },
    StoreVerify {
        bits: u8,
    },
    General,
}

/// Optional extracted context from `snix_eval::ErrorKind`.
#[derive(Debug, Clone, Default)]
pub struct EvalDetail {
    pub attr_name: Option<String>,
    pub expected_type: Option<String>,
    pub actual_type: Option<String>,
    pub var_name: Option<String>,
    pub path: Option<String>,
    pub arg_name: Option<String>,
    pub hash_type: Option<String>,
    pub inner_message: Option<String>,
}

/// Human-readable localized diagnostic summary attached to an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    pub exit_code: u8,
    pub code_label: String,
    pub category: String,
    pub summary: String,
    pub suggestions: Vec<String>,
}

impl fmt::Display for RnixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw_message)
    }
}

impl std::error::Error for RnixError {}

impl RnixError {
    /// Wrap a `snix_eval::EvaluationResult` preserving the primary error's Snix code and details.
    pub fn from_eval_result(res: &snix_eval::EvaluationResult) -> io::Error {
        let mut msg = String::new();
        for err in &res.errors {
            msg.push_str(&err.fancy_format_str());
            msg.push('\n');
        }
        let trimmed = msg.trim_end().to_string();
        if let Some(first) = res.errors.first() {
            let root = first.innermost();
            let snix_code = root.code();
            let detail = extract_eval_detail(&root.kind);
            return io::Error::other(Self {
                exit_code: EXIT_GENERAL,
                kind: RnixErrorKind::Eval { snix_code, detail },
                raw_message: if trimmed.is_empty() {
                    root.to_string()
                } else {
                    trimmed
                },
            });
        }
        io::Error::other(Self {
            exit_code: EXIT_GENERAL,
            kind: RnixErrorKind::General,
            raw_message: if trimmed.is_empty() {
                "evaluation failed".to_string()
            } else {
                trimmed
            },
        })
    }

    /// Wrap a local scheduler build error with its C++ Nix build exit code (`100`/`101`/`102`/`104`).
    pub fn from_build_error(drv_path: Option<&str>, err: &io::Error) -> io::Error {
        if let Some(existing) = err.get_ref().and_then(|e| e.downcast_ref::<RnixError>()) {
            return io::Error::new(err.kind(), existing.clone());
        }
        let msg = err.to_string();
        let status_code = classify_build_exit_code(err.kind(), &msg, None);
        let builder_exit_code = extract_builder_exit_code(&msg);
        let (expected_hash, got_hash) = extract_hash_mismatch(&msg);
        let drv = drv_path
            .map(ToOwned::to_owned)
            .or_else(|| extract_drv_path(&msg));
        io::Error::new(
            err.kind(),
            Self {
                exit_code: status_code,
                kind: RnixErrorKind::Build {
                    status_code,
                    builder_exit_code,
                    drv_path: drv,
                    expected_hash,
                    got_hash,
                },
                raw_message: msg,
            },
        )
    }

    /// Wrap a daemon `BuildStatus` failure with its C++ Nix build exit code (`100`/`101`/`102`/`104`).
    pub fn from_build_status(drv_path: &str, status: BuildStatus, msg: &str) -> io::Error {
        let status_code = classify_build_exit_code(io::ErrorKind::Other, msg, Some(status));
        let builder_exit_code = extract_builder_exit_code(msg);
        let (expected_hash, got_hash) = extract_hash_mismatch(msg);
        let formatted = if msg.starts_with("builder for ")
            || msg.starts_with("hash mismatch")
            || msg.starts_with("derivation '")
            || msg.starts_with("build of '")
        {
            msg.to_string()
        } else {
            format!("build of '{drv_path}' failed ({status:?}): {msg}")
        };
        io::Error::other(Self {
            exit_code: status_code,
            kind: RnixErrorKind::Build {
                status_code,
                builder_exit_code,
                drv_path: Some(drv_path.to_string()),
                expected_hash,
                got_hash,
            },
            raw_message: formatted,
        })
    }

    /// Return a combined `--keep-going` build failure carrying the C++ Nix bitwise OR exit code.
    pub fn combined_build_failure(status_code: u8, count: usize) -> io::Error {
        let msg = if count == 1 {
            "1 build failed".to_string()
        } else {
            format!("{count} builds failed")
        };
        io::Error::other(Self {
            exit_code: status_code,
            kind: RnixErrorKind::CombinedBuild { status_code, count },
            raw_message: msg,
        })
    }

    /// Return a `nix store verify` / `nix-store --verify` failure carrying C++ Nix bitmask `1..=7`.
    pub fn store_verify(bits: u8, msg: impl Into<String>) -> io::Error {
        let code = if bits == 0 { VERIFY_OTHER } else { bits };
        io::Error::other(Self {
            exit_code: code,
            kind: RnixErrorKind::StoreVerify { bits: code },
            raw_message: msg.into(),
        })
    }

    /// Carry an explicit C++ Nix exit code (e.g., from legacy daemon protocol `<= 25`).
    pub fn with_exit_code(exit_code: u8, msg: impl Into<String>) -> io::Error {
        let raw_message = msg.into();
        let kind = if is_build_exit_code(exit_code) {
            let (expected_hash, got_hash) = extract_hash_mismatch(&raw_message);
            RnixErrorKind::Build {
                status_code: exit_code,
                builder_exit_code: extract_builder_exit_code(&raw_message),
                drv_path: extract_drv_path(&raw_message),
                expected_hash,
                got_hash,
            }
        } else {
            RnixErrorKind::General
        };
        io::Error::other(Self {
            exit_code,
            kind,
            raw_message,
        })
    }
}

/// Return true if `code` is a C++ Nix build failure exit code (`100..=111`).
pub fn is_build_exit_code(code: u8) -> bool {
    (100..=111).contains(&code)
}

/// Combine two exit codes using C++ Nix `--keep-going` bitwise OR rules for `100..=111`.
pub fn combine_build_exit_codes(a: u8, b: u8) -> u8 {
    match (is_build_exit_code(a), is_build_exit_code(b)) {
        (true, true) => a | b,
        (true, false) => a,
        (false, true) => b,
        (false, false) => {
            if a == 0 {
                b
            } else {
                a
            }
        }
    }
}

/// Extract the C++ Nix exit code associated with `err`.
pub fn exit_code_for_error(err: &io::Error) -> u8 {
    if let Some(re) = err.get_ref().and_then(|e| e.downcast_ref::<RnixError>()) {
        return re.exit_code;
    }
    let msg = err.to_string();
    if is_build_message(&msg) {
        classify_build_exit_code(err.kind(), &msg, None)
    } else {
        EXIT_GENERAL
    }
}

/// Detect the OS display language using POSIX precedence with Ringo/NixOS locale file fallbacks.
pub fn detect_os_lang() -> Lang {
    let lc_all = env::var("LC_ALL").ok();
    let lc_messages = env::var("LC_MESSAGES").ok();
    let lang = env::var("LANG").ok();
    let language = env::var("LANGUAGE").ok();

    let all_empty = [
        lc_all.as_deref(),
        lc_messages.as_deref(),
        lang.as_deref(),
        language.as_deref(),
    ]
    .iter()
    .all(|v| v.map(str::trim).unwrap_or("").is_empty());

    let file_locale = if all_empty {
        read_fallback_locale_file()
    } else {
        None
    };

    detect_lang_from(
        lc_all.as_deref(),
        lc_messages.as_deref(),
        lang.as_deref(),
        language.as_deref(),
        file_locale.as_deref(),
    )
}

/// Pure, unit-testable OS language resolution.
pub fn detect_lang_from(
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
    language: Option<&str>,
    file_locale: Option<&str>,
) -> Lang {
    fn non_empty(v: Option<&str>) -> Option<&str> {
        v.map(str::trim).filter(|s| !s.is_empty())
    }

    let posix = non_empty(lc_all)
        .or_else(|| non_empty(lc_messages))
        .or_else(|| non_empty(lang));

    if let Some(val) = posix {
        if is_c_locale(val) {
            return Lang::En;
        }
        if let Some(langs) = non_empty(language)
            && let Some(resolved) = parse_language_list(langs)
        {
            return resolved;
        }
        if let Some(resolved) = parse_locale_tag(val) {
            return resolved;
        }
        return Lang::En;
    }

    if let Some(langs) = non_empty(language)
        && let Some(resolved) = parse_language_list(langs)
    {
        return resolved;
    }

    if let Some(fl) = non_empty(file_locale) {
        if is_c_locale(fl) {
            return Lang::En;
        }
        if let Some(resolved) = parse_locale_tag(fl) {
            return resolved;
        }
    }

    Lang::En
}

fn is_c_locale(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower == "c" || lower == "posix" || lower.starts_with("c.")
}

fn parse_locale_tag(tag: &str) -> Option<Lang> {
    let lower = tag.trim().to_ascii_lowercase();
    if lower == "ja"
        || lower.starts_with("ja_")
        || lower.starts_with("ja-")
        || lower.starts_with("ja.")
    {
        Some(Lang::Ja)
    } else if lower == "en"
        || lower.starts_with("en_")
        || lower.starts_with("en-")
        || lower.starts_with("en.")
    {
        Some(Lang::En)
    } else {
        None
    }
}

fn parse_language_list(list: &str) -> Option<Lang> {
    for entry in list.split(':') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(l) = parse_locale_tag(trimmed) {
            return Some(l);
        }
    }
    None
}

fn read_fallback_locale_file() -> Option<String> {
    let mut candidates = Vec::new();
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        candidates.push(PathBuf::from(xdg).join("environment.d/90-ringo-locale.conf"));
    }
    if let Ok(home) = env::var("HOME")
        && !home.trim().is_empty()
    {
        candidates.push(PathBuf::from(home).join(".config/environment.d/90-ringo-locale.conf"));
    }
    candidates.push(PathBuf::from("/etc/locale.conf"));

    for path in candidates {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Some(val) = parse_locale_conf(&text)
        {
            return Some(val);
        }
    }
    None
}

fn parse_locale_conf(text: &str) -> Option<String> {
    let mut lc_all = None;
    let mut lc_messages = None;
    let mut lang = None;
    let mut language = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if val.is_empty() {
            continue;
        }
        match key {
            "LC_ALL" => lc_all = Some(val.to_string()),
            "LC_MESSAGES" => lc_messages = Some(val.to_string()),
            "LANG" => lang = Some(val.to_string()),
            "LANGUAGE" => language = Some(val.to_string()),
            _ => {}
        }
    }

    lc_all
        .or(lc_messages)
        .or(lang)
        .or(language.and_then(|l| {
            l.split(':')
                .map(str::trim)
                .find(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        }))
}

/// Produce a localized [`Diagnosis`] for any `io::Error`.
pub fn diagnose_error(err: &io::Error, lang: Lang) -> Diagnosis {
    if let Some(re) = err.get_ref().and_then(|e| e.downcast_ref::<RnixError>()) {
        return match &re.kind {
            RnixErrorKind::Eval { snix_code, detail } => {
                diagnose_eval_code(snix_code, detail, &re.raw_message, lang)
            }
            RnixErrorKind::Build {
                status_code,
                builder_exit_code,
                drv_path,
                expected_hash,
                got_hash,
            } => diagnose_build_error(
                *status_code,
                *builder_exit_code,
                drv_path.as_deref(),
                expected_hash.as_deref(),
                got_hash.as_deref(),
                &re.raw_message,
                lang,
            ),
            RnixErrorKind::CombinedBuild { status_code, count } => {
                diagnose_combined_build(*status_code, *count, lang)
            }
            RnixErrorKind::StoreVerify { bits } => diagnose_store_verify(*bits, lang),
            RnixErrorKind::General => diagnose_general(err.kind(), &re.raw_message, lang),
        };
    }

    let msg = err.to_string();
    if let Some(snix_code) = extract_embedded_snix_code(&msg) {
        return diagnose_eval_code(snix_code, &EvalDetail::default(), &msg, lang);
    }
    if is_build_message(&msg) {
        let code = classify_build_exit_code(err.kind(), &msg, None);
        let (expected_hash, got_hash) = extract_hash_mismatch(&msg);
        return diagnose_build_error(
            code,
            extract_builder_exit_code(&msg),
            extract_drv_path(&msg).as_deref(),
            expected_hash.as_deref(),
            got_hash.as_deref(),
            &msg,
            lang,
        );
    }
    diagnose_general(err.kind(), &msg, lang)
}

/// Format an error and its localized diagnostic block for stderr.
///
/// Returns `(exit_code, formatted_text)`.
pub fn format_cli_error(err: &io::Error, lang: Lang, use_color: bool) -> (u8, String) {
    let diag = diagnose_error(err, lang);
    let raw_full = err.to_string();
    let raw = raw_full.trim_end();

    let (red, bold, cyan, green, dim, reset) = if use_color {
        ("\x1b[1;31m", "\x1b[1m", "\x1b[1;36m", "\x1b[1;32m", "\x1b[2m", "\x1b[0m")
    } else {
        ("", "", "", "", "", "")
    };

    let mut out = String::new();
    let already_prefixed = raw.starts_with("error:")
        || raw.starts_with("error[")
        || raw.starts_with("note:");
    if already_prefixed {
        out.push_str(raw);
    } else {
        out.push_str(&format!("{red}error:{reset} {raw}"));
    }
    out.push_str("\n\n");

    match lang {
        Lang::Ja => {
            out.push_str(&format!(
                "{bold}{cyan}エラーコード:{reset} {} {dim}(C++ Nix 準拠: {}){reset}\n",
                diag.code_label, diag.category
            ));
            out.push_str(&format!("{bold}内容:{reset} {}\n", diag.summary));
            out.push_str(&format!("{bold}{green}改善方法:{reset}\n"));
            for (idx, step) in diag.suggestions.iter().enumerate() {
                out.push_str(&format!("  {}. {}\n", idx + 1, step));
            }
        }
        Lang::En => {
            out.push_str(&format!(
                "{bold}{cyan}Error code:{reset} {} {dim}(C++ Nix compatible: {}){reset}\n",
                diag.code_label, diag.category
            ));
            out.push_str(&format!("{bold}Details:{reset} {}\n", diag.summary));
            out.push_str(&format!("{bold}{green}How to fix:{reset}\n"));
            for (idx, step) in diag.suggestions.iter().enumerate() {
                out.push_str(&format!("  {}. {}\n", idx + 1, step));
            }
        }
    }

    (diag.exit_code, out)
}

/// Print a formatted error with OS-language diagnostics to stderr and return its C++ Nix exit code.
pub fn report_error(err: &io::Error) -> ExitCode {
    let lang = detect_os_lang();
    let use_color = io::stderr().is_terminal() && env::var_os("NO_COLOR").is_none();
    let (code, text) = format_cli_error(err, lang, use_color);
    let mut stderr = io::stderr().lock();
    let _ = stderr.write_all(text.as_bytes());
    let _ = stderr.flush();
    ExitCode::from(code)
}

// === Error classification helpers ===

fn extract_eval_detail(kind: &EvalErrorKind) -> EvalDetail {
    match kind {
        EvalErrorKind::AttributeNotFound { name } => EvalDetail {
            attr_name: Some(name.clone()),
            ..Default::default()
        },
        EvalErrorKind::DuplicateAttrsKey { key } => EvalDetail {
            attr_name: Some(key.clone()),
            ..Default::default()
        },
        EvalErrorKind::TypeError { expected, actual } => EvalDetail {
            expected_type: Some((*expected).to_string()),
            actual_type: Some((*actual).to_string()),
            ..Default::default()
        },
        EvalErrorKind::Incomparable { lhs, rhs } => EvalDetail {
            expected_type: Some((*lhs).to_string()),
            actual_type: Some((*rhs).to_string()),
            ..Default::default()
        },
        EvalErrorKind::UnknownDynamicVariable(name) => EvalDetail {
            var_name: Some(name.clone()),
            ..Default::default()
        },
        EvalErrorKind::RelativePathResolution(p) => EvalDetail {
            path: Some(p.clone()),
            ..Default::default()
        },
        EvalErrorKind::NotAnAbsolutePath(p) => EvalDetail {
            path: Some(p.to_string_lossy().into_owned()),
            ..Default::default()
        },
        EvalErrorKind::ImportParseError { path, .. }
        | EvalErrorKind::ImportCompilerError { path, .. } => EvalDetail {
            path: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        },
        EvalErrorKind::IO { path, error } => EvalDetail {
            path: path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            inner_message: Some(error.to_string()),
            ..Default::default()
        },
        EvalErrorKind::UnexpectedArgumentBuiltin(arg) => EvalDetail {
            arg_name: Some(arg.to_string()),
            ..Default::default()
        },
        EvalErrorKind::UnexpectedArgumentFormals { arg, .. } => EvalDetail {
            arg_name: Some(arg.to_string()),
            ..Default::default()
        },
        EvalErrorKind::UnknownHashType(t) => EvalDetail {
            hash_type: Some(t.clone()),
            ..Default::default()
        },
        EvalErrorKind::SnixError(err) => EvalDetail {
            inner_message: Some(err.to_string()),
            ..Default::default()
        },
        EvalErrorKind::Abort(m) => EvalDetail {
            inner_message: Some(m.clone()),
            ..Default::default()
        },
        EvalErrorKind::CatchableError(cek) => EvalDetail {
            inner_message: Some(cek.to_string()),
            ..Default::default()
        },
        EvalErrorKind::NotCallable(t) | EvalErrorKind::NotSerialisableToJson(t) => EvalDetail {
            actual_type: Some((*t).to_string()),
            ..Default::default()
        },
        _ => EvalDetail::default(),
    }
}

fn is_build_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("builder for ")
        || lower.contains("build of '")
        || lower.contains("hash mismatch in fixed-output derivation")
        || lower.contains("may not be deterministic")
        || lower.contains("timed out after ")
        || lower.contains("violates disallowed")
        || lower.contains("violates allowed")
        || lower.contains("is not allowed to refer to")
        || lower.contains("is not allowed to depend on")
        || lower.contains("is too large:")
        || lower.contains("failed to produce output path")
        || lower.contains("produced no outputs")
        || lower.contains("finished without producing valid output")
        || lower.contains("realized output '")
        || lower.contains("local build input '")
        || lower.contains("no substituters")
}

fn classify_build_exit_code(
    io_kind: io::ErrorKind,
    msg: &str,
    status: Option<BuildStatus>,
) -> u8 {
    let lower = msg.to_ascii_lowercase();
    if status == Some(BuildStatus::NotDeterministic) || lower.contains("may not be deterministic") {
        return EXIT_BUILD_NOT_DETERMINISTIC;
    }
    if status == Some(BuildStatus::TimedOut)
        || io_kind == io::ErrorKind::TimedOut
        || lower.contains("timed out")
    {
        return EXIT_BUILD_TIMEOUT;
    }
    if lower.contains("hash mismatch") || lower.contains("nar hash mismatch") {
        return EXIT_BUILD_HASH_MISMATCH;
    }
    EXIT_BUILD_GENERIC
}

fn extract_builder_exit_code(msg: &str) -> Option<i32> {
    let idx = msg.find("failed with exit code ")?;
    let rest = &msg[idx + "failed with exit code ".len()..];
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse::<i32>().ok()
}

fn extract_drv_path(msg: &str) -> Option<String> {
    for token in msg.split(['\'', '"', ' ', '\n']) {
        if token.contains("/nix/store/") && token.ends_with(".drv") {
            return Some(token.to_string());
        }
    }
    None
}

fn extract_hash_mismatch(msg: &str) -> (Option<String>, Option<String>) {
    let mut expected = None;
    let mut got = None;
    for line in msg.lines() {
        let t = line.trim();
        if let Some(rest) = t
            .strip_prefix("specified:")
            .or_else(|| t.strip_prefix("wanted:"))
        {
            let h = rest.trim();
            if !h.is_empty() {
                expected = Some(h.to_string());
            }
        } else if let Some(rest) = t.strip_prefix("got:") {
            let h = rest.trim();
            if !h.is_empty() {
                got = Some(h.to_string());
            }
        }
    }
    (expected, got)
}

fn extract_embedded_snix_code(msg: &str) -> Option<&'static str> {
    const KNOWN_CODES: &[&str] = &[
        "E001", "E002", "E003", "E004", "E005", "E006", "E007", "E008", "E009", "E010", "E011",
        "E012", "E013", "E014", "E015", "E016", "E018", "E019", "E020", "E021", "E023", "E024",
        "E025", "E027", "E028", "E029", "E030", "E031", "E032", "E033", "E035", "E036", "E037",
        "E038", "E039", "E040", "E041", "E042", "E997", "E998", "E999",
    ];
    let mut rest = msg;
    while let Some(pos) = rest.find("error[") {
        let after = &rest[pos + "error[".len()..];
        if let Some(end) = after.find(']') {
            let candidate = &after[..end];
            if let Some(&code) = KNOWN_CODES.iter().find(|&&c| c == candidate) {
                return Some(code);
            }
        }
        rest = after;
    }
    None
}

// === Localized Diagnosis Builders ===

fn diagnose_build_error(
    status_code: u8,
    builder_exit_code: Option<i32>,
    drv_path: Option<&str>,
    expected_hash: Option<&str>,
    got_hash: Option<&str>,
    raw_msg: &str,
    lang: Lang,
) -> Diagnosis {
    let lower = raw_msg.to_ascii_lowercase();
    let target_label = drv_path.unwrap_or("derivation");
    match status_code {
        EXIT_BUILD_TIMEOUT => match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_BUILD_TIMEOUT,
                code_label: "101".into(),
                category: "ビルドタイムアウト / Build timeout".into(),
                summary: format!("'{target_label}' のビルドが制限時間（timeout）を超過したため中断されました。"),
                suggestions: vec![
                    "制限時間を延長するか無制限にして再試行してください（例: `--option timeout 3600` または `--option timeout 0`）。".into(),
                    "ビルド中の停滞や無限ループがないか `-L`（`--print-build-logs`）付きでログを確認してください。".into(),
                    "CPU 負荷や並列ビルド数を調整してください（例: `--max-jobs 1 --cores 4`）。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_BUILD_TIMEOUT,
                code_label: "101".into(),
                category: "Build timeout".into(),
                summary: format!("Building '{target_label}' exceeded the configured timeout and was aborted."),
                suggestions: vec![
                    "Increase or disable the timeout and retry (e.g. `--option timeout 3600` or `--option timeout 0`).".into(),
                    "Re-run with `-L` (`--print-build-logs`) to inspect whether the build stalled or entered a loop.".into(),
                    "Reduce contention if needed (e.g. `--max-jobs 1 --cores 4`).".into(),
                ],
            },
        },
        EXIT_BUILD_HASH_MISMATCH => {
            let mut suggestions_ja = Vec::new();
            let mut suggestions_en = Vec::new();
            if let (Some(exp), Some(got)) = (expected_hash, got_hash) {
                suggestions_ja.push(format!(
                    "取得した内容が正しいことを確認した上で、設定ファイルのハッシュを `{exp}` から `{got}` へ更新してください。"
                ));
                suggestions_en.push(format!(
                    "If the downloaded content is trusted, update the hash from `{exp}` to `{got}`."
                ));
            } else if let Some(got) = got_hash {
                suggestions_ja.push(format!(
                    "取得した内容が正しいことを確認した上で、`hash` / `outputHash` を `{got}` に更新してください。"
                ));
                suggestions_en.push(format!(
                    "If the downloaded content is trusted, update `hash` / `outputHash` to `{got}`."
                ));
            } else {
                suggestions_ja.push(
                    "指定された `hash` / `outputHash` / `sha256` と、実際に出力・取得されたハッシュ（`got:` 行）を比較して更新してください。".into(),
                );
                suggestions_en.push(
                    "Compare the configured `hash` / `outputHash` / `sha256` against the `got:` hash reported above and update it.".into(),
                );
            }
            suggestions_ja.push("上流アーカイブの差し替え・ダウンロード破損・プロキシ応答異常（HTML エラーページなど）でないか確認してください。".into());
            suggestions_ja.push("`pkgs/sources.json` 管理のパッケージは `/etc/nixos/update.sh packages update <名前>` を利用すると安全に更新できます。".into());
            suggestions_en.push("Verify the upstream artifact was not silently replaced, corrupted, or substituted by an HTML error page.".into());
            suggestions_en.push("For packages tracked in `pkgs/sources.json`, run `/etc/nixos/update.sh packages update <name>` to refresh hashes safely.".into());
            match lang {
                Lang::Ja => Diagnosis {
                    exit_code: EXIT_BUILD_HASH_MISMATCH,
                    code_label: "102".into(),
                    category: "ハッシュ不一致 / Hash mismatch".into(),
                    summary: "固定出力 derivation（FOD）の生成物・取得物のハッシュ値が期待値と一致しないため拒否されました。".into(),
                    suggestions: suggestions_ja,
                },
                Lang::En => Diagnosis {
                    exit_code: EXIT_BUILD_HASH_MISMATCH,
                    code_label: "102".into(),
                    category: "Hash mismatch".into(),
                    summary: "A fixed-output derivation (FOD) produced content whose cryptographic hash did not match the expected value.".into(),
                    suggestions: suggestions_en,
                },
            }
        }
        EXIT_BUILD_NOT_DETERMINISTIC => match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_BUILD_NOT_DETERMINISTIC,
                code_label: "104".into(),
                category: "非決定的なビルド / Not deterministic".into(),
                summary: format!("`--check` による '{target_label}' の再ビルド結果が、既存の出力とビット単位で一致しませんでした。"),
                suggestions: vec![
                    "ビルドスクリプトがタイムスタンプ・乱数・PID・ホスト名・ファイル列挙順などに依存していないか確認してください。".into(),
                    "`SOURCE_DATE_EPOCH` の固定や `LC_ALL=C` の指定、`sort` の併用など再現性を高める設定を追加してください。".into(),
                    "一時的な差異か確認するには `--keep-failed` と `-L` を付けて再実行し、ビルド成果物を比較してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_BUILD_NOT_DETERMINISTIC,
                code_label: "104".into(),
                category: "Not deterministic".into(),
                summary: format!("Rebuilding '{target_label}' in `--check` mode produced output that differs bit-for-bit from the existing build output."),
                suggestions: vec![
                    "Check whether the build depends on timestamps, randomness, PIDs, hostnames, or unsorted directory traversal.".into(),
                    "Pin `SOURCE_DATE_EPOCH`, set `LC_ALL=C`, and sort file lists to ensure reproducible outputs.".into(),
                    "Re-run with `--keep-failed -L` to inspect logs and compare the two outputs.".into(),
                ],
            },
        },
        _ => {
            if lower.contains("violates disallowed")
                || lower.contains("violates allowed")
                || lower.contains("is not allowed to refer to")
                || lower.contains("is not allowed to depend on")
            {
                return match lang {
                    Lang::Ja => Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label: "100".into(),
                        category: "出力制約違反 / Output check failed".into(),
                        summary: "ビルド出力が許可されていないストアパスを参照しているか、必須の参照制約に違反しました。".into(),
                        suggestions: vec![
                            "`disallowedReferences` / `disallowedRequisites` / `allowedReferences` / `allowedRequisites` の制約と出力内容を確認してください。".into(),
                            "ビルド時のみ必要な依存関係が実行時出力（バイナリやスクリプトのパス）に残っていないか調べてください。".into(),
                            "問題のある参照元を特定するには `nix-store -q --referrers` または `nix path-info` を使用してください。".into(),
                        ],
                    },
                    Lang::En => Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label: "100".into(),
                        category: "Output check failed".into(),
                        summary: "The build output violated a reference or requisite restriction (`allowed*` / `disallowed*`).".into(),
                        suggestions: vec![
                            "Review `disallowedReferences`, `disallowedRequisites`, `allowedReferences`, and `allowedRequisites` on the derivation.".into(),
                            "Ensure build-time-only dependencies are not accidentally embedded into runtime outputs.".into(),
                            "Use `nix-store -q --referrers` or `nix path-info` to trace where the forbidden reference came from.".into(),
                        ],
                    },
                };
            }
            if lower.contains("is too large:") {
                return match lang {
                    Lang::Ja => Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label: "100".into(),
                        category: "出力サイズ上限超過 / Output too large".into(),
                        summary: "ビルド出力またはクロージャのサイズが `maxSize` / `maxClosureSize` の上限を超えました。".into(),
                        suggestions: vec![
                            "不要なデバッグシンボル・ドキュメント・一時成果物を出力から除外してください。".into(),
                            "意図的なサイズ増加である場合は derivation の `maxSize` / `maxClosureSize` を見直してください。".into(),
                        ],
                    },
                    Lang::En => Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label: "100".into(),
                        category: "Output too large".into(),
                        summary: "The build output or its closure exceeded `maxSize` / `maxClosureSize`.".into(),
                        suggestions: vec![
                            "Strip unnecessary debug symbols, docs, or build artifacts from the output.".into(),
                            "If the larger size is expected, raise `maxSize` / `maxClosureSize` on the derivation.".into(),
                        ],
                    },
                };
            }
            if lower.contains("has no substituter")
                || lower.contains("no substituters")
                || lower.contains("max-jobs = 0")
                || lower.contains("local builds are disabled")
            {
                return match lang {
                    Lang::Ja => Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label: "100".into(),
                        category: "ビルド/キャッシュ取得不可 / No substituters".into(),
                        summary: "バイナリキャッシュから対象パスを取得できず、ローカルビルドも無効化または導出不能な状態です。".into(),
                        suggestions: vec![
                            "ネットワーク接続と `substituters` / `trusted-public-keys` の設定を確認してください（`nix config show`）。".into(),
                            "`--option max-jobs 0` を指定している場合は、ローカルビルドを許可して再実行してください（例: `--option max-jobs auto`）。".into(),
                            "一時的なキャッシュ未反映の場合は `--option narinfo-cache-negative-ttl 0 --option fallback true` を付けて再試行してください。".into(),
                        ],
                    },
                    Lang::En => Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label: "100".into(),
                        category: "No substituters available".into(),
                        summary: "The requested store path could not be fetched from any binary cache and could not be built locally.".into(),
                        suggestions: vec![
                            "Verify network access and your `substituters` / `trusted-public-keys` settings (`nix config show`).".into(),
                            "If `--option max-jobs 0` was set, allow local builds (e.g. `--option max-jobs auto`).".into(),
                            "Retry with `--option narinfo-cache-negative-ttl 0 --option fallback true` if cache metadata was stale.".into(),
                        ],
                    },
                };
            }
            if lower.contains("failed to produce output path")
                || lower.contains("produced no outputs")
                || lower.contains("finished without producing valid output")
            {
                return match lang {
                    Lang::Ja => Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label: "100".into(),
                        category: "ビルド出力未生成 / Missing output".into(),
                        summary: "ビルダーは終了しましたが、期待された出力パス（`$out` 等）が作成されませんでした。".into(),
                        suggestions: vec![
                            "ビルドスクリプトが `$out`（複数出力の場合は `$dev` / `$doc` 等）へファイルを書き込んでいるか確認してください。".into(),
                            "`-L`（`--print-build-logs`）を付けてビルドログ全体を確認し、途中のエラーやスキップを見つけてください。".into(),
                        ],
                    },
                    Lang::En => Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label: "100".into(),
                        category: "Missing build output".into(),
                        summary: "The builder exited without creating one or more expected output paths (such as `$out`).".into(),
                        suggestions: vec![
                            "Ensure the build script actually writes to `$out` (and any secondary outputs like `$dev` or `$doc`).".into(),
                            "Re-run with `-L` (`--print-build-logs`) to check for silent skips or install-phase errors.".into(),
                        ],
                    },
                };
            }

            match lang {
                Lang::Ja => {
                    let code_label = match builder_exit_code {
                        Some(ec) => format!("100 (ビルダー終了コード: {ec})"),
                        None => "100".into(),
                    };
                    Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label,
                        category: "ビルド失敗 / Generic build failure".into(),
                        summary: match builder_exit_code {
                            Some(ec) => format!("'{target_label}' のビルド処理が終了コード {ec} で失敗しました。"),
                            None => format!("'{target_label}' のビルド処理中にエラーが発生しました。"),
                        },
                        suggestions: vec![
                            "`-L`（`--print-build-logs`）を付けて再実行し、ビルドログの詳細を確認してください。".into(),
                            "`--keep-failed` を付けて作業ディレクトリを保持し、失敗時の環境や生成物を調査できます。".into(),
                            "一時的なメモリ不足や並列競合が疑われる場合は `--max-jobs 1 --cores 2` で再試行してください。".into(),
                        ],
                    }
                }
                Lang::En => {
                    let code_label = match builder_exit_code {
                        Some(ec) => format!("100 (builder exit code: {ec})"),
                        None => "100".into(),
                    };
                    Diagnosis {
                        exit_code: EXIT_BUILD_GENERIC,
                        code_label,
                        category: "Generic build failure".into(),
                        summary: match builder_exit_code {
                            Some(ec) => format!("The builder for '{target_label}' exited with code {ec}."),
                            None => format!("Building '{target_label}' failed."),
                        },
                        suggestions: vec![
                            "Re-run with `-L` (`--print-build-logs`) to inspect the full build log.".into(),
                            "Pass `--keep-failed` to preserve the build directory for debugging.".into(),
                            "If out-of-memory or race conditions are suspected, retry with `--max-jobs 1 --cores 2`.".into(),
                        ],
                    }
                }
            }
        }
    }
}

fn diagnose_combined_build(status_code: u8, count: usize, lang: Lang) -> Diagnosis {
    // C++ Nix encodes build failure flags on base 96 (0b1100000):
    //   100 (0b1100100) = bit 2 (4): generic build failure
    //   101 (0b1100101) = bit 0 (1) | bit 2: timeout
    //   102 (0b1100110) = bit 1 (2) | bit 2: hash mismatch
    //   104 (0b1101000) = bit 3 (8): not deterministic
    let mut reasons = Vec::new();
    if status_code & 4 != 0 && (status_code & 3) == 0 {
        reasons.push(match lang {
            Lang::Ja => "100 (ビルド失敗)",
            Lang::En => "100 (generic build failure)",
        });
    }
    if status_code & 1 != 0 {
        reasons.push(match lang {
            Lang::Ja => "101 (タイムアウト)",
            Lang::En => "101 (timeout)",
        });
    }
    if status_code & 2 != 0 {
        reasons.push(match lang {
            Lang::Ja => "102 (ハッシュ不一致)",
            Lang::En => "102 (hash mismatch)",
        });
    }
    if status_code & 8 != 0 {
        reasons.push(match lang {
            Lang::Ja => "104 (非決定的ビルド)",
            Lang::En => "104 (not deterministic)",
        });
    }
    if reasons.is_empty() {
        reasons.push(match lang {
            Lang::Ja => "100 (ビルド失敗)",
            Lang::En => "100 (generic build failure)",
        });
    }
    let joined = reasons.join(" | ");
    match lang {
        Lang::Ja => Diagnosis {
            exit_code: status_code,
            code_label: format!("{status_code}"),
            category: "複数ビルド失敗 (ビット論理和) / Combined build failure".into(),
            summary: format!("`--keep-going` 実行中に {count} 件のビルドが失敗しました。該当種別: {joined}。"),
            suggestions: vec![
                "上の各エラー出力に表示されたエラーコードと改善方法を順に確認してください。".into(),
                "原因を絞り込むには `--keep-going` を外して 1 件ずつ `-L` 付きで再実行してください。".into(),
            ],
        },
        Lang::En => Diagnosis {
            exit_code: status_code,
            code_label: format!("{status_code}"),
            category: "Combined build failure (bitwise OR)".into(),
            summary: format!("{count} build(s) failed under `--keep-going`. Triggered categories: {joined}."),
            suggestions: vec![
                "Review each individual error and remediation block printed above.".into(),
                "Drop `--keep-going` and re-run with `-L` to focus on the first failure.".into(),
            ],
        },
    }
}

fn diagnose_store_verify(bits: u8, lang: Lang) -> Diagnosis {
    let mut reasons = Vec::new();
    if bits & VERIFY_CORRUPTED != 0 {
        reasons.push(match lang {
            Lang::Ja => "1 (破損または消失)",
            Lang::En => "1 (corrupted or missing)",
        });
    }
    if bits & VERIFY_UNTRUSTED != 0 {
        reasons.push(match lang {
            Lang::Ja => "2 (署名未検証/信頼外)",
            Lang::En => "2 (untrusted)",
        });
    }
    if bits & VERIFY_OTHER != 0 {
        reasons.push(match lang {
            Lang::Ja => "4 (その他の検証エラー)",
            Lang::En => "4 (other verification error)",
        });
    }
    let joined = reasons.join(" + ");
    match lang {
        Lang::Ja => Diagnosis {
            exit_code: bits,
            code_label: format!("{bits}"),
            category: "ストア検証エラー / Store verify failed".into(),
            summary: format!("Nix ストアの整合性検証で問題が見つかりました: {joined}。"),
            suggestions: vec![
                "破損・消失したパスを修復するには `sudo nix-store --verify --check-contents --repair` を実行してください。".into(),
                "未信頼パスが出る場合は `trusted-public-keys` の設定を確認してください。".into(),
                "ストレージの I/O エラーが続く場合はディスクの空き容量や SMART 状態を確認してください。".into(),
            ],
        },
        Lang::En => Diagnosis {
            exit_code: bits,
            code_label: format!("{bits}"),
            category: "Store verification failed".into(),
            summary: format!("Nix store integrity verification reported issue(s): {joined}."),
            suggestions: vec![
                "Run `sudo nix-store --verify --check-contents --repair` to repair corrupted or missing paths.".into(),
                "If paths are reported untrusted, verify your `trusted-public-keys` configuration.".into(),
                "If I/O errors persist, inspect disk space and filesystem/SMART health.".into(),
            ],
        },
    }
}

fn diagnose_eval_code(
    snix_code: &'static str,
    detail: &EvalDetail,
    raw_msg: &str,
    lang: Lang,
) -> Diagnosis {
    // Delegate wrapped runtime/store/network/hash errors (`E997`) to the general classifier
    // so users get targeted remediation instead of a generic wrapper explanation.
    if snix_code == "E997" {
        let probe = detail.inner_message.as_deref().unwrap_or(raw_msg);
        if is_build_message(probe) {
            let bcode = classify_build_exit_code(io::ErrorKind::Other, probe, None);
            let (exp, got) = extract_hash_mismatch(probe);
            let mut d = diagnose_build_error(
                bcode,
                extract_builder_exit_code(probe),
                extract_drv_path(probe).as_deref(),
                exp.as_deref(),
                got.as_deref(),
                probe,
                lang,
            );
            d.code_label = format!("{} [{snix_code}]", d.exit_code);
            return d;
        }
        let mut d = diagnose_general(io::ErrorKind::Other, probe, lang);
        d.code_label = format!("1 [{snix_code}]");
        return d;
    }

    let code_label = format!("1 [{snix_code}]");
    let (category, summary, suggestions): (&str, String, Vec<String>) = match (snix_code, lang) {
        ("E001", Lang::Ja) => (
            "評価エラー (throw)",
            "Nix 式が `throw` を呼び出して評価を中断しました。".into(),
            vec![
                "上のエラーメッセージ（例: 非対応アーキテクチャ、未設定オプション、Flake チェック失敗理由など）を確認してください。".into(),
                "呼び出し経路を詳しく見るには `--show-trace` を付けて再実行してください。".into(),
            ],
        ),
        ("E001", Lang::En) => (
            "Evaluation error (throw)",
            "A Nix expression explicitly threw an error and halted evaluation.".into(),
            vec![
                "Read the thrown message above for the specific reason (unsupported system, invalid option, failed assertion, etc.).".into(),
                "Re-run with `--show-trace` to see the full evaluation call stack.".into(),
            ],
        ),
        ("E002", Lang::Ja) => (
            "評価中断 (abort)",
            "Nix 式が回復不能な `abort` を呼び出して評価を強制終了しました（`tryEval` でも捕捉できません）。".into(),
            vec![
                "`abort` に渡されたメッセージと、その直前の設定値・条件を確認してください。".into(),
                "`--show-trace` を付けてどのモジュールや関数が `abort` に到達したか確認してください。".into(),
            ],
        ),
        ("E002", Lang::En) => (
            "Evaluation aborted (abort)",
            "A Nix expression called `abort`, which cannot be caught by `builtins.tryEval`.".into(),
            vec![
                "Inspect the abort message above and verify the inputs leading to that branch.".into(),
                "Re-run with `--show-trace` to identify the exact caller.".into(),
            ],
        ),
        ("E003", Lang::Ja) => (
            "アサーション失敗",
            "`assert <条件>;` が偽（`false`）と評価されたため停止しました。".into(),
            vec![
                "該当箇所の `assert` 条件式と、参照している入力値（`system`・フラグ・オプション等）を確認してください。".into(),
                "呼び出し元を特定するには `--show-trace` を付けて再実行してください。".into(),
            ],
        ),
        ("E003", Lang::En) => (
            "Assertion failed",
            "An `assert <condition>;` expression evaluated to `false`.".into(),
            vec![
                "Check the failing assertion condition and the values passed into it (e.g. `system`, flags, options).".into(),
                "Re-run with `--show-trace` to locate the caller.".into(),
            ],
        ),
        ("E004", Lang::Ja) => (
            "無効な属性名",
            "属性セットのキー名に文字列以外の型（数値や null 等）が指定されました。".into(),
            vec![
                "動的キー（`${...}`）が文字列または文字列へ変換可能な値になるように修正してください（例: `toString x`）。".into(),
            ],
        ),
        ("E004", Lang::En) => (
            "Invalid attribute name",
            "An attribute set key evaluated to a non-string type.".into(),
            vec![
                "Convert the dynamic key expression (`${...}`) to a string (e.g. `toString x`).".into(),
            ],
        ),
        ("E005", Lang::Ja) => {
            let what = detail
                .attr_name
                .as_deref()
                .map(|a| format!("属性 '{a}' "))
                .unwrap_or_else(|| "指定した属性".into());
            (
                "属性未検出",
                format!("対象の属性セットに{what}が存在しません。"),
                vec![
                    "属性名のスペルミスや大文字・小文字の違いを確認してください。".into(),
                    "Flake やパッケージ出力の一覧を確認するには `nix flake show` または `nix eval --apply builtins.attrNames <対象>` を実行してください。".into(),
                    "省略可能な属性を参照する場合は `set.attr or default` のようにフォールバック値を指定してください。".into(),
                ],
            )
        }
        ("E005", Lang::En) => {
            let what = detail
                .attr_name
                .as_deref()
                .map(|a| format!("attribute '{a}'"))
                .unwrap_or_else(|| "the requested attribute".into());
            (
                "Attribute not found",
                format!("Could not find {what} in the attribute set."),
                vec![
                    "Check for typos or capitalization mismatches in the attribute name.".into(),
                    "Inspect available attributes with `nix flake show` or `nix eval --apply builtins.attrNames <target>`.".into(),
                    "Use `set.attr or default` when accessing optional attributes.".into(),
                ],
            )
        }
        ("E006", Lang::Ja) => {
            let summary = match (&detail.expected_type, &detail.actual_type) {
                (Some(exp), Some(act)) => {
                    format!("期待された型は '{exp}' ですが、実際には '{act}' が渡されました。")
                }
                _ => "演算子または関数の引数として期待されない型の値が渡されました。".into(),
            };
            (
                "型エラー",
                summary,
                vec![
                    "該当箇所の値の型を確認してください（例: `nix eval --expr 'builtins.typeOf <式>'`）。".into(),
                    "必要に応じて `toString`・`builtins.fromJSON`・リスト/属性セット変換などで期待される型へ合わせてください。".into(),
                ],
            )
        }
        ("E006", Lang::En) => {
            let summary = match (&detail.expected_type, &detail.actual_type) {
                (Some(exp), Some(act)) => {
                    format!("Expected a value of type '{exp}', but found '{act}'.")
                }
                _ => "A value had a different type than required by the operator or function.".into(),
            };
            (
                "Type error",
                summary,
                vec![
                    "Check the actual type using `nix eval --expr 'builtins.typeOf <expr>'`.".into(),
                    "Convert the value to the expected type (e.g. `toString`, attribute set, or list).".into(),
                ],
            )
        }
        ("E007", Lang::Ja) => (
            "比較不能な型",
            "互換性のない型同士（例: 文字列と数値、属性セット同士など）を比較しようとしました。".into(),
            vec![
                "比較演算子（`<`, `<=`, `>`, `>=`）の両辺を同じ比較可能な型（数値同士・文字列同士・リスト同士）に揃えてください。".into(),
            ],
        ),
        ("E007", Lang::En) => (
            "Incomparable types",
            "Attempted to compare two values whose types cannot be ordered together.".into(),
            vec![
                "Ensure both sides of `<`, `<=`, `>`, `>=` have the same comparable type (numbers, strings, or lists).".into(),
            ],
        ),
        ("E008", Lang::Ja) => (
            "Nix パス解決エラー",
            "山括弧パス（例: `<nixpkgs>`）を解決できませんでした。".into(),
            vec![
                "`-I nixpkgs=<パス>` を指定するか、環境変数 `NIX_PATH` に該当エントリを設定してください。".into(),
                "Flake を利用している場合は `<nixpkgs>` の代わりに Flake の `inputs.nixpkgs` を参照してください。".into(),
            ],
        ),
        ("E008", Lang::En) => (
            "Nix path resolution error",
            "Could not resolve an angle-bracket search path (such as `<nixpkgs>`).".into(),
            vec![
                "Pass `-I nixpkgs=<path>` or configure `NIX_PATH`.".into(),
                "When using Flakes, prefer `inputs.nixpkgs` instead of `<nixpkgs>`.".into(),
            ],
        ),
        ("E009", Lang::Ja) => (
            "動的キー禁止スコープ",
            "このスコープ（`rec` なしや一部の構文位置）では動的キー（`${...} = ...`）は許可されていません。".into(),
            vec![
                "固定の識別子・文字列リテラルキーを使うか、`builtins.listToAttrs` を使って属性セットを動的に生成してください。".into(),
            ],
        ),
        ("E009", Lang::En) => (
            "Dynamic key not allowed",
            "Dynamic attribute keys (`${...} = ...`) are not allowed in this scope.".into(),
            vec![
                "Use a static key name or build the attribute set with `builtins.listToAttrs`.".into(),
            ],
        ),
        ("E010", Lang::Ja) => (
            "未定義の変数",
            "指定された変数が現在のスコープで定義されていません。".into(),
            vec![
                "変数名のスペルミスがないか、また `let ... in` や関数引数（`{ pkgs, ... }:`）で宣言されているか確認してください。".into(),
                "`pkgs` などの属性セット参照を忘れていないか（例: `hello` → `pkgs.hello`）確認してください。".into(),
            ],
        ),
        ("E010", Lang::En) => (
            "Undefined variable",
            "The referenced variable is not defined in the current lexical scope.".into(),
            vec![
                "Check for typos and confirm the variable is bound in `let ... in` or the function parameters (e.g. `{ pkgs, ... }:`).".into(),
                "If it belongs to an attribute set, qualify it (e.g. `pkgs.hello` instead of `hello`).".into(),
            ],
        ),
        ("E011", Lang::Ja) => {
            let v = detail
                .var_name
                .as_deref()
                .map(|n| format!("変数 '{n}' "))
                .unwrap_or_else(|| "変数".into());
            (
                "未定義の変数 (with スコープ)",
                format!("`with` 式を含むスコープ内で{v}が見つかりませんでした。"),
                vec![
                    "`with` に渡している属性セットにそのキーが含まれているか確認してください。".into(),
                    "スペルミスを修正するか、属性セットから明示的に参照してください（例: `pkgs.foo`）。".into(),
                ],
            )
        }
        ("E011", Lang::En) => {
            let v = detail
                .var_name
                .as_deref()
                .map(|n| format!("variable '{n}'"))
                .unwrap_or_else(|| "the variable".into());
            (
                "Undefined variable (in `with` scope)",
                format!("Could not find {v} even after checking `with`-imported attribute sets."),
                vec![
                    "Verify the attribute exists in the set(s) passed to `with`.".into(),
                    "Fix any typo or reference the attribute explicitly (e.g. `pkgs.foo`).".into(),
                ],
            )
        }
        ("E012", Lang::Ja) => (
            "変数の重複定義",
            "同じスコープ階層で同じ変数名が複数回定義されています。".into(),
            vec![
                "重複している `let` 束縛または `inherit` を 1 つに整理するか、別名に変更してください。".into(),
            ],
        ),
        ("E012", Lang::En) => (
            "Variable already defined",
            "The same variable name is bound more than once in the same scope.".into(),
            vec![
                "Remove the duplicate `let` binding / `inherit` or rename one of them.".into(),
            ],
        ),
        ("E013", Lang::Ja) => (
            "呼び出し不可な値",
            "関数ではない値（例: 属性セット・文字列・数値・null）を関数のように呼び出しました。".into(),
            vec![
                "直前の式にセミコロン `;` や括弧 `()` の抜けがないか確認してください（例: リスト要素の区切り誤り `[ a b ]` など）。".into(),
                "呼び出そうとした式が本当に `x: ...` 形式の関数または組み込み関数であるか確認してください。".into(),
            ],
        ),
        ("E013", Lang::En) => (
            "Value is not callable",
            "Attempted to call a value that is not a function or builtin.".into(),
            vec![
                "Check for missing parentheses or semicolons causing an accidental function application.".into(),
                "Verify the callee is actually a lambda (`x: ...`) or builtin function.".into(),
            ],
        ),
        ("E014", Lang::Ja) => (
            "無限再帰",
            "遅延評価の値が自分自身を直接または間接的に参照し、無限再帰に陥りました。".into(),
            vec![
                "`rec { ... }` 内で同名属性を自己参照していないか確認してください（例: `x = x;`）。".into(),
                "NixOS モジュールの `config` 自己参照が `imports` や `mkIf` 条件に混入していないか `--show-trace` で確認してください。".into(),
                "参照を `let` 変数または別名の属性に分けて循環を解消してください。".into(),
            ],
        ),
        ("E014", Lang::En) => (
            "Infinite recursion",
            "Evaluation entered a cycle where a value directly or indirectly depends on itself.".into(),
            vec![
                "Check for self-referential bindings inside `rec { ... }` (e.g. `x = x;`).".into(),
                "In NixOS modules, run with `--show-trace` to verify `config` is not read inside `imports` or `mkIf` conditions.".into(),
                "Break the cycle using a separate `let` binding or distinct attribute name.".into(),
            ],
        ),
        ("E015", Lang::Ja) => (
            "構文エラー (Parse error)",
            "Nix コードの構文が不正なため解析できませんでした。".into(),
            vec![
                "エラー箇所周辺のセミコロン `;` の付け忘れ・括弧 `{}` / `[]` / `()` の閉じ忘れ・引用符を確認してください。".into(),
                "直前の行が原因で次の行にエラーが表示される場合があるため、1〜2 行上も確認してください。".into(),
            ],
        ),
        ("E015", Lang::En) => (
            "Syntax error (parse error)",
            "The Nix expression contains invalid syntax and could not be parsed.".into(),
            vec![
                "Check for missing semicolons `;`, unmatched braces/brackets/parentheses, or unclosed strings near the highlighted span.".into(),
                "Look one or two lines above the error marker as well, since syntax errors often surface on the following token.".into(),
            ],
        ),
        ("E016", Lang::Ja) => (
            "属性キー重複",
            "同じ属性セット内で同一のキーが複数回定義されています。".into(),
            vec![
                "重複したキーを 1 つにまとめるか、`//` 演算子または NixOS モジュール統合（`lib.mkMerge` 等）を使用してください。".into(),
            ],
        ),
        ("E016", Lang::En) => (
            "Duplicate attribute key",
            "The same key is defined more than once in the same attribute set.".into(),
            vec![
                "Merge or remove the duplicate definition, or use `//` / `lib.mkMerge`.".into(),
            ],
        ),
        ("E018", Lang::Ja) => (
            "文字列変換不可",
            "この型の値は文字列（またはパス文字列）へ変換できません。".into(),
            vec![
                "属性セットを `${...}` へ埋め込むには `outPath` または `__toString` が必要です。".into(),
                "数値・真偽値・リストなどを表示したい場合は `toString` や `builtins.toJSON` を明示的に使ってください。".into(),
            ],
        ),
        ("E018", Lang::En) => (
            "Cannot coerce to string",
            "This value cannot be coerced into a string in the current context.".into(),
            vec![
                "Attribute sets interpolated with `${...}` need `outPath` or `__toString`.".into(),
                "Convert primitives or collections explicitly using `toString` or `builtins.toJSON`.".into(),
            ],
        ),
        ("E019", Lang::Ja) => (
            "リスト添字範囲外",
            "リストの長さ以上のインデックス、または負のインデックスへアクセスしました。".into(),
            vec![
                "`builtins.elemAt` の前に `builtins.length list > idx` で範囲チェックを追加してください。".into(),
            ],
        ),
        ("E019", Lang::En) => (
            "List index out of bounds",
            "Attempted to access an element outside the valid range of the list.".into(),
            vec![
                "Guard `builtins.elemAt` calls by checking `builtins.length list > idx` first.".into(),
            ],
        ),
        ("E020", Lang::Ja) => (
            "絶対パス必須",
            "絶対パス（`/` から始まるパス）が必要な箇所に相対パス文字列が渡されました。".into(),
            vec![
                "`/` から始まる絶対パス文字列を指定するか、パスリテラル（例: `./file`）を使用してください。".into(),
            ],
        ),
        ("E020", Lang::En) => (
            "Expected absolute path",
            "A relative path string was supplied where an absolute path (starting with `/`) is required.".into(),
            vec![
                "Provide a string beginning with `/` or use a Nix path literal (e.g. `./file`).".into(),
            ],
        ),
        ("E021", Lang::Ja) => (
            "整数解析エラー",
            "文字列を整数として解析できませんでした。".into(),
            vec![
                "余分な空白・文字・小数点が混入していないか確認してください。".into(),
            ],
        ),
        ("E021", Lang::En) => (
            "Invalid integer",
            "Could not parse the string as an integer.".into(),
            vec![
                "Remove any stray whitespace, non-digit characters, or decimal points.".into(),
            ],
        ),
        ("E023", Lang::Ja) => (
            "空リストに対する tail",
            "空のリスト `[]` に対して `builtins.tail` を呼び出しました。".into(),
            vec![
                "`builtins.tail` を呼ぶ前に `list != []`（または `builtins.length list > 0`）を判定してください。".into(),
            ],
        ),
        ("E023", Lang::En) => (
            "tail on empty list",
            "`builtins.tail` was called on an empty list `[]`.".into(),
            vec![
                "Guard the call with `if list == [] then ... else builtins.tail list`.".into(),
            ],
        ),
        ("E024" | "E025", Lang::Ja) => (
            "属性セットのマージ不可",
            "`inherit` された値、またはリテラル属性セット以外の値に対してネスト属性をマージしようとしました。".into(),
            vec![
                "重複する属性定義を 1 つの属性セット `{ ... }` にまとめるか、`//` 演算子で明示的にマージしてください。".into(),
            ],
        ),
        ("E024" | "E025", Lang::En) => (
            "Cannot merge attribute set",
            "Nested attributes cannot be merged into an inherited entry or non-literal attribute set.".into(),
            vec![
                "Combine the definitions into a single attribute set literal `{ ... }` or use `//` explicitly.".into(),
            ],
        ),
        ("E027", Lang::Ja) => (
            "インポート先構文エラー",
            "インポートした `.nix` ファイル内に構文エラーがあります。".into(),
            vec![
                "表示されたインポート先ファイルと行番号のセミコロン `;`・括弧・引用符を修正してください。".into(),
            ],
        ),
        ("E027", Lang::En) => (
            "Parse error in imported file",
            "An imported `.nix` file contains syntax errors.".into(),
            vec![
                "Fix the syntax error (semicolons, brackets, quotes) at the file and line shown above.".into(),
            ],
        ),
        ("E028", Lang::Ja) => (
            "インポート先コンパイルエラー",
            "インポートした `.nix` ファイルのコンパイルに失敗しました。".into(),
            vec![
                "あわせて出力されたインポート先ファイル内のエラー内容（未定義変数・重複定義など）を修正してください。".into(),
            ],
        ),
        ("E028", Lang::En) => (
            "Compiler error in imported file",
            "An imported `.nix` file failed to compile.".into(),
            vec![
                "Fix each diagnostic listed below for the imported file (undefined variable, duplicate binding, etc.).".into(),
            ],
        ),
        ("E029", Lang::Ja) => {
            let inner = detail.inner_message.as_deref().unwrap_or(raw_msg);
            let mut d = diagnose_general(io::ErrorKind::Other, inner, lang);
            d.code_label = code_label;
            return d;
        }
        ("E029", Lang::En) => {
            let inner = detail.inner_message.as_deref().unwrap_or(raw_msg);
            let mut d = diagnose_general(io::ErrorKind::Other, inner, lang);
            d.code_label = code_label;
            return d;
        }
        ("E030", Lang::Ja) => (
            "JSON 変換エラー",
            "JSON 文字列の解析、または Nix 値から JSON への変換に失敗しました。".into(),
            vec![
                "入力 JSON の構文（末尾カンマ・引用符など）が正しいか `jq . <file>` 等で確認してください。".into(),
                "関数など JSON 化できない値が混入していないか確認してください。".into(),
            ],
        ),
        ("E030", Lang::En) => (
            "JSON conversion error",
            "Failed to parse JSON or serialize a Nix value as JSON.".into(),
            vec![
                "Validate the JSON syntax (trailing commas, quotes) with a tool such as `jq . <file>`.".into(),
                "Ensure non-serializable values like functions are excluded before calling `builtins.toJSON`.".into(),
            ],
        ),
        ("E031" | "E040", Lang::Ja) => {
            let arg = detail
                .arg_name
                .as_deref()
                .map(|a| format!("'{a}'"))
                .unwrap_or_else(|| "指定した引数".into());
            (
                "未定義の関数引数",
                format!("関数または組み込み関数が受け付けない引数 {arg} が渡されました。"),
                vec![
                    "引数名のスペルミスを確認してください。".into(),
                    "呼び出し先の関数定義（受け入れ可能な引数一覧）を確認し、不要な引数を削除してください。".into(),
                ],
            )
        }
        ("E031" | "E040", Lang::En) => {
            let arg = detail
                .arg_name
                .as_deref()
                .map(|a| format!("'{a}'"))
                .unwrap_or_else(|| "an unexpected argument".into());
            (
                "Unexpected argument",
                format!("The function or builtin does not accept argument {arg}."),
                vec![
                    "Check for typos in the argument name.".into(),
                    "Compare with the accepted parameters shown in the error span and remove unsupported arguments.".into(),
                ],
            )
        }
        ("E032", Lang::Ja) => (
            "パス解決エラー",
            "相対パスまたはホーム相対パス（`./...` / `~/...`）を解決できませんでした。".into(),
            vec![
                "対象ファイル・ディレクトリが存在するか、作業ディレクトリが正しいか確認してください。".into(),
                "Flake 内の新規ファイルは Git 未追跡だと見えません。`git add -N <パス>` を実行してください。".into(),
            ],
        ),
        ("E032", Lang::En) => (
            "Path resolution error",
            "Could not resolve a relative or home-relative path literal.".into(),
            vec![
                "Verify the target file exists and your working directory is correct.".into(),
                "New files inside a Git-backed Flake must be tracked (`git add -N <path>`).".into(),
            ],
        ),
        ("E033", Lang::Ja) => (
            "ゼロ除算",
            "0 で除算しようとしました。".into(),
            vec![
                "除数が 0 にならないよう事前に `if denom == 0 then ... else num / denom` でガードしてください。".into(),
            ],
        ),
        ("E033", Lang::En) => (
            "Division by zero",
            "Attempted to divide a number by zero.".into(),
            vec![
                "Guard the division with `if denom == 0 then ... else num / denom`.".into(),
            ],
        ),
        ("E035", Lang::Ja) => (
            "TOML 変換エラー",
            "TOML ファイルまたは文字列の解析に失敗しました。".into(),
            vec![
                "TOML 構文（`=`・引用符・テーブル見出し `[...]`）に誤りがないか確認してください。".into(),
            ],
        ),
        ("E035", Lang::En) => (
            "TOML conversion error",
            "Failed to parse TOML data into a Nix value.".into(),
            vec![
                "Check the TOML syntax (assignments, quotes, table headers `[...]`).".into(),
            ],
        ),
        ("E036", Lang::Ja) => (
            "JSON 非対応の値",
            "関数（lambda）など JSON で表現できない型の値を `toJSON` しようとしました。".into(),
            vec![
                "`toJSON` に渡す前に、関数や非対応の属性を `builtins.removeAttrs` 等で除外してください。".into(),
            ],
        ),
        ("E036", Lang::En) => (
            "Not serializable to JSON",
            "Attempted to serialize a value type (such as a function) that cannot be represented in JSON.".into(),
            vec![
                "Filter out functions or unsupported attributes (e.g. with `builtins.removeAttrs`) before calling `toJSON`.".into(),
            ],
        ),
        ("E037", Lang::Ja) => (
            "不要な文字列コンテキスト",
            "ストアパス依存（コンテキスト）を持つ文字列が許可されていない場所で使用されました。".into(),
            vec![
                "単純な文字列値として使いたい場合のみ、`builtins.unsafeDiscardStringContext` の使用を検討してください。".into(),
            ],
        ),
        ("E037", Lang::En) => (
            "Unexpected string context",
            "A string carrying store-path context was used where context is forbidden.".into(),
            vec![
                "If you genuinely only need the plain string without a store dependency, wrap it in `builtins.unsafeDiscardStringContext`.".into(),
            ],
        ),
        ("E038", Lang::Ja) => (
            "不正な UTF-8 文字列",
            "UTF-8 として解釈できないバイト列が文字列処理に渡されました。".into(),
            vec![
                "入力ファイルの文字コードが UTF-8 であるか確認してください。".into(),
            ],
        ),
        ("E038", Lang::En) => (
            "Invalid UTF-8",
            "Encountered bytes that are not valid UTF-8 in a string operation.".into(),
            vec![
                "Verify the input file is encoded as UTF-8.".into(),
            ],
        ),
        ("E039", Lang::Ja) => {
            let ht = detail.hash_type.as_deref().unwrap_or("unknown");
            (
                "未知のハッシュアルゴリズム",
                format!("ハッシュ種別 '{ht}' はサポートされていません。"),
                vec![
                    "`md5`・`sha1`・`sha256`・`sha512` のいずれかを指定してください（推奨: `sha256`）。".into(),
                ],
            )
        }
        ("E039", Lang::En) => {
            let ht = detail.hash_type.as_deref().unwrap_or("unknown");
            (
                "Unknown hash algorithm",
                format!("Hash type '{ht}' is not supported."),
                vec![
                    "Use one of `md5`, `sha1`, `sha256`, or `sha512` (recommended: `sha256`).".into(),
                ],
            )
        }
        ("E041", Lang::Ja) => (
            "無効なハッシュ値",
            "指定されたハッシュ文字列の形式（SRI / base32 / base16）または長さが不正です。".into(),
            vec![
                "SRI 形式（例: `sha256-...`）または正しい長さの hex / nixbase32 を指定してください。".into(),
                "ハッシュ形式を変換・検証するには `nix hash convert` を使用できます。".into(),
            ],
        ),
        ("E041", Lang::En) => (
            "Invalid hash format",
            "The hash string has an invalid encoding or length (SRI / base32 / base16).".into(),
            vec![
                "Provide a valid SRI hash (e.g. `sha256-...`) or properly sized hex/nixbase32 digest.".into(),
                "Use `nix hash convert` to normalize or validate hash formats.".into(),
            ],
        ),
        ("E042", Lang::Ja) => (
            "無効な正規表現",
            "`builtins.match` / `builtins.split` に渡された正規表現が不正です。".into(),
            vec![
                "括弧 `()` の対応やエスケープ `\\` を確認し、POSIX 拡張正規表現（ERE）形式で記述してください。".into(),
            ],
        ),
        ("E042", Lang::En) => (
            "Invalid regular expression",
            "A regular expression passed to `builtins.match` / `builtins.split` failed to compile.".into(),
            vec![
                "Check balanced parentheses and escaping, and use valid POSIX Extended Regular Expression syntax.".into(),
            ],
        ),
        ("E998", Lang::Ja) => (
            "RNIX 内部エラー",
            "RNIX（Snix 評価器）内部で想定外の状態が発生しました。".into(),
            vec![
                "最小の再現コマンド・式・`--show-trace` 出力を控えて不具合報告してください。".into(),
                "回避策が必要な場合は `--no-eval-cache` を付けて再実行してください。".into(),
            ],
        ),
        ("E998", Lang::En) => (
            "RNIX internal bug",
            "An unexpected internal invariant failed inside RNIX (Snix evaluator).".into(),
            vec![
                "Please report this issue with a minimal reproducer and `--show-trace` output.".into(),
                "Try re-running with `--no-eval-cache` as a temporary workaround.".into(),
            ],
        ),
        ("E999", Lang::Ja) => (
            "未実装機能",
            "この操作が要求する機能は現在の RNIX ではまだ実装されていません。".into(),
            vec![
                "`nix --help` で対応コマンド・オプションを確認してください。".into(),
                "必要に応じて代替のサブコマンドや最新の RNIX バージョンを利用してください。".into(),
            ],
        ),
        ("E999", Lang::En) => (
            "Unimplemented feature",
            "This feature is not yet implemented in the current version of RNIX.".into(),
            vec![
                "Check `nix --help` for currently supported subcommands and flags.".into(),
                "Update RNIX or use an alternative supported workflow.".into(),
            ],
        ),
        (_, Lang::Ja) => (
            "評価エラー",
            "Nix 式の評価中にエラーが発生しました。".into(),
            vec![
                "上のエラーメッセージと該当行を確認してください。".into(),
                "詳細を追うには `--show-trace` を付けて再実行してください。".into(),
            ],
        ),
        (_, Lang::En) => (
            "Evaluation error",
            "An error occurred while evaluating a Nix expression.".into(),
            vec![
                "Review the diagnostic message and source location above.".into(),
                "Re-run with `--show-trace` for a full evaluation trace.".into(),
            ],
        ),
    };

    Diagnosis {
        exit_code: EXIT_GENERAL,
        code_label,
        category: category.to_string(),
        summary,
        suggestions,
    }
}

fn diagnose_general(io_kind: io::ErrorKind, raw_msg: &str, lang: Lang) -> Diagnosis {
    let lower = raw_msg.to_ascii_lowercase();

    // Daemon connectivity / protocol
    if lower.contains("failed to connect to nix-daemon socket")
        || lower.contains("daemon-socket")
    {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "nix-daemon 接続エラー / Daemon connection failed".into(),
                summary: "`nix-daemon` の Unix ソケットへ接続できませんでした。".into(),
                suggestions: vec![
                    "`systemctl status nix-daemon.socket nix-daemon.service` でデーモン状態を確認してください。".into(),
                    "停止している場合は `sudo systemctl start nix-daemon.socket` を実行してください。".into(),
                    "シングルユーザー検証でローカルストアを直接使う場合は `--store local?root=<ディレクトリ>` を指定してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Daemon connection failed".into(),
                summary: "Could not connect to the `nix-daemon` Unix domain socket.".into(),
                suggestions: vec![
                    "Check service status with `systemctl status nix-daemon.socket nix-daemon.service`.".into(),
                    "Start it if stopped: `sudo systemctl start nix-daemon.socket`.".into(),
                    "For isolated local testing without the daemon, pass `--store local?root=<dir>`.".into(),
                ],
            },
        };
    }

    if lower.contains("nix-daemon handshake")
        || lower.contains("unexpected end-of-file")
        || lower.contains("unexpected eof")
        || lower.contains("unknown nix-daemon stderr tag")
    {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "デーモン通信エラー / Daemon protocol error".into(),
                summary: "`nix-daemon` との通信が途中で切断されたか、応答形式が不正でした。".into(),
                suggestions: vec![
                    "`journalctl -u nix-daemon -n 50` でデーモン側ログやメモリ不足（OOM）を確認してください。".into(),
                    "システム切替直後は `sudo systemctl restart nix-daemon` でクライアントとデーモンの版を揃えてください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Daemon protocol error".into(),
                summary: "Communication with `nix-daemon` was interrupted or returned an unexpected protocol frame.".into(),
                suggestions: vec![
                    "Inspect `journalctl -u nix-daemon -n 50` for crashes or out-of-memory kills.".into(),
                    "After upgrading RNIX, run `sudo systemctl restart nix-daemon` so client and daemon versions match.".into(),
                ],
            },
        };
    }

    // Disk full
    if lower.contains("no space left on device") || lower.contains("enospc") {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "ディスク容量不足 / No space left".into(),
                summary: "書き込み先のストレージ容量が不足しているため処理を続行できませんでした。".into(),
                suggestions: vec![
                    "`df -h /nix/store /tmp` で空き容量を確認してください。".into(),
                    "`nix store gc` または `sudo nix-collect-garbage -d` で不要な古い世代とキャッシュを削除してください。".into(),
                    "一時領域を空きのあるドライブへ向ける場合は `TMPDIR=<パス>` を指定してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "No space left on device".into(),
                summary: "The target filesystem ran out of free disk space.".into(),
                suggestions: vec![
                    "Check free space with `df -h /nix/store /tmp`.".into(),
                    "Reclaim space with `nix store gc` or `sudo nix-collect-garbage -d`.".into(),
                    "Set `TMPDIR=<dir>` to point temporary build files to a larger filesystem if needed.".into(),
                ],
            },
        };
    }

    // Permission denied / read-only store
    if io_kind == io::ErrorKind::PermissionDenied
        || lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("read-only file system")
        || lower.contains("erofs")
    {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "権限エラー / Permission denied".into(),
                summary: "ファイル・ディレクトリまたは `/nix/store` へのアクセス権限が不足しているか、読み取り専用です。".into(),
                suggestions: vec![
                    "対象パスと親ディレクトリの権限・所有者（`ls -ld <パス>`）を確認してください。".into(),
                    "システム操作の場合は `sudo` または稼働中の `nix-daemon` 経由で実行してください。".into(),
                    "別ユーザーに書き込みさせたい場合は `nix.settings.trusted-users` を確認してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Permission denied".into(),
                summary: "Insufficient permissions or a read-only filesystem prevented the requested operation.".into(),
                suggestions: vec![
                    "Check ownership and permissions of the target path (`ls -ld <path>`).".into(),
                    "Use `sudo` or run through the active `nix-daemon` for system-level store operations.".into(),
                    "Verify `nix.settings.trusted-users` if an unprivileged user needs elevated store access.".into(),
                ],
            },
        };
    }

    // Network / HTTP / DNS / TLS
    if lower.contains("dns")
        || lower.contains("failed to lookup address")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("network is unreachable")
        || lower.contains("http")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("certificate")
        || lower.contains("error sending request")
    {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "ネットワーク通信エラー / Network error".into(),
                summary: "外部リポジトリ・ダウンロード元・バイナリキャッシュへの接続に失敗しました。".into(),
                suggestions: vec![
                    "インターネット接続・DNS 設定・プロキシ環境変数（`HTTPS_PROXY` 等）を確認してください。".into(),
                    "システム時刻が大きくずれていないか確認してください（TLS 証明書検証エラーの原因になります）。".into(),
                    "ローカルキャッシュだけで操作する場合は `--offline`（`--no-net`）オプションを利用してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Network error".into(),
                summary: "Failed to connect to an upstream repository, download URL, or binary cache.".into(),
                suggestions: vec![
                    "Check internet connectivity, DNS resolution, and any proxy variables (`HTTPS_PROXY`, etc.).".into(),
                    "Verify the system clock is accurate (clock skew causes TLS certificate verification failures).".into(),
                    "Pass `--offline` (`--no-net`) to operate strictly from local caches when offline.".into(),
                ],
            },
        };
    }

    // Signature / untrusted binary cache
    if lower.contains("signature") || lower.contains("untrusted") || lower.contains("invalid signing key") {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "署名/鍵エラー / Signature or key error".into(),
                summary: "バイナリキャッシュの署名検証または署名鍵の形式確認に失敗しました。".into(),
                suggestions: vec![
                    "`trusted-public-keys` にキャッシュ公開鍵（`<名前>:<base64>`）が正しく登録されているか確認してください。".into(),
                    "秘密鍵ファイルを使う場合は権限 `0600` と形式（`<名前>:<base64 64バイト>`）を確認してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Signature / key error".into(),
                summary: "Binary cache signature verification or signing key parsing failed.".into(),
                suggestions: vec![
                    "Confirm the cache's public key (`<name>:<base64>`) is listed in `trusted-public-keys`.".into(),
                    "If using a secret key file, verify permissions (`0600`) and format (`<name>:<64-byte base64>`).".into(),
                ],
            },
        };
    }

    // Git error
    if lower.contains("git ") && lower.contains("failed") {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Git 操作エラー / Git error".into(),
                summary: "Flake やソース取得時に実行した `git` コマンドが失敗しました。".into(),
                suggestions: vec![
                    "対象リポジトリの URL・ブランチ名・タグ・コミットハッシュが正しいか確認してください。".into(),
                    "認証が必要なプライベートリポジトリの場合は `gh auth status` や SSH 鍵設定を確認してください。".into(),
                    "別ユーザー所有ディレクトリで `dubious ownership` が出た場合は `git config --global --add safe.directory <パス>` を実行してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Git error".into(),
                summary: "A `git` command invoked while resolving a flake or source input failed.".into(),
                suggestions: vec![
                    "Check that the repository URL, branch, tag, or commit revision exists.".into(),
                    "For private repositories, verify credentials (`gh auth status` or SSH keys).".into(),
                    "If `dubious ownership` appears, add the directory via `git config --global --add safe.directory <path>`.".into(),
                ],
            },
        };
    }

    // Flake errors
    if lower.contains("flake.nix")
        || lower.contains("flake.lock")
        || lower.contains("selection path")
        || lower.contains("not a derivation")
        || lower.contains("overlay is not a function")
        || lower.contains("lacks attribute")
        || lower.contains("expected a string for 'program'")
    {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Flake エラー / Flake error".into(),
                summary: "Flake の構成・ロックファイル・または指定した出力属性に問題があります。".into(),
                suggestions: vec![
                    "`nix flake show` または `nix flake metadata` で Flake 出力と入力構成を確認してください。".into(),
                    "追加したばかりのファイルが未認識の場合は `git add -N <パス>` を実行してください。".into(),
                    "`flake.lock` の不整合が疑われる場合は `nix flake lock --recreate-lock-file` を検討してください（先にバックアップ推奨）。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Flake error".into(),
                summary: "The flake configuration, lock file, or selected output attribute is invalid.".into(),
                suggestions: vec![
                    "Inspect flake inputs and outputs with `nix flake metadata` or `nix flake show`.".into(),
                    "If you just added new files, track them with `git add -N <path>`.".into(),
                    "If `flake.lock` is inconsistent, consider backing it up and running `nix flake lock --recreate-lock-file`.".into(),
                ],
            },
        };
    }

    // SQLite / Nix DB errors
    if lower.contains("sqlite") || lower.contains("db.sqlite") || lower.contains("database is locked") {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Nix DB エラー / Database error".into(),
                summary: "Nix ストアの SQLite データベース（`db.sqlite`）へのアクセスまたは更新に失敗しました。".into(),
                suggestions: vec![
                    "他の `nix` / `nixos-rebuild` プロセスが実行中でないか確認し、完了後に再実行してください。".into(),
                    "データベースの権限やディスク空き容量（`df -h /nix/var/nix/db`）を確認してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Nix database error".into(),
                summary: "Failed to read or update the Nix SQLite store database (`db.sqlite`).".into(),
                suggestions: vec![
                    "Wait for any other running `nix` / `nixos-rebuild` process to release the lock and retry.".into(),
                    "Verify permissions and free space under `/nix/var/nix/db` (`df -h /nix/var/nix/db`).".into(),
                ],
            },
        };
    }

    // Invalid store path / missing store path
    if lower.contains("is not valid") || lower.contains("unknown store path") {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "無効なストアパス / Invalid store path".into(),
                summary: "指定されたストアパスは現在の Nix ストアに存在しないか、有効なパスとして登録されていません。".into(),
                suggestions: vec![
                    "パスの綴りとハッシュ部分が正しいか確認してください。".into(),
                    "必要な場合は先にビルドまたはキャッシュから取得（`nix build` / `nix-store -r`）してください。".into(),
                    "DB 登録の整合性を確認するには `nix-store --verify` を実行してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Invalid store path".into(),
                summary: "The specified store path does not exist or is not registered as valid in the Nix store.".into(),
                suggestions: vec![
                    "Double-check the store path hash and name.".into(),
                    "Build or realize the path first (`nix build` / `nix-store -r`).".into(),
                    "Run `nix-store --verify` to check store database consistency.".into(),
                ],
            },
        };
    }

    // Missing file / directory
    if io_kind == io::ErrorKind::NotFound
        || lower.contains("no such file or directory")
        || lower.contains("does not exist")
        || lower.contains("not found")
    {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "ファイル/パス未検出 / Not found".into(),
                summary: "指定されたファイル・ディレクトリ・または対象が見つかりませんでした。".into(),
                suggestions: vec![
                    "パスやファイル名のスペル、カレントディレクトリ（`pwd`）を確認してください。".into(),
                    "Git 管理下の Flake に新規ファイルを追加した直後の場合は `git add -N <パス>` を実行してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "File or path not found".into(),
                summary: "The specified file, directory, or target could not be found.".into(),
                suggestions: vec![
                    "Verify the path spelling and your current working directory (`pwd`).".into(),
                    "If the file is newly added inside a Git-backed Flake, run `git add -N <path>`.".into(),
                ],
            },
        };
    }

    // CLI usage / invalid option / invalid argument
    if io_kind == io::ErrorKind::InvalidInput
        || lower.contains("unknown subcommand")
        || lower.contains("unrecognized flag")
        || lower.contains("unrecognized argument")
        || lower.contains("missing action")
        || lower.contains("requires ")
        || lower.contains("invalid --")
        || lower.contains("invalid -")
        || lower.contains("invalid hash")
        || lower.contains("invalid algo")
        || lower.contains("invalid store path")
    {
        return match lang {
            Lang::Ja => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "コマンド引数エラー / Invalid CLI usage".into(),
                summary: "コマンド名・オプション・または引数の指定に誤りがあります。".into(),
                suggestions: vec![
                    "`--help` を付けて正しいサブコマンドとオプション形式を確認してください（例: `nix --help`）。".into(),
                    "オプション名のハイフン数や必須引数の不足を確認して再実行してください。".into(),
                ],
            },
            Lang::En => Diagnosis {
                exit_code: EXIT_GENERAL,
                code_label: "1".into(),
                category: "Invalid CLI usage".into(),
                summary: "The subcommand, flag, or argument syntax is invalid.".into(),
                suggestions: vec![
                    "Run the command with `--help` to verify valid subcommands and options (e.g. `nix --help`).".into(),
                    "Check flag spelling and ensure all required option values are provided.".into(),
                ],
            },
        };
    }

    // Generic fallback
    match lang {
        Lang::Ja => Diagnosis {
            exit_code: EXIT_GENERAL,
            code_label: "1".into(),
            category: "一般エラー / General error".into(),
            summary: "処理中にエラーが発生しました。上記のエラーメッセージが直接の原因です。".into(),
            suggestions: vec![
                "上の `error:` 行に表示された詳細を確認してください。".into(),
                "原因をさらに絞るには `--show-trace`（評価時）または `-L`（ビルド時）を付けて再実行してください。".into(),
            ],
        },
        Lang::En => Diagnosis {
            exit_code: EXIT_GENERAL,
            code_label: "1".into(),
            category: "General error".into(),
            summary: "An error occurred during execution; see the error message above for details.".into(),
            suggestions: vec![
                "Inspect the `error:` message printed above.".into(),
                "Re-run with `--show-trace` (for evaluation) or `-L` (for builds) to gather more context.".into(),
            ],
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_lang_respects_posix_precedence_and_c_override() {
        assert_eq!(
            detect_lang_from(Some("ja_JP.UTF-8"), None, Some("en_US.UTF-8"), None, None),
            Lang::Ja
        );
        assert_eq!(
            detect_lang_from(Some("C"), Some("ja_JP.UTF-8"), Some("ja_JP.UTF-8"), Some("ja_JP:ja"), Some("ja_JP.UTF-8")),
            Lang::En
        );
        assert_eq!(
            detect_lang_from(Some("POSIX"), None, Some("ja_JP.UTF-8"), None, None),
            Lang::En
        );
        assert_eq!(
            detect_lang_from(Some("C.UTF-8"), None, Some("ja_JP.UTF-8"), None, None),
            Lang::En
        );
        assert_eq!(
            detect_lang_from(None, Some("ja_JP.UTF-8"), Some("en_US.UTF-8"), None, None),
            Lang::Ja
        );
        assert_eq!(
            detect_lang_from(None, None, Some("en_US.UTF-8"), Some("ja_JP:en"), None),
            Lang::Ja
        );
        assert_eq!(
            detect_lang_from(None, None, None, None, Some("ja_JP.UTF-8")),
            Lang::Ja
        );
        assert_eq!(
            detect_lang_from(None, None, None, None, None),
            Lang::En
        );
    }

    #[test]
    fn parse_locale_conf_extracts_priority() {
        let txt = "# comment\nLANG=en_US.UTF-8\nLC_MESSAGES=\"ja_JP.UTF-8\"\n";
        assert_eq!(parse_locale_conf(txt).as_deref(), Some("ja_JP.UTF-8"));
        let txt2 = "LANG='ja_JP.UTF-8'\n";
        assert_eq!(parse_locale_conf(txt2).as_deref(), Some("ja_JP.UTF-8"));
    }

    #[test]
    fn combine_build_exit_codes_matches_cpp_nix_bitwise_or() {
        assert_eq!(combine_build_exit_codes(100, 102), 102);
        assert_eq!(combine_build_exit_codes(101, 102), 103);
        assert_eq!(combine_build_exit_codes(100, 104), 108);
        assert_eq!(combine_build_exit_codes(101, 104), 109);
        assert_eq!(combine_build_exit_codes(102, 104), 110);
        assert_eq!(combine_build_exit_codes(103, 104), 111);
        assert_eq!(combine_build_exit_codes(100, 1), 100);
        assert_eq!(combine_build_exit_codes(1, 102), 102);
        assert_eq!(combine_build_exit_codes(1, 1), 1);
    }

    #[test]
    fn format_cli_error_avoids_duplicate_prefix_and_localizes() {
        let err = io::Error::other(RnixError {
            exit_code: EXIT_GENERAL,
            kind: RnixErrorKind::Eval {
                snix_code: "E005",
                detail: EvalDetail {
                    attr_name: Some("b".into()),
                    ..Default::default()
                },
            },
            raw_message: "error[E005]: attribute with name 'b' could not be found in the set".into(),
        });

        let (code_ja, out_ja) = format_cli_error(&err, Lang::Ja, false);
        assert_eq!(code_ja, 1);
        assert!(!out_ja.contains("error: error["));
        assert!(out_ja.contains("エラーコード: 1 [E005]"));
        assert!(out_ja.contains("内容:"));
        assert!(out_ja.contains("改善方法:"));
        assert!(out_ja.contains("'b'"));

        let (code_en, out_en) = format_cli_error(&err, Lang::En, false);
        assert_eq!(code_en, 1);
        assert!(out_en.contains("Error code: 1 [E005]"));
        assert!(out_en.contains("Details:"));
        assert!(out_en.contains("How to fix:"));
        assert!(!out_en.contains("\x1b["));
    }

    #[test]
    fn build_exit_codes_and_hash_extraction() {
        let generic = RnixError::from_build_error(
            Some("/nix/store/aaa-test.drv"),
            &io::Error::other("builder for '/nix/store/aaa-test.drv' failed with exit code 42;"),
        );
        let (c100, t100) = format_cli_error(&generic, Lang::Ja, false);
        assert_eq!(c100, 100);
        assert!(t100.contains("100 (ビルダー終了コード: 42)"));

        let timeout = RnixError::from_build_error(
            Some("/nix/store/aaa-slow.drv"),
            &io::Error::new(io::ErrorKind::TimedOut, "build of '/nix/store/aaa-slow.drv' timed out after 5 seconds"),
        );
        assert_eq!(format_cli_error(&timeout, Lang::En, false).0, 101);

        let mismatch = RnixError::from_build_error(
            Some("/nix/store/aaa-fod.drv"),
            &io::Error::new(
                io::ErrorKind::InvalidData,
                "hash mismatch in fixed-output derivation '/nix/store/aaa-fod.drv':\n  specified: sha256-OLD=\n        got: sha256-NEW=",
            ),
        );
        let (c102, t102) = format_cli_error(&mismatch, Lang::Ja, false);
        assert_eq!(c102, 102);
        assert!(t102.contains("sha256-NEW="));

        let nondet = RnixError::from_build_error(
            Some("/nix/store/aaa-rand.drv"),
            &io::Error::new(
                io::ErrorKind::InvalidData,
                "derivation '/nix/store/aaa-rand.drv' may not be deterministic: output differs",
            ),
        );
        assert_eq!(format_cli_error(&nondet, Lang::Ja, false).0, 104);

        let combined = RnixError::combined_build_failure(103, 2);
        let (c103, t103) = format_cli_error(&combined, Lang::Ja, false);
        assert_eq!(c103, 103);
        assert!(t103.contains("101"));
        assert!(t103.contains("102"));
        assert!(!t103.contains("104"));

        let only_102 = RnixError::combined_build_failure(102, 2);
        let (c102_comb, t102_comb) = format_cli_error(&only_102, Lang::Ja, false);
        assert_eq!(c102_comb, 102);
        assert!(t102_comb.contains("102"));
        assert!(!t102_comb.contains("104"));

        let c108_err = RnixError::combined_build_failure(108, 2);
        let (c108, t108) = format_cli_error(&c108_err, Lang::Ja, false);
        assert_eq!(c108, 108);
        assert!(t108.contains("100"));
        assert!(t108.contains("104"));
        assert!(!t108.contains("101"));
        assert!(!t108.contains("102"));

        let c111_err = RnixError::combined_build_failure(111, 3);
        let (c111, t111) = format_cli_error(&c111_err, Lang::En, false);
        assert_eq!(c111, 111);
        assert!(t111.contains("101"));
        assert!(t111.contains("102"));
        assert!(t111.contains("104"));
    }

    #[test]
    fn store_verify_and_general_diagnostics() {
        let verify = RnixError::store_verify(VERIFY_CORRUPTED | VERIFY_UNTRUSTED, "store verification failed");
        let (code, text) = format_cli_error(&verify, Lang::Ja, false);
        assert_eq!(code, 3);
        assert!(text.contains("エラーコード: 3"));

        let missing = io::Error::new(io::ErrorKind::NotFound, "No such file or directory: ./foo.nix");
        let (mc, mt) = format_cli_error(&missing, Lang::Ja, false);
        assert_eq!(mc, 1);
        assert!(mt.contains("git add -N"));

        let daemon = io::Error::other("failed to connect to nix-daemon socket '/nix/var/nix/daemon-socket/socket'");
        let (dc, dt) = format_cli_error(&daemon, Lang::En, false);
        assert_eq!(dc, 1);
        assert!(dt.contains("nix-daemon.socket"));
    }

    #[test]
    fn all_snix_eval_codes_have_bilingual_guidance() {
        let codes = [
            "E001", "E002", "E003", "E004", "E005", "E006", "E007", "E008", "E009", "E010",
            "E011", "E012", "E013", "E014", "E015", "E016", "E018", "E019", "E020", "E021",
            "E023", "E024", "E025", "E027", "E028", "E029", "E030", "E031", "E032", "E033",
            "E035", "E036", "E037", "E038", "E039", "E040", "E041", "E042", "E997", "E998",
            "E999",
        ];
        for code in codes {
            for lang in [Lang::Ja, Lang::En] {
                let d = diagnose_eval_code(code, &EvalDetail::default(), "sample", lang);
                assert_eq!(d.exit_code, 1);
                assert!(!d.category.is_empty(), "empty category for {code} {lang:?}");
                assert!(!d.summary.is_empty(), "empty summary for {code} {lang:?}");
                assert!(!d.suggestions.is_empty(), "empty suggestions for {code} {lang:?}");
            }
        }
    }
}
