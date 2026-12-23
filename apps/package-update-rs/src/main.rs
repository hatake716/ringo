use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use serde_json::{Map, Value};

use package_update::adapters::find_candidates;
use package_update::cli::{parse_args, resolve_root, Command, ParseOutcome};
use package_update::http::{ReqwestFetcher, UpstreamFetcher};
use package_update::model::UpdateError;
use package_update::repo::{
    build_packages, flake_diff, inventory, load_metadata, package_rows, selected_packages,
    source_status, update_sources, CommandRunner, RealCommandRunner,
};

fn print_stdout_line(line: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    match writeln!(out, "{line}") {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err),
    }
}

async fn run_command(
    root: &Path,
    command: Command,
    fetcher: Arc<dyn UpstreamFetcher>,
    runner: &dyn CommandRunner,
) -> Result<(), UpdateError> {
    if let Command::FlakeDiff { old_lock, new_lock } = command {
        let diff = flake_diff(&old_lock, &new_lock)?;
        print_stdout_line(&diff)?;
        return Ok(());
    }

    let (config, sources) = load_metadata(root)?;
    match command {
        Command::Validate => {
            let count = inventory(root, &config)?.len();
            print_stdout_line(&format!(
                "Validated {count} packages; {} automatic source locks",
                sources.len()
            ))?;
        }
        Command::List { json } => {
            let rows = package_rows(root, &config, &sources)?;
            if json {
                let text = serde_json::to_string_pretty(&rows)?;
                print_stdout_line(&text)?;
            } else {
                for row in rows {
                    let name = row.get("name").and_then(Value::as_str).unwrap_or("");
                    let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
                    let version = row.get("version").and_then(Value::as_str).unwrap_or("");
                    print_stdout_line(&format!("{name:<54} {kind:<12} {version}"))?;
                    if let Some(note) = row
                        .get("note")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        print_stdout_line(&format!("  {note}"))?;
                    }
                }
            }
        }
        Command::Check { names, jobs, json } => {
            let selected = selected_packages(&names, &config, &sources, false)?;
            let candidates = find_candidates(&selected, &config, jobs, None, fetcher).await?;
            let mut rows = Vec::with_capacity(candidates.len());
            for (name, candidate) in &candidates {
                let current = &sources[name];
                let status = source_status(current, candidate)?.as_str();
                rows.push((
                    name.clone(),
                    current.version.clone(),
                    candidate.version.clone(),
                    status,
                ));
            }
            if json {
                let json_rows: Vec<Map<String, Value>> = rows
                    .iter()
                    .map(|(name, current, candidate, status)| {
                        let mut map = Map::new();
                        map.insert("name".to_string(), Value::String(name.clone()));
                        map.insert("current".to_string(), Value::String(current.clone()));
                        map.insert("candidate".to_string(), Value::String(candidate.clone()));
                        map.insert("status".to_string(), Value::String((*status).to_string()));
                        map
                    })
                    .collect();
                print_stdout_line(&serde_json::to_string_pretty(&json_rows)?)?;
            } else {
                for (name, current, candidate, status) in rows {
                    print_stdout_line(&format!("{name}: {current} -> {candidate} ({status})"))?;
                }
            }
        }
        Command::Update {
            names,
            jobs,
            version,
            build,
        } => {
            let (changes, backup) =
                update_sources(root, &names, jobs, version.as_deref(), fetcher, runner).await?;
            if changes.is_empty() {
                print_stdout_line("No source-lock changes")?;
            } else {
                print_stdout_line(&format!("Updated: {}", changes.join(", ")))?;
                if let Some(backup_path) = backup {
                    print_stdout_line(&format!("Backup: {}", backup_path.display()))?;
                }
                if !build {
                    print_stdout_line(
                        "Next: build the selected packages and review the source-lock diff",
                    )?;
                }
            }
            if build {
                let _ = io::stdout().flush();
                build_packages(root, &names, &config, runner)?;
            }
        }
        Command::Build { names } => {
            build_packages(root, &names, &config, runner)?;
        }
        Command::FlakeDiff { .. } => unreachable!(),
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let parsed = match parse_args(&raw_args) {
        Ok(ParseOutcome::Help(help)) => {
            print!("{help}");
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Parsed(cli)) => cli,
        Err(msg) => {
            eprintln!("package-update: {msg}");
            return ExitCode::from(2);
        }
    };

    let root = resolve_root(parsed.root);
    let fetcher = match ReqwestFetcher::new() {
        Ok(f) => Arc::new(f),
        Err(err) => {
            eprintln!("package-update: {err}");
            return ExitCode::from(1);
        }
    };
    let runner = RealCommandRunner;
    match run_command(&root, parsed.command, fetcher, &runner).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("package-update: {err}");
            if let Some(detail) = err.detail {
                eprintln!("{detail}");
            }
            ExitCode::from(1)
        }
    }
}
