//! AI 共有記憶 (`agent-memory-manager`) の「保存先・読み込み」設定ページ。

use adw::prelude::*;
use app_common::{make_box, make_label};

use crate::window::make_settings_section_header;

pub(crate) struct StoragePageWidgets {
    // Section 1: 記憶の保存先ディレクトリ
    pub current_dir_label: gtk::Label,
    pub status_badge: gtk::Label,
    pub counts_label: gtk::Label,
    pub env_override_label: gtk::Label,
    pub change_dir_btn: gtk::Button,
    pub reset_dir_btn: gtk::Button,
    pub open_dir_btn: gtk::Button,
    pub cache_caption_label: gtk::Label,
    pub config_caption_label: gtk::Label,

    // Section 2: 既存 AI エージェント記憶を共有ノートへ取り込む
    pub import_local_btn: gtk::Button,
    pub import_dir_btn: gtk::Button,
    pub import_summary_label: gtk::Label,

    // Section 3: 外部・カスタム記憶ディレクトリの登録
    pub add_source_btn: gtk::Button,
    pub custom_sources_box: gtk::Box,
}

pub(crate) fn build_storage_page() -> (gtk::Widget, StoragePageWidgets) {
    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    sc.add_css_class("mm-settings-scroll");

    let clamp = adw::Clamp::builder()
        .maximum_size(920)
        .tightening_threshold(620)
        .build();
    let page = make_box(true, 20, "mm-settings-page");
    clamp.set_child(Some(&page));
    sc.set_child(Some(&clamp));

    // ---- Section 1: 記憶の保存先ディレクトリ ----
    let sec1 = make_box(true, 8, "");
    let sec1_hdr = make_settings_section_header("共有記憶の保存先ディレクトリ");
    let open_dir_btn = gtk::Button::with_label("フォルダを開く");
    open_dir_btn.add_css_class("mm-action");
    sec1_hdr.append(&open_dir_btn);
    let reset_dir_btn = gtk::Button::with_label("既定に戻す");
    reset_dir_btn.add_css_class("mm-action");
    sec1_hdr.append(&reset_dir_btn);
    let change_dir_btn = gtk::Button::with_label("保存先を変更…");
    change_dir_btn.add_css_class("mm-primary");
    sec1_hdr.append(&change_dir_btn);
    sec1.append(&sec1_hdr);

    let dir_grp = make_box(true, 0, "mm-settings-group");
    let dir_row = make_box(false, 12, "mm-settings-row");
    let dir_left = make_box(true, 4, "");
    dir_left.set_hexpand(true);
    dir_left.set_valign(gtk::Align::Center);

    let title_row = make_box(false, 8, "");
    title_row.append(&make_label(
        "現在の保存ディレクトリ (notes / history / trash / backups / config)",
        "mm-settings-row-title",
        false,
        false,
        true,
    ));
    let status_badge = make_label("既定", "mm-badge", false, false, false);
    title_row.append(&status_badge);
    dir_left.append(&title_row);

    let current_dir_label = make_label("—", "mm-mono", true, true, false);
    dir_left.append(&current_dir_label);

    let counts_label = make_label(
        "共有ノート 0 件 · 変更履歴 0 件 · ゴミ箱 0 件 · バックアップ 0 件",
        "mm-muted",
        true,
        false,
        false,
    );
    dir_left.append(&counts_label);

    let env_override_label = make_label(
        "注意: 環境変数 AGENT_MEMORY_HOME が設定されているため、変更した設定はこのプロセスの後に起動したセッションから有効になります。",
        "mm-badge warn",
        true,
        false,
        false,
    );
    env_override_label.set_visible(false);
    dir_left.append(&env_override_label);

    dir_row.append(&dir_left);
    dir_grp.append(&dir_row);
    sec1.append(&dir_grp);

    let cache_caption_label = make_label(
        "検索索引 (index.sqlite) と自動想起ログは SQLite WAL 破損を防ぐためローカルキャッシュに保持されます。",
        "mm-settings-caption mm-mono",
        true,
        true,
        false,
    );
    sec1.append(&cache_caption_label);

    let config_caption_label = make_label(
        "保存先設定ファイル (~/.config/agent-memory/storage.json) は Claude Code・Codex・OpenCode・Antigravity・ウィジェットへ共通反映されます。",
        "mm-settings-caption mm-mono",
        true,
        true,
        false,
    );
    sec1.append(&config_caption_label);
    page.append(&sec1);

    // ---- Section 2: AI エージェントの既存記憶を共有ノートへ取り込む ----
    let sec2 = make_box(true, 8, "");
    let sec2_hdr = make_settings_section_header("AI エージェントの既存記憶を共有ノートへ一括取り込み");
    let import_dir_btn = gtk::Button::with_label("フォルダを指定して取込…");
    import_dir_btn.add_css_class("mm-action");
    sec2_hdr.append(&import_dir_btn);
    let import_local_btn = gtk::Button::with_label("この PC の AI 記憶を取込…");
    import_local_btn.add_css_class("mm-primary");
    sec2_hdr.append(&import_local_btn);
    sec2.append(&sec2_hdr);

    let imp_grp = make_box(true, 0, "mm-settings-group");
    let imp_row = make_box(false, 12, "mm-settings-row");
    let imp_left = make_box(true, 3, "");
    imp_left.set_hexpand(true);
    imp_left.set_valign(gtk::Align::Center);
    imp_left.append(&make_label(
        "既存記憶のスキャンとプレビュー取り込み",
        "mm-settings-row-title",
        false,
        false,
        true,
    ));
    let import_summary_label = make_label(
        "Claude Code・Codex・OpenCode・Antigravity や外部フォルダの記憶を確認し、選択した項目を共有ノート (notes/*.md) へ取り込みます。",
        "mm-muted",
        true,
        false,
        false,
    );
    imp_left.append(&import_summary_label);
    imp_row.append(&imp_left);
    imp_grp.append(&imp_row);
    sec2.append(&imp_grp);

    sec2.append(&make_label(
        "取り込み時に秘密情報（API キー・トークン等）は自動で伏せ字化またはスキップされ、既存ノートとの重複処理（スキップ／上書き／別名追加）を選べます。",
        "mm-settings-caption",
        true,
        false,
        false,
    ));
    page.append(&sec2);

    // ---- Section 3: 外部・カスタム記憶ディレクトリの読み込み登録 ----
    let sec3 = make_box(true, 8, "");
    let sec3_hdr = make_settings_section_header("外部・カスタム記憶ディレクトリの読み込み登録");
    let add_source_btn = gtk::Button::with_label("ディレクトリを追加…");
    add_source_btn.add_css_class("mm-primary");
    sec3_hdr.append(&add_source_btn);
    sec3.append(&sec3_hdr);

    let custom_grp = make_box(true, 0, "mm-settings-group");
    let custom_sources_box = make_box(true, 0, "");
    custom_grp.append(&custom_sources_box);
    sec3.append(&custom_grp);

    sec3.append(&make_label(
        "別 PC の .claude / .codex / .gemini / opencode.db や Cursor (.cursor/rules)・Windsurf・Cline・Obsidian 等のフォルダを登録すると、ファイルを複製せずに横断検索・グラフ・MCP から直接参照できます。",
        "mm-settings-caption",
        true,
        false,
        false,
    ));
    page.append(&sec3);

    (
        sc.upcast(),
        StoragePageWidgets {
            current_dir_label,
            status_badge,
            counts_label,
            env_override_label,
            change_dir_btn,
            reset_dir_btn,
            open_dir_btn,
            cache_caption_label,
            config_caption_label,
            import_local_btn,
            import_dir_btn,
            import_summary_label,
            add_source_btn,
            custom_sources_box,
        },
    )
}
