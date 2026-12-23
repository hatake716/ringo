use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerMode {
    None,
    ChooseFile,
    ChooseFiles,
    ChooseFolder,
    ChooseFolders,
    SaveFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOptions {
    pub show_help: bool,
    pub show_version: bool,
    pub check_only: bool,
    pub smoke_test: bool,
    pub file_chooser_portal: bool,
    pub file_manager_dbus: bool,
    pub new_window: bool,
    pub picker_mode: PickerMode,
    pub title: Option<String>,
    pub accept_label: Option<String>,
    pub filename: Option<String>,
    pub directory: Option<PathBuf>,
    pub select_path: Option<PathBuf>,
    pub properties_path: Option<PathBuf>,
    pub targets: Vec<String>,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            show_help: false,
            show_version: false,
            check_only: false,
            smoke_test: false,
            file_chooser_portal: false,
            file_manager_dbus: false,
            new_window: false,
            picker_mode: PickerMode::None,
            title: None,
            accept_label: None,
            filename: None,
            directory: None,
            select_path: None,
            properties_path: None,
            targets: Vec::new(),
        }
    }
}

impl CliOptions {
    pub fn is_picker(&self) -> bool {
        self.picker_mode != PickerMode::None
    }
}

fn take_flag_value<I, S>(flag: &str, iter: &mut I) -> Result<String, String>
where
    I: Iterator<Item = S>,
    S: AsRef<str>,
{
    iter.next()
        .map(|v| v.as_ref().to_string())
        .ok_or_else(|| format!("{flag} requires an argument"))
}

/// Parse command-line arguments into [`CliOptions`].
pub fn parse_args<I, S>(args: I) -> Result<CliOptions, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter().skip(1);
    let mut after_double_dash = false;

    while let Some(arg) = iter.next() {
        let s = arg.as_ref();
        if after_double_dash {
            opts.targets.push(s.to_string());
            continue;
        }

        if s == "--" {
            after_double_dash = true;
            continue;
        }

        if let Some(val) = s.strip_prefix("--title=") {
            opts.title = Some(val.to_string());
        } else if let Some(val) = s.strip_prefix("--accept-label=") {
            opts.accept_label = Some(val.to_string());
        } else if let Some(val) = s.strip_prefix("--filename=") {
            opts.filename = Some(val.to_string());
        } else if let Some(val) = s.strip_prefix("--directory=") {
            opts.directory = Some(PathBuf::from(val));
        } else if let Some(val) = s.strip_prefix("--select=") {
            opts.select_path = Some(PathBuf::from(val));
        } else if let Some(val) = s.strip_prefix("--properties=") {
            opts.properties_path = Some(PathBuf::from(val));
        } else if s.starts_with("--filter=")
            || s.starts_with("--display=")
            || s.starts_with("--class=")
            || s.starts_with("--name=")
            || s.starts_with("--gtk-debug=")
            || s.starts_with("--gtk-no-debug=")
            || s.starts_with("--gdk-debug=")
            || s.starts_with("--gdk-no-debug=")
            || s.starts_with("--gapplication-")
        {
            // Portal / GTK / DBus launcher flags ignored gracefully.
        } else {
            match s {
                "-h" | "--help" => opts.show_help = true,
                "-V" | "--version" => opts.show_version = true,
                "--check" => opts.check_only = true,
                "--smoke-test" => opts.smoke_test = true,
                "--file-chooser-portal" => opts.file_chooser_portal = true,
                "--file-manager-dbus" => opts.file_manager_dbus = true,
                "--new-window" | "-w" => opts.new_window = true,
                "--choose-file" => opts.picker_mode = PickerMode::ChooseFile,
                "--choose-files" => opts.picker_mode = PickerMode::ChooseFiles,
                "--choose-folder" => opts.picker_mode = PickerMode::ChooseFolder,
                "--choose-folders" => opts.picker_mode = PickerMode::ChooseFolders,
                "--save-file" => opts.picker_mode = PickerMode::SaveFile,
                "--title" => opts.title = Some(take_flag_value("--title", &mut iter)?),
                "--accept-label" => {
                    opts.accept_label = Some(take_flag_value("--accept-label", &mut iter)?)
                }
                "--filename" => opts.filename = Some(take_flag_value("--filename", &mut iter)?),
                "--directory" => {
                    opts.directory = Some(PathBuf::from(take_flag_value("--directory", &mut iter)?))
                }
                "--select" => {
                    opts.select_path = Some(PathBuf::from(take_flag_value("--select", &mut iter)?))
                }
                "--properties" => {
                    opts.properties_path =
                        Some(PathBuf::from(take_flag_value("--properties", &mut iter)?))
                }
                "--filter" => {
                    let _ = take_flag_value("--filter", &mut iter)?;
                }
                "--display" | "--class" | "--name" => {
                    let _ = take_flag_value(s, &mut iter)?;
                }
                "--no-desktop" | "--no-default-window" => {}
                _ if s.starts_with('-') && s.len() > 1 => {
                    return Err(format!("unknown option: {s}"));
                }
                other => opts.targets.push(other.to_string()),
            }
        }
    }

    Ok(opts)
}

const HELP_TEXT_EN: &str = "\
Files(RS) - macOS-style file manager

Usage: files-rs [OPTIONS] [PATHS_OR_URIS...]

Options:
  -h, --help                 Show this help message and exit
  -V, --version              Print version information and exit
      --check                Run headless self-checks and exit
      --smoke-test           Run startup smoke test and exit
      --file-chooser-portal  Run XDG Desktop Portal FileChooser backend
      --file-manager-dbus    Run org.freedesktop.FileManager1 D-Bus service
  -w, --new-window           Always open a new window
      --choose-file          Run in single-file picker mode
      --choose-files         Run in multi-file picker mode
      --choose-folder        Run in folder picker mode
      --choose-folders       Run in multi-folder picker mode
      --save-file            Run in save-file picker mode
      --title <TEXT>         Set picker or window title
      --accept-label <TEXT>  Set picker confirm button label
      --filename <NAME>      Set initial filename for --save-file
      --directory <DIR>      Set initial directory
      --select <PATH>        Open parent folder and select PATH
      --properties <PATH>    Open Get Info inspector for PATH
      --filter <PATTERN>     Optional file filter (accepted for portal compatibility)
";

const HELP_TEXT_JA: &str = "\
Files(RS) - macOS 風ファイルマネージャー

使い方: files-rs [オプション] [パスまたはURI...]

オプション:
  -h, --help                 このヘルプを表示して終了
  -V, --version              バージョン情報を表示して終了
      --check                ヘッドレス自己診断を実行して終了
      --smoke-test           起動スモークテストを実行して終了
      --file-chooser-portal  XDG Desktop Portal FileChooser バックエンドとして起動
      --file-manager-dbus    org.freedesktop.FileManager1 D-Bus サービスとして起動
  -w, --new-window           常に新しいウィンドウを開く
      --choose-file          単一ファイル選択モードで起動
      --choose-files         複数ファイル選択モードで起動
      --choose-folder        フォルダ選択モードで起動
      --choose-folders       複数フォルダ選択モードで起動
      --save-file            保存先ファイル選択モードで起動
      --title <TEXT>         ピッカーまたはウィンドウのタイトルを指定
      --accept-label <TEXT>  ピッカーの確定ボタンラベルを指定
      --filename <NAME>      --save-file の初期ファイル名を指定
      --directory <DIR>      初期ディレクトリを指定
      --select <PATH>        親フォルダを開いて PATH を選択状態にする
      --properties <PATH>    PATH の「情報を見る」インスペクタを開く
      --filter <PATTERN>     ファイルフィルタ（ポータル互換用に受理）
";

/// Return CLI help text localized according to `finder_model::uses_japanese()`.
pub fn help_text() -> &'static str {
    if finder_model::uses_japanese() {
        HELP_TEXT_JA
    } else {
        HELP_TEXT_EN
    }
}

/// Run headless integrity checks for `--check`.
pub fn run_check() -> Result<(), String> {
    if crate::glass::BASE_STYLE_CSS.trim().is_empty() {
        return Err("glass::BASE_STYLE_CSS is empty".to_string());
    }
    if !crate::glass::BASE_STYLE_CSS.contains(".finder-sidebar")
        || !crate::glass::BASE_STYLE_CSS.contains(".finder-toolbar")
    {
        return Err("glass::BASE_STYLE_CSS is missing required Finder selectors".to_string());
    }

    if finder_model::APP_ID != "org.ringo.FilesRs" {
        return Err(format!("unexpected APP_ID: {}", finder_model::APP_ID));
    }

    let tag_mgr = finder_model::TagManager::new();
    let tag_count = tag_mgr.all_tag_defs().len();
    if tag_count != 7 {
        return Err(format!("expected 7 tag definitions, found {tag_count}"));
    }

    let localized_title = finder_model::tr("Files(RS)");
    if localized_title.trim().is_empty() {
        return Err("finder_model::tr(\"Files(RS)\") returned empty string".to_string());
    }

    let dynamic = crate::glass::generate_dynamic_css(&crate::glass::GlassThemeState::default());
    if !dynamic.contains("@define-color finder_bg") {
        return Err("glass::generate_dynamic_css missing finder_bg".to_string());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic_flags_and_targets() {
        let opts = parse_args(["files-rs", "--new-window", "/tmp", "trash:///"]).unwrap();
        assert!(opts.new_window);
        assert!(!opts.is_picker());
        assert_eq!(opts.targets, vec!["/tmp", "trash:///"]);
    }

    #[test]
    fn parse_help_version_check_smoke() {
        let h = parse_args(["files-rs", "-h"]).unwrap();
        assert!(h.show_help);
        let h2 = parse_args(["files-rs", "--help"]).unwrap();
        assert!(h2.show_help);

        let v = parse_args(["files-rs", "-V"]).unwrap();
        assert!(v.show_version);
        let v2 = parse_args(["files-rs", "--version"]).unwrap();
        assert!(v2.show_version);

        let c = parse_args(["files-rs", "--check"]).unwrap();
        assert!(c.check_only);

        let s = parse_args(["files-rs", "--smoke-test"]).unwrap();
        assert!(s.smoke_test);
    }

    #[test]
    fn parse_picker_modes_and_space_values() {
        let opts = parse_args([
            "files-rs",
            "--choose-file",
            "--title",
            "Pick an Image",
            "--directory",
            "/home/user/Pictures",
            "--filter",
            "image/*",
        ])
        .unwrap();
        assert!(opts.is_picker());
        assert_eq!(opts.picker_mode, PickerMode::ChooseFile);
        assert_eq!(opts.title.as_deref(), Some("Pick an Image"));
        assert_eq!(opts.directory, Some(PathBuf::from("/home/user/Pictures")));

        let save = parse_args([
            "files-rs",
            "--save-file",
            "--filename",
            "report.pdf",
            "--choose-folder",
            "--choose-files",
        ])
        .unwrap();
        assert_eq!(save.picker_mode, PickerMode::ChooseFiles);
        assert_eq!(save.filename.as_deref(), Some("report.pdf"));

        let save_only = parse_args(["files-rs", "--save-file"]).unwrap();
        assert_eq!(save_only.picker_mode, PickerMode::SaveFile);
        assert!(save_only.is_picker());

        let folder_only = parse_args(["files-rs", "--choose-folder"]).unwrap();
        assert_eq!(folder_only.picker_mode, PickerMode::ChooseFolder);

        let folders = parse_args([
            "files-rs",
            "--choose-folders",
            "--accept-label",
            "Select Folders",
        ])
        .unwrap();
        assert_eq!(folders.picker_mode, PickerMode::ChooseFolders);
        assert_eq!(folders.accept_label.as_deref(), Some("Select Folders"));
    }

    #[test]
    fn parse_equals_syntax_and_select_properties() {
        let opts = parse_args([
            "files-rs",
            "--title=Save Document",
            "--accept-label=Export",
            "--filename=notes.txt",
            "--directory=/var/tmp",
            "--select=/var/tmp/a.txt",
            "--properties=/var/tmp/b.txt",
            "--filter=*.txt",
            "--file-chooser-portal",
            "--gapplication-service",
        ])
        .unwrap();
        assert_eq!(opts.title.as_deref(), Some("Save Document"));
        assert_eq!(opts.accept_label.as_deref(), Some("Export"));
        assert_eq!(opts.filename.as_deref(), Some("notes.txt"));
        assert_eq!(opts.directory, Some(PathBuf::from("/var/tmp")));
        assert_eq!(opts.select_path, Some(PathBuf::from("/var/tmp/a.txt")));
        assert_eq!(opts.properties_path, Some(PathBuf::from("/var/tmp/b.txt")));
        assert!(opts.file_chooser_portal);
        assert!(opts.targets.is_empty());
    }

    #[test]
    fn parse_double_dash_stops_option_parsing() {
        let opts = parse_args([
            "files-rs",
            "--new-window",
            "--",
            "--choose-file",
            "-not-a-flag",
        ])
        .unwrap();
        assert!(opts.new_window);
        assert_eq!(opts.picker_mode, PickerMode::None);
        assert_eq!(opts.targets, vec!["--choose-file", "-not-a-flag"]);
    }

    #[test]
    fn missing_argument_and_unknown_option_errors() {
        for flag in [
            "--title",
            "--accept-label",
            "--filename",
            "--directory",
            "--select",
            "--properties",
            "--filter",
        ] {
            let err = parse_args(["files-rs", flag]).unwrap_err();
            assert!(
                err.contains(flag) && err.contains("requires"),
                "unexpected error for {flag}: {err}"
            );
        }

        let unk = parse_args(["files-rs", "--nonexistent-flag"]).unwrap_err();
        assert!(unk.contains("unknown option"));
    }

    #[test]
    fn help_and_check_succeed() {
        let help = help_text();
        assert!(help.contains("--choose-file"));
        assert!(help.contains("--smoke-test"));
        assert!(help.contains("--check"));
        run_check().expect("run_check should pass");
    }
}
