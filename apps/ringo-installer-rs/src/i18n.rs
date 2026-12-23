//! Bilingual UI strings (Japanese & English) for the Ringo terminal installer.

use crate::model::{
    BootMode, DiskLayout, InstallAnswers, InstallTargetMode, KeyboardLayout, Language,
    PartitionTable, PartitionTarget, SpModeChoice, UsernameError,
};

#[derive(Clone, Copy)]
pub struct Text {
    pub lang: Language,
}

impl Text {
    pub fn new(lang: Language) -> Self {
        Self { lang }
    }

    pub fn ja(&self) -> bool {
        self.lang == Language::Japanese
    }

    pub fn banner_subtitle(&self) -> &'static str {
        if self.ja() {
            "Ringo OS ターミナルインストーラー"
        } else {
            "Ringo OS Terminal Installer"
        }
    }

    pub fn nav_hint(&self) -> &'static str {
        if self.ja() {
            "↑/↓: 選択  Enter: 決定  数字キー: 直接選択  Esc/b: 戻る  Ctrl+C: 終了"
        } else {
            "↑/↓: Move  Enter: Select  1-9: Quick pick  Esc/b: Back  Ctrl+C: Exit"
        }
    }

    pub fn input_hint(&self) -> &'static str {
        if self.ja() {
            "入力して Enter で決定（空のまま Esc で戻る / Ctrl+C で終了）"
        } else {
            "Type and press Enter (Esc on empty line to go back / Ctrl+C to exit)"
        }
    }

    pub fn step_keyboard_title(&self) -> &'static str {
        if self.ja() {
            "キーボード配列を選択してください"
        } else {
            "Select Keyboard Layout"
        }
    }

    pub fn step_keyboard_desc(&self) -> &'static str {
        if self.ja() {
            "選択した配列はこのインストーラーとインストール後の Ringo の両方に即座に適用されます。"
        } else {
            "The selected layout applies immediately to this installer and to the installed Ringo system."
        }
    }

    pub fn kb_label(&self, kb: KeyboardLayout) -> &'static str {
        match (self.lang, kb) {
            (Language::Japanese, KeyboardLayout::Japanese) => "日本語 (JIS 106/109 配列) [jp]",
            (Language::Japanese, KeyboardLayout::English) => "英語 (US ANSI 104/105 配列) [us]",
            (Language::English, KeyboardLayout::Japanese) => "Japanese (JIS 106/109) [jp]",
            (Language::English, KeyboardLayout::English) => "English (US ANSI 104/105) [us]",
        }
    }

    pub fn step_timezone_title(&self) -> &'static str {
        if self.ja() {
            "タイムゾーンを選択してください"
        } else {
            "Select Timezone"
        }
    }

    pub fn step_timezone_desc(&self) -> &'static str {
        if self.ja() {
            "主要なタイムゾーンから選ぶか、「その他」で全 IANA タイムゾーンを検索できます。"
        } else {
            "Choose a common timezone or pick 'Search / Custom' to filter all IANA timezones."
        }
    }

    pub fn timezone_custom_option(&self) -> &'static str {
        if self.ja() {
            "その他 — タイムゾーンを検索・直接入力する..."
        } else {
            "Other — Search or enter an IANA timezone..."
        }
    }

    pub fn timezone_search_prompt(&self) -> &'static str {
        if self.ja() {
            "検索語または IANA 名 (例: Tokyo, New_York, UTC)"
        } else {
            "Filter or IANA timezone (e.g. Tokyo, New_York, UTC)"
        }
    }

    pub fn timezone_not_found(&self) -> &'static str {
        if self.ja() {
            "一致するタイムゾーンが見つかりません。もう一度入力してください。"
        } else {
            "No matching timezone found. Please try again."
        }
    }

    pub fn step_region_title(&self) -> &'static str {
        if self.ja() {
            "地域を選択してください"
        } else {
            "Select Region"
        }
    }

    pub fn step_region_desc(&self) -> &'static str {
        if self.ja() {
            "日付・通貨・単位の書式 (LC_*) および時刻同期 (NTP) サーバーに使用されます。"
        } else {
            "Used for regional date, currency, measurement formats (LC_*) and NTP servers."
        }
    }

    pub fn step_user_title(&self) -> &'static str {
        if self.ja() {
            "ユーザー名を入力してください"
        } else {
            "Enter Username"
        }
    }

    pub fn step_user_desc(&self) -> &'static str {
        if self.ja() {
            "普段ログインして使用する一般アカウント名です（小文字英数字・_・-、先頭は小文字または _）。"
        } else {
            "Primary login username (lowercase letters, digits, '_', '-'; must start with a letter or '_')."
        }
    }

    pub fn prompt_username(&self) -> &'static str {
        if self.ja() { "ユーザー名" } else { "Username" }
    }

    pub fn username_error(&self, err: &UsernameError) -> &'static str {
        match (self.lang, err) {
            (Language::Japanese, UsernameError::Empty) => "ユーザー名を入力してください。",
            (Language::Japanese, UsernameError::TooLong) => "32 文字以内で入力してください。",
            (Language::Japanese, UsernameError::InvalidChars) => {
                "先頭は小文字英字または _、2 文字目以降は小文字英数字・_・- のみ使用できます。"
            }
            (Language::Japanese, UsernameError::Reserved) => {
                "この名前はシステム予約済みのため使用できません。"
            }
            (Language::Japanese, UsernameError::SameAsUser) => {
                "一般ユーザーと同じ名前です。別アカウントにする場合は別の名前を入力してください。"
            }
            (Language::English, UsernameError::Empty) => "Username cannot be empty.",
            (Language::English, UsernameError::TooLong) => "Username must be at most 32 characters.",
            (Language::English, UsernameError::InvalidChars) => {
                "Use lowercase letters, digits, '_', '-'; must start with a lowercase letter or '_'."
            }
            (Language::English, UsernameError::Reserved) => {
                "This username is reserved by the system."
            }
            (Language::English, UsernameError::SameAsUser) => {
                "Administrator name matches the primary user. Enter a different name."
            }
        }
    }

    pub fn step_admin_mode_title(&self) -> &'static str {
        if self.ja() {
            "管理者アカウントの設定"
        } else {
            "Administrator Account Setup"
        }
    }

    pub fn step_admin_mode_desc(&self, user: &str) -> String {
        if self.ja() {
            format!(
                "ユーザー「{user}」を管理者（sudo 権限あり）として使用しますか？\nユーザー＝管理者の場合、別の管理者名の入力は不要です。"
            )
        } else {
            format!(
                "Use '{user}' as the system administrator (sudo privileges)?\nIf user = administrator, no separate administrator name is needed."
            )
        }
    }

    pub fn admin_same_option(&self, user: &str) -> String {
        if self.ja() {
            format!("はい — 「{user}」を管理者にする（推奨・管理者名の入力不要）")
        } else {
            format!("Yes — Use '{user}' as administrator (Recommended, no separate admin name)")
        }
    }

    pub fn admin_separate_option(&self) -> &'static str {
        if self.ja() {
            "いいえ — 一般ユーザーと管理者を別のアカウントに分ける"
        } else {
            "No — Create a separate administrator account"
        }
    }

    pub fn step_user_password_title(&self, user: &str) -> String {
        if self.ja() {
            format!("一般ユーザー「{user}」のログインパスワード")
        } else {
            format!("Login Password for Standard User '{user}'")
        }
    }

    pub fn step_admin_name_title(&self) -> &'static str {
        if self.ja() {
            "管理者名を入力してください"
        } else {
            "Enter Administrator Name"
        }
    }

    pub fn step_admin_name_desc(&self) -> &'static str {
        if self.ja() {
            "管理者アカウント名を入力します（例: admin。root のみ使う場合は root と入力）。"
        } else {
            "Enter the administrator username (e.g. admin, or 'root' to use only the root account)."
        }
    }

    pub fn prompt_admin_name(&self) -> &'static str {
        if self.ja() { "管理者名" } else { "Administrator name" }
    }

    pub fn step_admin_password_title(&self, admin: &str, same_as_user: bool) -> String {
        if self.ja() {
            if same_as_user {
                format!("管理者パスワードを設定してください（ユーザー「{admin}」兼用）")
            } else {
                format!("管理者「{admin}」のパスワードを設定してください")
            }
        } else if same_as_user {
            format!("Set Administrator Password (also login password for '{admin}')")
        } else {
            format!("Set Administrator Password for '{admin}'")
        }
    }

    pub fn prompt_password(&self) -> &'static str {
        if self.ja() { "パスワード" } else { "Password" }
    }

    pub fn prompt_password_confirm(&self) -> &'static str {
        if self.ja() {
            "パスワード（確認のため再入力）"
        } else {
            "Confirm password"
        }
    }

    pub fn password_empty(&self) -> &'static str {
        if self.ja() {
            "パスワードは空にできません。"
        } else {
            "Password cannot be empty."
        }
    }

    pub fn password_mismatch(&self) -> &'static str {
        if self.ja() {
            "パスワードが一致しません。もう一度入力してください。"
        } else {
            "Passwords do not match. Please try again."
        }
    }

    pub fn step_sp_mode_title(&self) -> &'static str {
        if self.ja() {
            "SPモード設定を選択してください"
        } else {
            "Select SP Mode Profile"
        }
    }

    pub fn step_sp_mode_desc(&self, detected_gpu: Option<&str>) -> String {
        let base = if self.ja() {
            "初期インストールアプリおよびハードウェア最適化は、ここで選ぶ SPモード設定に従います。"
        } else {
            "Initial installed applications and hardware optimizations follow your SP Mode selection."
        };
        match detected_gpu {
            Some(gpu) => {
                if self.ja() {
                    format!("{base}\n検出された GPU: {gpu}")
                } else {
                    format!("{base}\nDetected GPU: {gpu}")
                }
            }
            None => base.to_string(),
        }
    }

    pub fn sp_option_label(&self, sp: SpModeChoice) -> (&'static str, &'static str) {
        match (self.lang, sp) {
            (Language::Japanese, SpModeChoice::None) => (
                "無し（Ringo 標準 8 GB プロファイル）",
                "軽量・省メモリ構成。Ringo 標準アプリ + 基本 Flatpak 7 種（オフライン完結可能）",
            ),
            (Language::Japanese, SpModeChoice::Intel) => (
                "Intel（SPモード: Intel GPU 構成）",
                "Intel GPU (iHD/OpenCL/GuC)・thermald・VirGL 仮想化・制作/開発/ゲーム/AI 全 SP アプリ群",
            ),
            (Language::Japanese, SpModeChoice::Amd) => (
                "AMD（SPモード: AMD GPU 構成）",
                "AMD Radeon (amdgpu/ROCm OpenCL/LACT/Overdrive)・VirGL 仮想化・制作/開発/ゲーム/AI 全 SP アプリ群",
            ),
            (Language::Japanese, SpModeChoice::Nvidia) => (
                "NVIDIA（SPモード: NVIDIA GPU 構成）",
                "NVIDIA GeForce/RTX (Open Kernel/電源管理/nvtop)・VirGL 仮想化・制作/開発/ゲーム/AI 全 SP アプリ群",
            ),
            (Language::English, SpModeChoice::None) => (
                "None (Ringo Standard 8 GB Profile)",
                "Lightweight profile: Ringo core apps + 7 base Flatpaks (100% offline installable)",
            ),
            (Language::English, SpModeChoice::Intel) => (
                "Intel (SP Mode: Intel GPU Profile)",
                "Intel GPU (iHD/OpenCL/GuC), thermald, VirGL VMs + full SP creative/dev/gaming/AI app suite",
            ),
            (Language::English, SpModeChoice::Amd) => (
                "AMD (SP Mode: AMD GPU Profile)",
                "AMD Radeon (amdgpu/ROCm OpenCL/LACT/Overdrive), VirGL VMs + full SP creative/dev/gaming/AI app suite",
            ),
            (Language::English, SpModeChoice::Nvidia) => (
                "NVIDIA (SP Mode: NVIDIA GPU Profile)",
                "NVIDIA GeForce/RTX (Open Kernel/PM/nvtop), VirGL VMs + full SP creative/dev/gaming/AI app suite",
            ),
        }
    }

    pub fn sp_short_name(&self, sp: SpModeChoice) -> &'static str {
        match (self.lang, sp) {
            (Language::Japanese, SpModeChoice::None) => "無し (標準 8 GB)",
            (Language::Japanese, SpModeChoice::Intel) => "Intel (SPモード)",
            (Language::Japanese, SpModeChoice::Amd) => "AMD (SPモード)",
            (Language::Japanese, SpModeChoice::Nvidia) => "NVIDIA (SPモード)",
            (Language::English, SpModeChoice::None) => "None (Standard 8 GB)",
            (Language::English, SpModeChoice::Intel) => "Intel (SP Mode)",
            (Language::English, SpModeChoice::Amd) => "AMD (SP Mode)",
            (Language::English, SpModeChoice::Nvidia) => "NVIDIA (SP Mode)",
        }
    }

    pub fn initial_apps_summary(&self, sp: SpModeChoice) -> &'static str {
        match (self.lang, sp) {
            (Language::Japanese, SpModeChoice::None) => {
                "Ringo 標準アプリ群 + 基本 Flatpak 7 種 (Chrome / LibreOffice / VLC 等)"
            }
            (Language::Japanese, _) => {
                "Ringo 標準アプリ + SP ツール (Steam/VM/AI/冷却) + SP Flatpak 全 35 種"
            }
            (Language::English, SpModeChoice::None) => {
                "Ringo core apps + 7 base Flatpaks (Chrome / LibreOffice / VLC, etc.)"
            }
            (Language::English, _) => {
                "Ringo core apps + SP tools (Steam/VM/AI/Cooling) + all 35 SP Flatpaks"
            }
        }
    }

    pub fn step_disk_title(&self) -> &'static str {
        if self.ja() {
            "インストール先ディスクを選択してください"
        } else {
            "Select Installation Target Disk"
        }
    }

    pub fn step_disk_desc(&self) -> &'static str {
        if self.ja() {
            "インストール先ディスクを選択してください。既存データがある場合は次の画面で「空きパーティションへデュアルブート導入」または「ディスク消去」を選べます（起動用 USB は除外済み）。"
        } else {
            "Select the target disk. If existing data is found, you can choose dual-boot on a free partition or erase the disk on the next screen (live USB excluded)."
        }
    }

    pub fn step_disk_mode_title(&self) -> &'static str {
        if self.ja() {
            "既存データを検出しました — インストール方式を選択"
        } else {
            "Existing Data Detected — Choose Installation Mode"
        }
    }

    pub fn step_disk_mode_desc(&self, layout: &DiskLayout) -> String {
        let overview = layout.detailed_overview(self.ja());
        if self.ja() {
            format!(
                "ディスク {} ({}) に既存のパーティションまたはデータがあります:\n{}\n\n既存の OS・データを残してデュアルブート導入するか、ディスク全体を消去するか選択してください。",
                layout.disk.path,
                layout.disk.size_human(),
                overview
            )
        } else {
            format!(
                "Existing partitions or data were found on {} ({}):\n{}\n\nChoose whether to dual-boot using a free partition / unallocated space, or erase the entire disk.",
                layout.disk.path,
                layout.disk.size_human(),
                overview
            )
        }
    }

    pub fn mode_free_partition_option(&self) -> (&'static str, &'static str) {
        if self.ja() {
            (
                "空きパーティション / 空き領域を選んでインストール（デュアルブート対応）",
                "既存の OS・データを保持し、GRUB2 + os-prober でデュアルブート起動メニューを構成します",
            )
        } else {
            (
                "Install into a free partition / unallocated space (Dual-Boot)",
                "Preserves existing OS and data; configures GRUB2 + os-prober for a dual-boot menu",
            )
        }
    }

    pub fn mode_erase_disk_option(&self, disk: &str) -> (String, String) {
        if self.ja() {
            (
                "ディスク全体を消去してインストール（単独 OS）".to_string(),
                format!("⚠ {disk} のすべてのパーティションとデータを完全に消去します"),
            )
        } else {
            (
                "Erase entire disk and install (Single OS)".to_string(),
                format!("⚠ Permanently erases ALL partitions and data on {disk}"),
            )
        }
    }

    pub fn step_partition_title(&self) -> &'static str {
        if self.ja() {
            "インストール先の空きパーティション / 未割り当て領域を選択"
        } else {
            "Select Free Partition or Unallocated Space (Dual-Boot)"
        }
    }

    pub fn step_partition_desc(&self, disk: &str, esp_note: &str) -> String {
        if self.ja() {
            format!(
                "ディスク {disk} 上で Ringo OS を導入する空き領域またはパーティションを選択してください（最低 16 GiB 必要）。\n選択した領域以外は一切変更しません。{esp_note}"
            )
        } else {
            format!(
                "Choose the unallocated space or partition on {disk} for Ringo OS (minimum 16 GiB required).\nAll other partitions remain untouched.{esp_note}"
            )
        }
    }

    pub fn no_free_targets_desc(
        &self,
        boot_mode: BootMode,
        has_esp: bool,
        layout: &DiskLayout,
    ) -> String {
        let mut reasons = Vec::new();
        if boot_mode == BootMode::Uefi && !has_esp && layout.table != PartitionTable::Gpt {
            reasons.push(if self.ja() {
                "• UEFI モードで MBR ディスクへデュアルブートするには既存の EFI パーティションが必要です（既存 OS と同じブート方式で起動するか、GPT 変換してください）。"
            } else {
                "• UEFI dual-boot on an MBR disk requires an existing EFI System Partition (boot the installer in the same mode as the existing OS, or use GPT)."
            });
        } else if boot_mode == BootMode::Uefi && !has_esp {
            reasons.push(if self.ja() {
                "• 既存の EFI システムパーティションが見つかりません。GPT ディスク上に 16.5 GiB 以上の未割り当て領域が必要です。"
            } else {
                "• No existing EFI System Partition was found. At least 16.5 GiB of unallocated space on GPT is needed to create one."
            });
        } else if boot_mode == BootMode::Bios
            && layout.table == PartitionTable::Gpt
            && !layout.partitions.iter().any(|p| p.is_bios_grub)
        {
            reasons.push(if self.ja() {
                "• Legacy BIOS モードで GPT ディスクへ導入するには、16 GiB 以上の未割り当て領域（BIOS Boot パーティション作成用）が必要です。"
            } else {
                "• Legacy BIOS on GPT requires at least 16 GiB of unallocated space (to create a 1 MiB BIOS Boot partition), or boot in UEFI mode."
            });
        } else if layout.table == PartitionTable::Mbr && layout.mbr_primary_count >= 4 {
            reasons.push(if self.ja() {
                "• MBR ディスクのプライマリパーティション数が上限 (4) に達しているため、未割り当て領域に新規作成できません。"
            } else {
                "• This MBR disk already has 4 primary partitions (MBR hardware limit) and cannot create another primary partition."
            });
        } else {
            reasons.push(if self.ja() {
                "• 16 GiB 以上の利用可能な空きパーティションまたは未割り当て領域が見つかりません。"
            } else {
                "• No eligible free partition or unallocated space of at least 16 GiB was found."
            });
        }
        let hint = if self.ja() {
            "既存の OS 側（Windows のディスクの管理や GParted 等）でパーティションを縮小して 16 GiB 以上（推奨 30 GiB 以上）の空き領域を作成してから再実行するか、「ディスク全体を消去」または別ディスクを選択してください。"
        } else {
            "Shrink an existing partition from your current OS (e.g. Windows Disk Management or GParted) to leave at least 16 GiB (30 GiB+ recommended), or choose 'Erase entire disk' / another disk."
        };
        format!("{}\n\n{hint}", reasons.join("\n"))
    }

    pub fn step_esp_title(&self) -> &'static str {
        if self.ja() {
            "共有する EFI システムパーティション (ESP) を選択"
        } else {
            "Select Existing EFI System Partition (ESP) to Share"
        }
    }

    pub fn step_esp_desc(&self) -> &'static str {
        if self.ja() {
            "複数の EFI パーティションが検出されました。Ringo の GRUB ブートローダーを配置する ESP を選んでください（既存 OS のブートファイルは削除・フォーマットされません）。"
        } else {
            "Multiple EFI System Partitions were found. Choose which ESP to mount at /boot/efi for GRUB (existing OS bootloaders will NOT be formatted or erased)."
        }
    }

    pub fn no_disks_found(&self) -> &'static str {
        if self.ja() {
            "インストール可能なディスクが見つかりません。接続を確認して再スキャンしてください。"
        } else {
            "No installable disks found. Check connections and rescan."
        }
    }

    pub fn step_network_title(&self) -> &'static str {
        if self.ja() {
            "ネットワーク接続の確認（SPモード用）"
        } else {
            "Network Connection Required for SP Mode"
        }
    }

    pub fn step_network_desc(&self) -> &'static str {
        if self.ja() {
            "SPモードの追加パッケージ（Steam・仮想化・開発・制作ツール等）を取得するため、インターネット接続が必要です。"
        } else {
            "An internet connection is needed to fetch upstream SP Mode packages (Steam, VMs, dev/creative tools)."
        }
    }

    pub fn step_confirm_title(&self) -> &'static str {
        if self.ja() {
            "インストール内容の確認"
        } else {
            "Review Installation Settings"
        }
    }

    pub fn confirm_warning_for(&self, answers: &InstallAnswers) -> String {
        let disk = answers
            .target_disk
            .as_ref()
            .map(|d| d.path.as_str())
            .unwrap_or("");
        match &answers.install_mode {
            InstallTargetMode::EraseDisk => {
                if self.ja() {
                    format!(
                        "最終確認: ディスク {disk} の全データを消去してインストールを開始するには「INSTALL」と入力してください（キャンセルは空で Enter）"
                    )
                } else {
                    format!(
                        "Final confirmation: Type 'INSTALL' to erase ALL data on {disk} and start installation (empty Enter to cancel)"
                    )
                }
            }
            InstallTargetMode::FreePartition { target, .. } => match target {
                PartitionTarget::ExistingPartition(p) => {
                    if self.ja() {
                        format!(
                            "最終確認: パーティション {} ({}) のみを初期化し、他のパーティション・既存 OS を保持したままデュアルブート導入を開始するには「INSTALL」と入力してください（キャンセルは空で Enter）",
                            p.path,
                            p.size_human()
                        )
                    } else {
                        format!(
                            "Final confirmation: Type 'INSTALL' to format ONLY {} ({}) and install Ringo for dual-boot while preserving all other partitions (empty Enter to cancel)",
                            p.path,
                            p.size_human()
                        )
                    }
                }
                PartitionTarget::UnallocatedSpace(r) => {
                    if self.ja() {
                        format!(
                            "最終確認: {} の未割り当て領域 ({}) に新規パーティションを作成し、既存の OS・データを保持したままデュアルブート導入を開始するには「INSTALL」と入力してください（キャンセルは空で Enter）",
                            r.disk_path,
                            r.size_human()
                        )
                    } else {
                        format!(
                            "Final confirmation: Type 'INSTALL' to create a new Ringo partition in unallocated space ({}) on {} for dual-boot while preserving existing OS/data (empty Enter to cancel)",
                            r.size_human(),
                            r.disk_path
                        )
                    }
                }
            },
        }
    }
}
