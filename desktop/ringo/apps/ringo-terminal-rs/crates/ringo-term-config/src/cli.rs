//! Ghostty-compatible CLI and `+action` parser.

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliAction {
    Version,
    Help,
    ShowConfig,
    ValidateConfig,
    ListActions,
    ListKeybinds,
    ListThemes,
    ListColors,
    ListFonts,
    EditConfig,
    Boo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    Run {
        command: Option<Vec<String>>,
        working_dir: Option<PathBuf>,
        overrides: Vec<(String, String)>,
        smoke_test: bool,
        self_check: bool,
    },
    Action(CliAction),
}

pub fn parse_cli(args: &[String]) -> Result<CliCommand, String> {
    if let Some(first) = args.first() {
        match first.as_str() {
            "--version" | "-v" | "+version" => return Ok(CliCommand::Action(CliAction::Version)),
            "--help" | "-h" | "+help" => return Ok(CliCommand::Action(CliAction::Help)),
            "+show-config" => return Ok(CliCommand::Action(CliAction::ShowConfig)),
            "+validate-config" => return Ok(CliCommand::Action(CliAction::ValidateConfig)),
            "+list-actions" => return Ok(CliCommand::Action(CliAction::ListActions)),
            "+list-keybinds" => return Ok(CliCommand::Action(CliAction::ListKeybinds)),
            "+list-themes" => return Ok(CliCommand::Action(CliAction::ListThemes)),
            "+list-colors" => return Ok(CliCommand::Action(CliAction::ListColors)),
            "+list-fonts" => return Ok(CliCommand::Action(CliAction::ListFonts)),
            "+edit-config" => return Ok(CliCommand::Action(CliAction::EditConfig)),
            "+boo" => return Ok(CliCommand::Action(CliAction::Boo)),
            other if other.starts_with('+') => {
                return Err(format!("unknown action: {other}"));
            }
            _ => {}
        }
    }

    let mut command: Option<Vec<String>> = None;
    let mut working_dir: Option<PathBuf> = None;
    let mut overrides: Vec<(String, String)> = Vec::new();
    let mut smoke_test = false;
    let mut self_check = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-e" || arg == "--execute" {
            let rest: Vec<String> = args[i + 1..].to_vec();
            if rest.is_empty() {
                return Err("-e requires a command".to_string());
            }
            command = Some(rest);
            break;
        } else if arg == "--smoke-test" {
            smoke_test = true;
        } else if arg == "--self-check" {
            self_check = true;
        } else if let Some(dir) = arg.strip_prefix("--working-directory=") {
            working_dir = Some(PathBuf::from(dir));
        } else if arg == "--working-directory" {
            if let Some(next) = args.get(i + 1) {
                working_dir = Some(PathBuf::from(next));
                i += 1;
            }
        } else if let Some(kv) = arg.strip_prefix("--") {
            if let Some((k, v)) = kv.split_once('=') {
                overrides.push((k.to_string(), v.to_string()));
            }
        }
        i += 1;
    }

    Ok(CliCommand::Run {
        command,
        working_dir,
        overrides,
        smoke_test,
        self_check,
    })
}

pub const HELP_TEXT: &str = "\
Usage: ringo-terminal [+action] [options]

Pure-Rust Ghostty-compatible terminal optimized for the Ringo desktop.

Options:
  -e <command> [args...]     Run command inside the terminal
  --working-directory=<dir>  Start shell in directory
  --<key>=<value>            Override any configuration option
  --self-check               Run internal self-checks and exit
  --smoke-test               Open window briefly and exit cleanly
  --version, -v              Print version
  --help, -h                 Print help

Actions:
  +version                   Print version
  +help                      Print help
  +show-config               Print effective configuration
  +validate-config           Validate configuration file
  +list-actions              List supported keybind actions
  +list-keybinds             List effective keybindings
  +list-themes               List built-in themes
  +list-colors               Print active Ringo accent palette colors
  +list-fonts                Print configured font families
  +edit-config               Open config file in editor
  +boo                       Surprise
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_actions_and_execute() {
        assert_eq!(
            parse_cli(&["+validate-config".into()]).unwrap(),
            CliCommand::Action(CliAction::ValidateConfig)
        );
        assert_eq!(
            parse_cli(&["--working-directory=/tmp".into(), "-e".into(), "htop".into()]).unwrap(),
            CliCommand::Run {
                command: Some(vec!["htop".into()]),
                working_dir: Some(PathBuf::from("/tmp")),
                overrides: vec![],
                smoke_test: false,
                self_check: false,
            }
        );
    }
}
