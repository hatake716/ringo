//! Bilingual UI strings (Japanese & English) for the Ringo terminal installer.

use crate::model::{
    BootMode, DiskLayout, InstallAnswers, InstallTargetMode, KeyboardLayout, Language,
    PartitionTable, PartitionTarget, UsernameError,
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
            "↑/↓・PgUp/PgDn: 選択  Enter: 決定  数字: 直接選択  Esc/b: 戻る  Ctrl+C: 終了"
        } else {
            "↑/↓ PgUp/PgDn: Move  Enter: Select  1-9: Pick  Esc/b: Back  Ctrl+C: Exit"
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

    pub fn step_network_title(&self) -> &'static str {
        if self.ja() {
            "ネットワーク接続の確認（インターネット / Wi-Fi）"
        } else {
            "Network Connection (Internet / Wi-Fi)"
        }
    }

    pub fn step_network_desc(&self, connected: bool, has_override: bool) -> &'static str {
        if has_override {
            if self.ja() {
                "ローカル Flake 上書きモードが有効です。必要に応じてネットワークを設定するか、このまま次へ進んでください。"
            } else {
                "Local Flake override mode is active. Configure networking if needed or continue directly."
            }
        } else if connected {
            if self.ja() {
                "✓ インターネット接続（cache.nixos.org / Ringo バイナリキャッシュ到達）を確認しました。\nこのまま次へ進むか、別の Wi-Fi ネットワークへ切り替えることができます。"
            } else {
                "✓ Internet connectivity verified (cache.nixos.org and Ringo binary cache reachable).\nContinue to the next step or switch Wi-Fi if needed."
            }
        } else if self.ja() {
            "⚠ インターネット未接続です。このネットインストーラーは最新の Ringo OS をオンライン取得して SSD へ導入するため、有線 LAN または Wi-Fi 接続が必要です。"
        } else {
            "⚠ No internet connection detected. This netinstall media downloads Ringo OS online directly to your SSD; connect Ethernet or join Wi-Fi."
        }
    }

    pub fn net_continue_option(&self) -> &'static str {
        if self.ja() {
            "接続済み — 次へ進む"
        } else {
            "Connected — Continue to next step"
        }
    }

    pub fn net_wifi_scan_option(&self) -> &'static str {
        if self.ja() {
            "Wi-Fi ネットワークをスキャンして接続する"
        } else {
            "Scan and connect to a Wi-Fi network"
        }
    }

    pub fn net_recheck_option(&self) -> &'static str {
        if self.ja() {
            "接続を再確認する（有線 LAN ケーブルを接続した場合など）"
        } else {
            "Re-check internet connection (e.g. after plugging in Ethernet)"
        }
    }

    pub fn net_nmtui_option(&self) -> &'static str {
        if self.ja() {
            "高度なネットワーク設定を開く (nmtui)"
        } else {
            "Open advanced network manager (nmtui)"
        }
    }

    pub fn net_wifi_list_title(&self) -> &'static str {
        if self.ja() {
            "接続する Wi-Fi (SSID) を選択してください"
        } else {
            "Select Wi-Fi Network (SSID)"
        }
    }

    pub fn net_wifi_list_desc(&self) -> &'static str {
        if self.ja() {
            "接続したいアクセスポイントを選ぶか、非公開 SSID を手動で入力してください。"
        } else {
            "Choose an available Wi-Fi access point or enter a hidden SSID manually."
        }
    }

    pub fn net_wifi_no_networks(&self) -> &'static str {
        if self.ja() {
            "周囲の Wi-Fi が見つかりませんでした。非公開 SSID を入力するか、再スキャン / nmtui を試してください。"
        } else {
            "No Wi-Fi networks found. Try entering a hidden SSID, rescanning, or opening nmtui."
        }
    }

    pub fn net_wifi_hidden_option(&self) -> &'static str {
        if self.ja() {
            "非公開ネットワーク (SSID を手入力する)..."
        } else {
            "Hidden network (enter SSID manually)..."
        }
    }

    pub fn net_wifi_rescan_option(&self) -> &'static str {
        if self.ja() {
            "Wi-Fi を再スキャンする"
        } else {
            "Rescan Wi-Fi networks"
        }
    }

    pub fn net_wifi_ssid_title(&self) -> &'static str {
        if self.ja() {
            "非公開 Wi-Fi の SSID を入力してください"
        } else {
            "Enter Hidden Wi-Fi SSID"
        }
    }

    pub fn net_wifi_ssid_prompt(&self) -> &'static str {
        if self.ja() { "Wi-Fi ネットワーク名 (SSID)" } else { "Wi-Fi network name (SSID)" }
    }

    pub fn net_wifi_ssid_empty(&self) -> &'static str {
        if self.ja() { "SSID を入力してください。" } else { "SSID cannot be empty." }
    }

    pub fn net_wifi_pass_title(&self, ssid: &str) -> String {
        if self.ja() {
            format!("Wi-Fi「{ssid}」のパスワード")
        } else {
            format!("Password for Wi-Fi '{ssid}'")
        }
    }

    pub fn net_wifi_pass_desc(&self) -> &'static str {
        if self.ja() {
            "WPA/WPA2/WPA3 パスフレーズを入力してください（パスワードなしのオープン Wi-Fi の場合は空のまま Enter）。"
        } else {
            "Enter WPA/WPA2/WPA3 passphrase (press Enter with empty input for open Wi-Fi)."
        }
    }

    pub fn net_wifi_connecting(&self, ssid: &str) -> String {
        if self.ja() {
            format!("Wi-Fi「{ssid}」へ接続し、バイナリキャッシュへの到達を確認しています...")
        } else {
            format!("Connecting to Wi-Fi '{ssid}' and checking binary cache reachability...")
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

    pub fn sp_mode_summary(&self) -> &'static str {
        if self.ja() {
            "標準構成で導入（起動後にシステム設定「Ringo SPモード」の AI プロンプトで拡張）"
        } else {
            "Standard base (extend after boot via AI prompts in System Settings -> Ringo SP Mode)"
        }
    }

    pub fn install_method_summary(&self) -> &'static str {
        if self.ja() {
            "ネットワーク導入 (github:hatake716/ringo/stable ・ SSD へ直接キャッシュ取得)"
        } else {
            "Network install (github:hatake716/ringo/stable -> direct to SSD store)"
        }
    }

    pub fn kernel_summary(&self) -> &'static str {
        "Ringo Linux 7.4 v4 (linux-ringo / ThinLTO / Rust BORE-RS+GPU-RS+POWER-RS+IO+NTSYNC / x86-64-v3)"
    }

    pub fn initial_apps_summary(&self) -> &'static str {
        if self.ja() {
            "Ringo 標準アプリ + Chromium・機能追加版 VSCodium（Ringo テーマ連携・日本語化・AI/Nix プラグイン入り）・AI エージェント 6 種・Web アプリ 5 種 + 基本 Flatpak 9 種"
        } else {
            "Ringo core apps + Chromium, enhanced VSCodium (Ringo theme sync, Japanese, AI/Nix plugins), 6 AI agents, 5 Web apps + 9 base Flatpaks"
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
                "• 既存の EFI システムパーティションが見つかりません。GPT ディスク上に 17 GiB 以上の未割り当て領域が必要です。"
            } else {
                "• No existing EFI System Partition was found. At least 17 GiB of unallocated space on GPT is needed to create one."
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
