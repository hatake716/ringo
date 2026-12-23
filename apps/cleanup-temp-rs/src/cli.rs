use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandMode {
    Report,
    Clean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategoryGroup {
    Default,
    Optional,
}

#[derive(Debug, Clone, Copy)]
pub struct CategoryMeta {
    pub id: &'static str,
    pub title: &'static str,
    pub group: CategoryGroup,
    pub sudo: bool,
    pub unit: &'static str,
    pub removes_paths: bool,
    pub rule: &'static str,
}

pub const CATEGORIES: &[CategoryMeta] = &[
    CategoryMeta {
        id: "codex-staging",
        title: "Codex の展開途中で残った複製",
        group: CategoryGroup::Default,
        sudo: false,
        unit: "個",
        removes_paths: true,
        rule: "~/.codex/.tmp/bundled-marketplaces/*.staging-* のうち、24 時間以上どこも更新が無く、~/.codex/config.toml の source でも使われていないもの。Codex デスクトップは起動のたびに同梱プラグインをここへ複製し、片付けずに残す (1 個 10〜40 MB)。",
    },
    CategoryMeta {
        id: "stale-tmp",
        title: "古い作業用の一時ファイル",
        group: CategoryGroup::Default,
        sudo: false,
        unit: "件",
        removes_paths: true,
        rule: "/var/tmp 直下の自分の持ち物と ~/.cache/codex 直下 (Codex の作業ディレクトリ) のうち、--min-age 日 (既定 7 日) 以上どこも更新されていないもの。systemd-private-*・ソケット・git の worktree と、中の git に未コミットの変更や push していないコミットがあるものは除く。中にあった result リンクが外れたストアパスは nix-garbage が回収する。",
    },
    CategoryMeta {
        id: "app-cache",
        title: "停止中アプリのキャッシュ",
        group: CategoryGroup::Default,
        sudo: false,
        unit: "件",
        removes_paths: true,
        rule: "Chromium・Electron 系のアプリの Cache・Code Cache・GPUCache など (~/.config・~/.cache・~/.local/share・~/.var/app の中で、Chromium のキャッシュの形をしたもの) と ~/.cache/thumbnails。そのアプリが起動していない (どのプロセスもアプリのフォルダーのファイルを開いていない・Flatpak なら flatpak ps に無い) ときだけ。次の起動で作り直される。",
    },
    CategoryMeta {
        id: "steam-shaders",
        title: "アンインストール済みゲームのシェーダー",
        group: CategoryGroup::Default,
        sudo: false,
        unit: "件",
        removes_paths: true,
        rule: "Steam ライブラリの steamapps/shadercache/<AppID> のうち、そのゲームがどのライブラリにも入っていない (appmanifest も libraryfolders.vdf の apps にも無い) もの。入っているゲームのキャッシュには触れない。Proton の環境 (compatdata) はセーブデータを含みうるので消さず、参考に出すだけ。",
    },
    CategoryMeta {
        id: "nix-garbage",
        title: "到達不能な Nix ストアパス",
        group: CategoryGroup::Default,
        sudo: false,
        unit: "個",
        removes_paths: false,
        rule: "どの GC ルートからもたどれないストアパス (週次の nix-gc が回収するのと同じもの)。この実行で消すディレクトリの中の result リンクや、消す世代が抱えていた分も合わせて、最後に nix-store --gc で回収する。容量はストアパスの NAR の合計による見積もり (重複排除で他と共有するファイルの分は少なく、小さいファイルが多いと多めに空く)。ルートを作らずにビルドしただけの結果 (nix build --no-link など) も消える。",
    },
    CategoryMeta {
        id: "profile-gens",
        title: "Nix プロファイルの古い世代",
        group: CategoryGroup::Optional,
        sudo: false,
        unit: "世代",
        removes_paths: false,
        rule: "~/.local/state/nix/profiles の各プロファイルで、新しいほうから --keep-generations 個 (既定 10) と現在の世代を残し、それより古い世代を消す (nix-env --delete-generations +N)。その世代へは戻せなくなる。週次の nix-gc はこの場所を見ないので溜まり続ける。容量は nix-garbage が回収するストアパスの推定。",
    },
    CategoryMeta {
        id: "docker",
        title: "Docker のビルドキャッシュと名前の無いイメージ",
        group: CategoryGroup::Optional,
        sudo: false,
        unit: "件",
        removes_paths: false,
        rule: "docker builder prune -a (使われていないビルドキャッシュ全部。次のビルドは最初からになる) と docker image prune (タグの無い dangling イメージ)。タグ付きのイメージ・コンテナー・ボリュームには触れない。容量は docker system df の回収可能分と、dangling イメージの固有サイズ (他のイメージと共有しない層) の合計。",
    },
    CategoryMeta {
        id: "dev-cache",
        title: "開発ツールのキャッシュ",
        group: CategoryGroup::Optional,
        sudo: false,
        unit: "件",
        removes_paths: true,
        rule: "Go (go-build)・Cargo・npm・Gradle・pip・uv・yarn・pnpm・bun のダウンロードとビルドのキャッシュ。次のビルドで取り直す (ネットワークが要る)。そのツールが動いている間は飛ばす。uv は仮想環境とハードリンクを共有するので、表示より空きが少ないことがある。",
    },
    CategoryMeta {
        id: "trash",
        title: "ゴミ箱",
        group: CategoryGroup::Optional,
        sudo: false,
        unit: "件",
        removes_paths: true,
        rule: "~/.local/share/Trash と、ローカルのディスク (/mnt/… など) の .Trash-<UID>。ネットワークのドライブ (rclone など) は除く。消したものは元に戻せない。",
    },
    CategoryMeta {
        id: "logs",
        title: "古いコアダンプと Nix のビルドログ",
        group: CategoryGroup::Optional,
        sudo: true,
        unit: "件",
        removes_paths: false,
        rule: "/var/lib/systemd/coredump と /nix/var/log/nix/drvs の中で --min-age 日 (既定 7 日) より古いファイル (sudo)。その分のクラッシュ (coredumpctl) とビルドログ (nix log) はたどれなくなる。journal は journald が上限つきで管理するので触れない。",
    },
    CategoryMeta {
        id: "system-gens",
        title: "システムの古い世代 (週次 GC を今すぐ)",
        group: CategoryGroup::Optional,
        sudo: true,
        unit: "世代",
        removes_paths: false,
        rule: "sudo で nix-gc.service を今すぐ動かす。modules/maintenance.nix の方針どおり、システムの世代を直近の分 (ブートメニューに出る 10 個) に減らし、古い世代と到達不能なストアパスを回収する。容量はその世代が抱えるストアパスの推定。",
    },
];

pub const EXEC_ORDER: &[&str] = &[
    "codex-staging",
    "stale-tmp",
    "app-cache",
    "steam-shaders",
    "dev-cache",
    "trash",
    "docker",
    "logs",
    "profile-gens",
    "system-gens",
    "nix-garbage",
];

pub fn find_category(id: &str) -> Option<&'static CategoryMeta> {
    CATEGORIES.iter().find(|c| c.id == id)
}

#[derive(Debug, Clone)]
pub struct Args {
    pub command: CommandMode,
    pub with_ids: BTreeSet<String>,
    pub only_ids: BTreeSet<String>,
    pub all: bool,
    pub min_age: f64,
    pub keep_generations: usize,
    pub details: bool,
    pub yes: bool,
    pub list: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseOutcome {
    Help(String),
    Error(String),
}

pub fn help_text() -> String {
    "\
usage: cleanup-temp [-h] [--with NAME[,NAME…]] [--only NAME[,NAME…]] [--all]
                    [--min-age DAYS] [--keep-generations N] [--details] [-y]
                    [--list]
                    [{report,clean}]

使われていない一時データを集計し、まとめて削除する。既定は集計だけ。

positional arguments:
  {report,clean}        report: 集計だけ (既定)。clean: 確認してから削除

options:
  -h, --help            show this help message and exit
  --with NAME[,NAME…]   要確認の対象を足す (profile-gens, docker, dev-cache, trash,
                        logs, system-gens)
  --only NAME[,NAME…]   指定した対象だけを扱う
  --all                 要確認の対象もすべて含める
  --min-age DAYS        stale-tmp と logs で古いとみなす日数 (既定 7)
  --keep-generations N  profile-gens で残す世代の数 (既定 10)
  --details             対象ごとの内訳 (大きい順) を出す
  -y, --yes             確認せずに削除する (clean のとき)
  --list                対象と判定の規則を出す

例: cleanup-temp / cleanup-temp clean / cleanup-temp clean --with profile-gens,docker / cleanup-temp --only codex-staging --details
"
    .to_string()
}

fn parse_names(text: &str) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    let mut unknown = BTreeSet::new();
    for part in text.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if find_category(trimmed).is_some() {
            names.insert(trimmed.to_string());
        } else {
            unknown.insert(trimmed.to_string());
        }
    }
    if !unknown.is_empty() {
        let joined: Vec<&str> = unknown.iter().map(String::as_str).collect();
        return Err(format!(
            "cleanup-temp: error: 知らない対象: {} (cleanup-temp --list で一覧)",
            joined.join(", ")
        ));
    }
    Ok(names)
}

pub fn parse_args(argv: &[&str]) -> Result<Args, ParseOutcome> {
    let mut command: Option<CommandMode> = None;
    let mut with_raw = String::new();
    let mut only_raw = String::new();
    let mut all = false;
    let mut min_age = 7.0_f64;
    let mut keep_generations = 10_usize;
    let mut details = false;
    let mut yes = false;
    let mut list = false;

    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i];
        if arg == "-h" || arg == "--help" {
            return Err(ParseOutcome::Help(help_text()));
        } else if arg == "--all" {
            all = true;
        } else if arg == "--details" {
            details = true;
        } else if arg == "-y" || arg == "--yes" {
            yes = true;
        } else if arg == "--list" {
            list = true;
        } else if arg == "--with" {
            i += 1;
            if i >= argv.len() {
                return Err(ParseOutcome::Error(
                    "cleanup-temp: error: argument --with: expected one argument".to_string(),
                ));
            }
            with_raw = argv[i].to_string();
        } else if let Some(val) = arg.strip_prefix("--with=") {
            with_raw = val.to_string();
        } else if arg == "--only" {
            i += 1;
            if i >= argv.len() {
                return Err(ParseOutcome::Error(
                    "cleanup-temp: error: argument --only: expected one argument".to_string(),
                ));
            }
            only_raw = argv[i].to_string();
        } else if let Some(val) = arg.strip_prefix("--only=") {
            only_raw = val.to_string();
        } else if arg == "--min-age" {
            i += 1;
            if i >= argv.len() {
                return Err(ParseOutcome::Error(
                    "cleanup-temp: error: argument --min-age: expected one argument".to_string(),
                ));
            }
            min_age = argv[i].parse::<f64>().map_err(|_| {
                ParseOutcome::Error(format!(
                    "cleanup-temp: error: argument --min-age: invalid float value: '{}'",
                    argv[i]
                ))
            })?;
        } else if let Some(val) = arg.strip_prefix("--min-age=") {
            min_age = val.parse::<f64>().map_err(|_| {
                ParseOutcome::Error(format!(
                    "cleanup-temp: error: argument --min-age: invalid float value: '{val}'"
                ))
            })?;
        } else if arg == "--keep-generations" {
            i += 1;
            if i >= argv.len() {
                return Err(ParseOutcome::Error(
                    "cleanup-temp: error: argument --keep-generations: expected one argument"
                        .to_string(),
                ));
            }
            keep_generations = argv[i].parse::<usize>().map_err(|_| {
                ParseOutcome::Error(format!(
                    "cleanup-temp: error: argument --keep-generations: invalid int value: '{}'",
                    argv[i]
                ))
            })?;
        } else if let Some(val) = arg.strip_prefix("--keep-generations=") {
            keep_generations = val.parse::<usize>().map_err(|_| {
                ParseOutcome::Error(format!(
                    "cleanup-temp: error: argument --keep-generations: invalid int value: '{val}'"
                ))
            })?;
        } else if arg.starts_with('-') {
            return Err(ParseOutcome::Error(format!(
                "cleanup-temp: error: unrecognized arguments: {arg}"
            )));
        } else {
            if command.is_some() {
                return Err(ParseOutcome::Error(format!(
                    "cleanup-temp: error: unrecognized arguments: {arg}"
                )));
            }
            command = Some(match arg {
                "report" => CommandMode::Report,
                "clean" => CommandMode::Clean,
                other => {
                    return Err(ParseOutcome::Error(format!(
                        "cleanup-temp: error: argument command: invalid choice: '{other}' (choose from report, clean)"
                    )));
                }
            });
        }
        i += 1;
    }

    let only_ids = parse_names(&only_raw).map_err(ParseOutcome::Error)?;
    let with_ids = parse_names(&with_raw).map_err(ParseOutcome::Error)?;

    if !min_age.is_finite() || min_age < 0.0 {
        return Err(ParseOutcome::Error(
            "cleanup-temp: error: --min-age は 0 以上".to_string(),
        ));
    }
    if keep_generations < 1 {
        return Err(ParseOutcome::Error(
            "cleanup-temp: error: --keep-generations は 1 以上".to_string(),
        ));
    }

    Ok(Args {
        command: command.unwrap_or(CommandMode::Report),
        with_ids,
        only_ids,
        all,
        min_age,
        keep_generations,
        details,
        yes,
        list,
    })
}

pub fn selection(args: &Args) -> Vec<&'static CategoryMeta> {
    CATEGORIES
        .iter()
        .filter(|c| {
            if !args.only_ids.is_empty() {
                args.only_ids.contains(c.id)
            } else if args.command == CommandMode::Report || args.all {
                true
            } else {
                c.group == CategoryGroup::Default || args.with_ids.contains(c.id)
            }
        })
        .collect()
}
