use std::borrow::Cow;

use crate::entry::format_size;

fn locale_value_is_japanese(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.to_ascii_lowercase().starts_with("ja")
}

/// Detects Japanese locale preference from POSIX/GLib environment variables.
///
/// Precedence follows POSIX (`LC_ALL`, `LC_MESSAGES`, `LANGUAGE`, `LANG`), skipping
/// empty values.
pub fn uses_japanese() -> bool {
    detect_japanese_from_env(|key| std::env::var(key).ok())
}

pub(crate) fn detect_japanese_from_env<F>(get_env: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    for var in ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
        let Some(val) = get_env(var) else {
            continue;
        };
        let trimmed = val.trim();
        if trimmed.is_empty() {
            continue;
        }
        if var == "LANGUAGE" {
            for choice in trimmed.split(':') {
                let code = choice
                    .split(['.', '_', '@', '-'])
                    .next()
                    .unwrap_or("")
                    .trim();
                if code.is_empty() {
                    continue;
                }
                if code.eq_ignore_ascii_case("ja") {
                    return true;
                }
                if matches!(
                    code.to_ascii_lowercase().as_str(),
                    "c" | "posix" | "en" | "fr" | "es" | "it" | "zh" | "de" | "ko"
                ) {
                    return false;
                }
            }
            return false;
        }
        return locale_value_is_japanese(trimmed);
    }
    false
}

/// Translates `key` using the current process locale.
pub fn tr(key: &str) -> Cow<'static, str> {
    tr_with_lang(uses_japanese(), key)
}

/// Translates `key` into Japanese when `ja` is `true`, otherwise returns `key`.
pub fn tr_with_lang(ja: bool, key: &str) -> Cow<'static, str> {
    if !ja {
        return Cow::Owned(key.to_string());
    }
    match lookup_ja(key) {
        Some(translated) => Cow::Borrowed(translated),
        None => Cow::Owned(key.to_string()),
    }
}

/// Formats an item count for the status bar (`"1 item"` / `"12 items"` / `"12 項目"`).
pub fn format_item_count(count: usize) -> String {
    format_item_count_with_lang(uses_japanese(), count)
}

pub(crate) fn format_item_count_with_lang(ja: bool, count: usize) -> String {
    if ja {
        format!("{count} 項目")
    } else if count == 1 {
        "1 item".to_string()
    } else {
        format!("{count} items")
    }
}

/// Formats a selection summary for the status bar.
pub fn format_selected_count(count: usize, total_bytes: u64) -> String {
    format_selected_count_with_lang(uses_japanese(), count, total_bytes)
}

pub(crate) fn format_selected_count_with_lang(
    ja: bool,
    count: usize,
    total_bytes: u64,
) -> String {
    if ja {
        if total_bytes > 0 {
            format!(
                "{count} 項目を選択中 ({})",
                crate::entry::format_size_with_lang(true, total_bytes)
            )
        } else {
            format!("{count} 項目を選択中")
        }
    } else if total_bytes > 0 {
        format!(
            "{count} selected ({})",
            crate::entry::format_size_with_lang(false, total_bytes)
        )
    } else {
        format!("{count} selected")
    }
}

/// Formats available filesystem space for the status bar.
pub fn format_free_space(bytes: u64) -> String {
    format_free_space_with_lang(uses_japanese(), bytes)
}

pub(crate) fn format_free_space_with_lang(ja: bool, bytes: u64) -> String {
    if ja {
        format!(
            "{} {}",
            crate::entry::format_size_with_lang(true, bytes),
            tr_with_lang(true, "available")
        )
    } else {
        format!("{} available", format_size(bytes))
    }
}

/// Formats combined item count and optional free disk space for the status bar.
pub fn format_items_and_free(count: usize, free: Option<u64>) -> String {
    format_items_and_free_with_lang(uses_japanese(), count, free)
}

pub(crate) fn format_items_and_free_with_lang(
    ja: bool,
    count: usize,
    free: Option<u64>,
) -> String {
    match free {
        Some(b) => format!(
            "{}, {}",
            format_item_count_with_lang(ja, count),
            format_free_space_with_lang(ja, b)
        ),
        None => format_item_count_with_lang(ja, count),
    }
}

fn lookup_ja(key: &str) -> Option<&'static str> {
    let translated = match key {
        // Sidebar & Places
        "Favorites" => "よく使う項目",
        "Cloud" => "クラウド",
        "Cloud Storage" => "クラウドストレージ",
        "Locations" => "場所",
        "Devices" => "デバイス",
        "External Devices" => "外部デバイス",
        "Tags" => "タグ",
        "Information" => "情報",
        "Dimensions" => "大きさ",
        "Empty" => "空にする",
        "Empty!" => "空",
        "Folders First" => "フォルダを先に表示",
        "Show Sidebar" => "サイドバーを表示",
        "Hide Sidebar" => "サイドバーを隠す",
        "Show Preview" => "プレビューを表示",
        "Hide Preview" => "プレビューを隠す",
        "Show Preview Pane" => "プレビューペインを表示",
        "Actions" => "アクション",
        "More Actions" => "その他のアクション",
        "Recents" => "最近の項目",
        "Applications" => "アプリケーション",
        "Desktop" => "デスクトップ",
        "Documents" => "書類",
        "Downloads" => "ダウンロード",
        "Pictures" => "ピクチャ",
        "Music" => "ミュージック",
        "Videos" => "ビデオ",
        "Home" => "ホーム",
        "Trash" => "ゴミ箱",
        "Computer" => "コンピュータ",
        "Network" => "ネットワーク",
        "Files(RS)" => "Files(RS)",
        "Add Cloud Account" => "クラウドアカウントを追加",
        "Add Cloud Account…" => "クラウドアカウントを追加…",

        // Sort & View & Columns
        "Name" => "名前",
        "Date Modified" => "変更日",
        "Modified" => "変更日",
        "Date Created" => "作成日",
        "Created" => "作成日",
        "Size" => "サイズ",
        "Kind" => "種類",
        "Type" => "種類",
        "Where" => "場所",
        "Icons" => "アイコン",
        "List" => "リスト",
        "Columns" => "カラム",
        "View" => "表示",
        "View: " => "表示：",
        "Sort By: " => "並べ替え：",
        "Keep Folders on Top" => "フォルダを先に表示",
        "Keep folders on top" => "フォルダを先に表示",
        "Show Hidden Files" => "隠しファイルを表示",
        "Show Path Bar" => "パスバーを表示",
        "Show Status Bar" => "ステータスバーを表示",
        "Show Tab Bar" => "タブバーを表示",
        "Hide Tab Bar" => "タブバーを隠す",
        "View Options" => "表示オプション",
        "View Options…" => "表示オプション…",

        // Menus & Actions
        "Quick Look" => "クイックルック",
        "Open" => "開く",
        "Open With" => "このアプリケーションで開く",
        "Open With…" => "このアプリケーションで開く…",
        "Always Open With" => "常にこのアプリで開く",
        "Always open with this application" => "常にこのアプリケーションで開く",
        "Other Application…" => "その他のアプリケーション…",
        "Default" => "デフォルト",
        "Change…" => "変更…",
        "Get Info" => "情報を見る",
        "Properties" => "プロパティ",
        "Inspect…" => "情報を見る…",
        "Rename" => "名前を変更",
        "Duplicate" => "複製",
        "Compress" => "圧縮",
        "Compress Selection" => "選択項目を圧縮",
        "Compress…" => "圧縮…",
        "Compressing…" => "圧縮中…",
        "Extract" => "展開",
        "Extract Here" => "ここに展開",
        "Extract to Subfolder" => "サブフォルダに展開",
        "Extract to…" => "展開先を指定…",
        "Extracting…" => "展開中…",
        "Move to Trash" => "ゴミ箱に入れる",
        "Delete" => "削除",
        "Delete Immediately" => "すぐに削除",
        "Delete Immediately…" => "すぐに削除…",
        "Restore" => "戻す",
        "Put Back" => "元に戻す",
        "Restore Location" => "復元先",
        "Empty Trash" => "ゴミ箱を空にする",
        "Empty Trash (Ctrl+Shift+Delete)" => "ゴミ箱を空にする（Ctrl+Shift+Delete）",
        "Emptying Trash…" => "ゴミ箱を空にしています…",
        "New Folder" => "新規フォルダ",
        "Untitled" => "名称未設定",
        "Untitled Folder" => "名称未設定フォルダ",
        "New Tab" => "新規タブ",
        "Close Tab" => "タブを閉じる",
        "Copy" => "コピー",
        "Copy Path" => "パスをコピー",
        "Cut" => "カット",
        "Paste" => "ペースト",
        "Paste Item" => "項目をペースト",
        "Undo" => "取り消す",
        "Undo Copy" => "コピーを取り消す",
        "Undo Move" => "移動を取り消す",
        "Undo Move to Trash" => "ゴミ箱に入れる操作を取り消す",
        "Undo New Folder" => "新規フォルダの作成を取り消す",
        "Undo Rename" => "名前の変更を取り消す",
        "Undo Replace" => "置き換えを取り消す",
        "Undo Restore" => "復元を取り消す",
        "Undoing…" => "取り消し中…",
        "Redo" => "やり直す",
        "Select All" => "すべて選択",
        "Add to Favorites" => "よく使う項目に追加",
        "Add to Sidebar" => "サイドバーに追加",
        "Remove from Sidebar" => "サイドバーから削除",
        "Open in New Tab" => "新しいタブで開く",
        "Open in Terminal" => "ターミナルで開く",
        "Terminal" => "ターミナル",
        "Show Terminal" => "ターミナルを表示",
        "Hide Terminal" => "ターミナルを隠す",
        "Toggle Terminal (Ctrl+`)" => "ターミナルを表示/非表示（Ctrl+`）",
        "Activity Log" => "操作ログ",
        "Split" => "分割",
        "Sync folder" => "フォルダ連動",
        "Automatically sync folder with terminal" => "フォルダ移動とターミナルのディレクトリを自動同期",
        "Insert path" => "パスを挿入",
        "Insert selected paths into terminal" => "選択中の項目パスをターミナルに挿入",
        "Clear" => "クリア",
        "Open in External Terminal" => "外部ターミナルで開く",
        "Close Terminal" => "ターミナルを閉じる",
        "Drag to resize terminal" => "ドラッグしてターミナルの高さを調整",
        "Completed" => "完了",
        "Shell exited" => "シェルが終了しました",
        "Restart" => "再起動",
        "All" => "すべて",
        "File Ops" => "ファイル操作",
        "Navigation" => "移動",
        "Errors" => "エラー",
        "Copy Log" => "ログをコピー",
        "No activity logged yet" => "操作ログはまだありません",
        "File operations, folder navigation, and terminal commands appear here in real time." => {
            "ファイル操作・フォルダ移動・ターミナルコマンドがリアルタイム表示されます。"
        }
        "No matching log entries" => "一致する操作ログはありません",
        "Show in Files(RS)" => "Files(RS) で表示",
        "Send command to terminal" => "コマンドをターミナルへ入力",
        "Copy command" => "コマンドをコピー",
        "File created" => "作成",
        "File removed" => "削除",
        "Clipboard" => "クリップボード",
        "Ready" => "準備完了",
        "Drag to adjust split" => "ドラッグして分割比率を調整",
        "Show in Enclosing Folder" => "内包しているフォルダに表示",
        "File Sharing" => "ファイル共有",
        "Share with FlyDrop" => "FlyDrop で共有",
        "Share with Flydrop" => "FlyDrop で共有",
        "Move To" => "移動先",
        "Move To…" => "移動先を選択…",
        "Choose Location…" => "場所を選択…",
        "Scripts" => "スクリプト",
        "Clear Tags" => "タグを消去",
        "Go" => "移動",
        "Go to Folder" => "フォルダへ移動",
        "Go to Folder…" => "フォルダへ移動…",
        "Connect to Server" => "サーバへ接続",
        "Connect to Server…" => "サーバへ接続…",
        "Preferences" => "環境設定",
        "Preferences…" => "環境設定…",
        "Files(RS) Settings" => "Files(RS) 設定",
        "New Files(RS) windows show" => "新しい Files(RS) ウインドウで表示",
        "Settings…" => "設定…",
        "General" => "一般",
        "Window" => "ウインドウ",
        "Appearance" => "外観",
        "New window opens:" => "新しいウインドウで表示：",
        "Last Visited Folder" => "前回開いたフォルダ",
        "Settings saved in " => "設定の保存先：",
        "Search" => "検索",
        "Searching for " => "検索中：",
        "No Results" => "検索結果がありません",
        "No results found" => "検索結果はありません",
        "No matches found for " => "一致する項目がありません：",
        "No recent files" => "最近のファイルはありません",
        "Files opened in other applications will appear here." => {
            "ほかのアプリで開いたファイルがここに表示されます。"
        }
        "Trash is empty" => "ゴミ箱は空です",
        "(Empty)" => "（空）",
        "(Unreadable)" => "（読み込み不可）",
        "No Access" => "アクセス不可",
        "Calculating…" => "計算中…",
        "Calculating folder size…" => "フォルダのサイズを計算中…",

        // Dialogs, Volumes & Operations
        "Back (Alt+Left)" => "戻る（Alt+←）",
        "Forward (Alt+Right)" => "進む（Alt+→）",
        "View (Ctrl+1, Ctrl+2, Ctrl+3)" => "表示（Ctrl+1、Ctrl+2、Ctrl+3）",
        "Icon size (Ctrl+scroll)" => "アイコンサイズ（Ctrl+スクロール）",
        "About" => "このアプリについて",
        "Quit" => "終了",
        "Small" => "小",
        "Medium" => "中",
        "Large" => "大",
        "Extra Large" => "特大",
        "None" => "なし",
        "Cancel" => "キャンセル",
        "Cancel and Close" => "キャンセルして閉じる",
        "Keep Window Open" => "ウインドウを開いたままにする",
        "Cancelled" => "キャンセルしました",
        "Cancelling; waiting for safe completion…" => {
            "キャンセル中です。安全に終了できるまでお待ちください…"
        }
        "Done" => "完了",
        "OK" => "OK",
        "Replace" => "置き換える",
        "Keep Both" => "両方を残す",
        "Skip" => "スキップ",
        "Apply to all duplicate items." => "すべての重複項目に適用",
        "Already exists:" => "すでに存在します：",
        "An item with the same name already exists in this location." => {
            "同じ名前の項目がすでにあります。"
        }
        "A file with the same name already exists in this location. Replacing it will overwrite its current contents." => {
            "同じ名前のファイルがすでにあります。置き換えると現在の内容は上書きされます。"
        }
        "Name already in use" => "この名前は使用されています",
        "Name cannot be empty, '.' or '..', and cannot contain '/' or null characters." => {
            "名前は空欄や「.」「..」にできません。「/」とヌル文字も使用できません。"
        }
        "File name:" => "ファイル名：",
        "Original Item" => "オリジナル",
        "Error" => "エラー",
        "Permissions" => "アクセス権",
        "Permissions:" => "アクセス権：",
        "Owner" => "所有者",
        "Group" => "グループ",
        "Others" => "その他",
        "Read & Write" => "読み／書き",
        "Read Only" => "読み出しのみ",
        "Read only" => "読み出しのみ",
        "Allow executing file as program" => "プログラムとして実行",
        "Make Executable and Open" => "実行を許可して開く",
        "For security reasons, Files(RS) will not run executable files without execute permissions." => {
            "実行権限のないファイルは Files(RS) から実行できません。"
        }
        "Eject" => "取り出す",
        "Eject " => "取り出す：",
        "Eject device (Ctrl+E)" => "デバイスを取り出す（Ctrl+E）",
        "Eject failed" => "取り出せませんでした",
        "Ejecting " => "取り出し中：",
        "Ejecting…" => "取り出し中…",
        "Mount" => "マウント",
        "Mount failed" => "マウントできませんでした",
        "Mounting " => "マウント中：",
        "Mounting…" => "マウント中…",
        "Mounted" => "マウント済み",
        "Mounted (Read-Only)" => "マウント済み（読み出しのみ）",
        "Not mounted" => "未マウント",
        "Safe to remove device" => "デバイスを安全に取り外せます",
        "was safely ejected and can be removed." => "を安全に取り出しました。",
        "was unmounted and can be removed." => "のマウントを解除しました。取り外せます。",
        "Device disconnected, returned to home" => {
            "デバイスが切断されたためホームに戻りました"
        }
        "Device is in use" => "デバイスを使用中です",
        "Please wait for file operations to complete before ejecting." => {
            "ファイル操作が完了してから取り出してください。"
        }
        "File operations in progress" => "ファイル操作を実行中",
        "Waiting for safe completion before closing." => {
            "安全に終了できるまでウインドウを開いたままお待ちください。"
        }
        "Copying" => "コピー中",
        "Copying " => "コピー中：",
        "Copying items…" => "項目をコピー中…",
        "Moving" => "移動中",
        "Moving items…" => "項目を移動中…",
        "Deleting" => "削除中",
        "Preparing " => "準備中：",
        "Preparing…" => "準備中…",
        "Processing " => "処理中：",
        "Committing " => "変更を適用中：",
        "Removing source " => "移動元を削除中：",
        "Restoring" => "復元中",
        "Restoring " => "復元中：",
        "Safely finishing " => "安全に終了中：",
        "This action cannot be undone." => "この操作は取り消せません。",
        "Are you sure you want to permanently delete items in the Trash?" => {
            "ゴミ箱の項目を完全に削除しますか？"
        }
        "Please select an archive outside the trash." => {
            "ゴミ箱の外のアーカイブを選択してください。"
        }
        "Please select files or folders outside the trash." => {
            "ゴミ箱の外のファイルまたはフォルダを選択してください。"
        }
        "To use this item, please drag it out of the Trash or select Put Back." => {
            "この項目を使うにはゴミ箱からドラッグするか、「元に戻す」を選択してください。"
        }
        "Enter a path, e.g. ~/Documents" => "パスを入力（例：~/Documents）",
        "Folder not found." => "フォルダが見つかりません。",
        "Item not found:" => "項目が見つかりません：",
        "The item no longer exists." => "項目が見つかりません。",
        "does not exist." => "が存在しません。",
        "No terminal found." => "ターミナルが見つかりません。",
        "No application found to open this item." => {
            "この項目を開くアプリケーションが見つかりません。"
        }
        "There is no default application for this file type. You can choose one using Open With." => {
            "この種類のファイルを開く既定のアプリがありません。「このアプリケーションで開く」から選択できます。"
        }
        "Cannot open" => "開けません",
        "Cannot open terminal." => "ターミナルを開けません。",
        "Cannot create folder:" => "フォルダを作成できませんでした：",
        "Cannot copy files" => "ファイルをコピーできません",
        "Cannot paste" => "ペーストできません",
        "Cannot eject" => "取り出せません",
        "Cannot mount" => "マウントできません",
        "Cannot run" => "実行できません",
        "Failed to compress:" => "圧縮できませんでした：",
        "Failed to extract:" => "展開できませんでした：",
        "Failed to delete:" => "削除できませんでした：",
        "Failed to move to Trash:" => "ゴミ箱に移動できませんでした：",
        "Failed to rename:" => "名前を変更できませんでした：",
        "Failed to restore:" => "復元できませんでした：",
        "Failed to undo:" => "取り消せませんでした：",
        "You may not have permission to view its contents." => {
            "内容を表示する権限がない可能性があります。"
        }

        // Tag names
        "Red" => "レッド",
        "Orange" => "オレンジ",
        "Yellow" => "イエロー",
        "Green" => "グリーン",
        "Blue" => "ブルー",
        "Purple" => "パープル",
        "Gray" => "グレー",
        "Tag: " => "タグ：",

        // Counts, sizes & dates
        " item" => " 項目",
        " items" => " 項目",
        "item" => "項目",
        "items" => "項目",
        "selected" => "選択中",
        "items selected" => "項目を選択中",
        "available" => "使用可能",
        "Available" => "使用可能",
        "Zero bytes" => "0 バイト",
        " bytes" => " バイト",
        "Today at " => "今日 ",
        "Yesterday at " => "昨日 ",
        "in" => "場所：",
        "result" => "件",
        "results" => "件",
        " file" => " ファイル",

        // File kinds
        "Folder" => "フォルダ",
        "Folders" => "フォルダ",
        "Alias" => "エイリアス",
        "Symbolic Link" => "シンボリックリンク",
        "Document" => "書類",
        "Image" => "画像",
        "Video" => "ビデオ",
        "Audio" => "オーディオ",
        "Plain Text" => "標準テキスト",
        "Source Code" => "ソースコード",
        "Archive" => "アーカイブ",
        "Executable" => "実行ファイル",
        "Unix executable" => "Unix 実行ファイル",
        "Unix Executable" => "Unix 実行ファイル",
        "Spreadsheet" => "スプレッドシート",
        "Presentation" => "プレゼンテーション",
        "Disk image" => "ディスクイメージ",
        "Disk Image" => "ディスクイメージ",
        "Font" => "フォント",
        "Web Page" => "Web ページ",
        "Unknown" => "不明",
        "PNG image" => "PNG 画像",
        "JPEG image" => "JPEG 画像",
        "GIF image" => "GIF 画像",
        "WebP image" => "WebP 画像",
        "BMP image" => "BMP 画像",
        "TGA image" => "TGA 画像",
        "TIFF image" => "TIFF 画像",
        "HEIC image" => "HEIC 画像",
        "AVIF image" => "AVIF 画像",
        "Windows icon" => "Windows アイコン",
        "SVG document" => "SVG 書類",
        "Photoshop document" => "Photoshop 書類",
        "GIMP image" => "GIMP 画像",
        "Krita document" => "Krita 書類",
        "MPEG-4 movie" => "MPEG-4 ビデオ",
        "Matroska video" => "Matroska ビデオ",
        "WebM video" => "WebM ビデオ",
        "QuickTime movie" => "QuickTime ビデオ",
        "AVI movie" => "AVI ビデオ",
        "Windows Media video" => "Windows Media ビデオ",
        "Flash video" => "Flash ビデオ",
        "MPEG transport stream" => "MPEG トランスポートストリーム",
        "MPEG video" => "MPEG ビデオ",
        "3GPP video" => "3GPP ビデオ",
        "Ogg video" => "Ogg ビデオ",
        "MP3 audio" => "MP3 オーディオ",
        "FLAC audio" => "FLAC オーディオ",
        "Waveform audio" => "WAVE オーディオ",
        "Ogg Vorbis audio" => "Ogg Vorbis オーディオ",
        "Opus audio" => "Opus オーディオ",
        "MPEG-4 audio" => "MPEG-4 オーディオ",
        "AAC audio" => "AAC オーディオ",
        "AIFF audio" => "AIFF オーディオ",
        "PDF document" => "PDF 書類",
        "PDF Document" => "PDF 書類",
        "Markdown document" => "Markdown 書類",
        "Log file" => "ログファイル",
        "JSON document" => "JSON 書類",
        "XML document" => "XML 書類",
        "YAML document" => "YAML 書類",
        "TOML document" => "TOML 書類",
        "Configuration file" => "設定ファイル",
        "Desktop entry" => "デスクトップエントリー",
        "Subtitles" => "字幕",
        "C source" => "C ソースコード",
        "C header" => "C ヘッダー",
        "C++ source" => "C++ ソースコード",
        "C++ header" => "C++ ヘッダー",
        "Python script" => "Python スクリプト",
        "JavaScript" => "JavaScript",
        "TypeScript" => "TypeScript",
        "Rust source" => "Rust ソースコード",
        "Go source" => "Go ソースコード",
        "Java source" => "Java ソースコード",
        "Kotlin source" => "Kotlin ソースコード",
        "Swift source" => "Swift ソースコード",
        "C# source" => "C# ソースコード",
        "Ruby script" => "Ruby スクリプト",
        "Lua script" => "Lua スクリプト",
        "Shell script" => "シェルスクリプト",
        "CMake script" => "CMake スクリプト",
        "GLSL shader" => "GLSL シェーダー",
        "CSS style sheet" => "CSS スタイルシート",
        "SQL script" => "SQL スクリプト",
        "Build script" => "ビルドスクリプト",
        "HTML document" => "HTML 書類",
        "ZIP archive" => "ZIP アーカイブ",
        "tar archive" => "tar アーカイブ",
        "gzip archive" => "gzip アーカイブ",
        "gzip tar archive" => "gzip tar アーカイブ",
        "XZ archive" => "XZ アーカイブ",
        "bzip2 archive" => "bzip2 アーカイブ",
        "Zstandard archive" => "Zstandard アーカイブ",
        "7-Zip archive" => "7-Zip アーカイブ",
        "RAR archive" => "RAR アーカイブ",
        "Debian package" => "Debian パッケージ",
        "RPM package" => "RPM パッケージ",
        "Java archive" => "Java アーカイブ",
        "Apple disk image" => "Apple ディスクイメージ",
        "QEMU disk image" => "QEMU ディスクイメージ",
        "TrueType font" => "TrueType フォント",
        "OpenType font" => "OpenType フォント",
        "Web font" => "Web フォント",
        "Word document" => "Word 書類",
        "OpenDocument text" => "OpenDocument テキスト",
        "Rich Text document" => "リッチテキスト書類",
        "EPUB book" => "EPUB 書籍",
        "Excel spreadsheet" => "Excel スプレッドシート",
        "OpenDocument spreadsheet" => "OpenDocument スプレッドシート",
        "CSV document" => "CSV 書類",
        "PowerPoint presentation" => "PowerPoint プレゼンテーション",
        "OpenDocument presentation" => "OpenDocument プレゼンテーション",
        "Shared library" => "共有ライブラリ",
        "Windows executable" => "Windows 実行ファイル",
        "Binary" => "バイナリ",
        _ => return None,
    };
    Some(translated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn locale_detection_precedence() {
        let env = |pairs: &[(&str, &str)]| {
            let map: HashMap<&str, &str> = pairs.iter().copied().collect();
            detect_japanese_from_env(move |k| map.get(k).map(|v| (*v).to_string()))
        };

        assert!(env(&[("LANG", "ja_JP.UTF-8")]));
        assert!(env(&[("LANG", "ja")]));
        assert!(!env(&[("LANG", "en_US.UTF-8")]));
        assert!(!env(&[("LC_ALL", "C"), ("LANG", "ja_JP.UTF-8")]));
        assert!(env(&[("LC_ALL", ""), ("LC_MESSAGES", "ja_JP.UTF-8"), ("LANG", "en_US.UTF-8")]));
        assert!(env(&[("LC_ALL", "ja_JP.UTF-8"), ("LANG", "en_US.UTF-8")]));
        assert!(env(&[("LANGUAGE", "ja_JP:en_US"), ("LANG", "en_US.UTF-8")]));
        assert!(!env(&[("LANGUAGE", "en_US:ja_JP"), ("LANG", "ja_JP.UTF-8")]));
    }

    #[test]
    fn translations_cover_core_finder_items() {
        let expected = [
            ("Favorites", "よく使う項目"),
            ("Cloud", "クラウド"),
            ("Locations", "場所"),
            ("Devices", "デバイス"),
            ("Tags", "タグ"),
            ("Recents", "最近の項目"),
            ("Applications", "アプリケーション"),
            ("Desktop", "デスクトップ"),
            ("Documents", "書類"),
            ("Downloads", "ダウンロード"),
            ("Home", "ホーム"),
            ("Trash", "ゴミ箱"),
            ("Computer", "コンピュータ"),
            ("Name", "名前"),
            ("Date Modified", "変更日"),
            ("Size", "サイズ"),
            ("Kind", "種類"),
            ("Icons", "アイコン"),
            ("List", "リスト"),
            ("Columns", "カラム"),
            ("Quick Look", "クイックルック"),
            ("Open", "開く"),
            ("Open With", "このアプリケーションで開く"),
            ("Get Info", "情報を見る"),
            ("Rename", "名前を変更"),
            ("Duplicate", "複製"),
            ("Compress", "圧縮"),
            ("Extract", "展開"),
            ("Move to Trash", "ゴミ箱に入れる"),
            ("Delete Immediately", "すぐに削除"),
            ("Delete Immediately…", "すぐに削除…"),
            ("Restore", "戻す"),
            ("Put Back", "元に戻す"),
            ("Empty Trash", "ゴミ箱を空にする"),
            ("New Folder", "新規フォルダ"),
            ("Copy", "コピー"),
            ("Cut", "カット"),
            ("Paste", "ペースト"),
            ("Undo", "取り消す"),
            ("Redo", "やり直す"),
            ("Select All", "すべて選択"),
            ("Add to Favorites", "よく使う項目に追加"),
            ("Remove from Sidebar", "サイドバーから削除"),
            ("Open in Terminal", "ターミナルで開く"),
            ("Terminal", "ターミナル"),
            ("Show Terminal", "ターミナルを表示"),
            ("Hide Terminal", "ターミナルを隠す"),
            ("Toggle Terminal (Ctrl+`)", "ターミナルを表示/非表示（Ctrl+`）"),
            ("Activity Log", "操作ログ"),
            ("Split", "分割"),
            ("Sync folder", "フォルダ連動"),
            ("Insert path", "パスを挿入"),
            ("Clear", "クリア"),
            ("Open in External Terminal", "外部ターミナルで開く"),
            ("Close Terminal", "ターミナルを閉じる"),
            ("Drag to resize terminal", "ドラッグしてターミナルの高さを調整"),
            ("Completed", "完了"),
            ("Shell exited", "シェルが終了しました"),
            ("Restart", "再起動"),
            ("All", "すべて"),
            ("File Ops", "ファイル操作"),
            ("Navigation", "移動"),
            ("Errors", "エラー"),
            ("Copy Log", "ログをコピー"),
            ("No activity logged yet", "操作ログはまだありません"),
            ("No matching log entries", "一致する操作ログはありません"),
            ("Show in Files(RS)", "Files(RS) で表示"),
            ("Send command to terminal", "コマンドをターミナルへ入力"),
            ("Copy command", "コマンドをコピー"),
            ("File created", "作成"),
            ("File removed", "削除"),
            ("Clipboard", "クリップボード"),
            ("Ready", "準備完了"),
            ("Drag to adjust split", "ドラッグして分割比率を調整"),
            ("File Sharing", "ファイル共有"),
            ("Go to Folder", "フォルダへ移動"),
            ("Connect to Server", "サーバへ接続"),
            ("View Options", "表示オプション"),
            ("Preferences", "環境設定"),
            ("Add Cloud Account…", "クラウドアカウントを追加…"),
            ("items", "項目"),
            ("selected", "選択中"),
            ("available", "使用可能"),
        ];

        for (en, ja) in expected {
            assert_eq!(tr_with_lang(true, en).as_ref(), ja, "key={en}");
            assert_eq!(tr_with_lang(false, en).as_ref(), en, "key={en}");
        }
    }

    #[test]
    fn status_formatters_work_in_both_languages() {
        assert_eq!(format_item_count_with_lang(false, 0), "0 items");
        assert_eq!(format_item_count_with_lang(false, 1), "1 item");
        assert_eq!(format_item_count_with_lang(false, 5), "5 items");
        assert_eq!(format_item_count_with_lang(true, 1), "1 項目");
        assert_eq!(format_item_count_with_lang(true, 5), "5 項目");

        assert_eq!(format_selected_count_with_lang(false, 3, 0), "3 selected");
        assert_eq!(
            format_selected_count_with_lang(false, 2, 1_500_000),
            "2 selected (1.5 MB)"
        );
        assert_eq!(format_selected_count_with_lang(true, 3, 0), "3 項目を選択中");
        assert_eq!(
            format_selected_count_with_lang(true, 2, 1_500_000),
            "2 項目を選択中 (1.5 MB)"
        );

        assert_eq!(
            format_free_space_with_lang(false, 2_500_000_000),
            "2.50 GB available"
        );
        assert_eq!(
            format_free_space_with_lang(true, 2_500_000_000),
            "2.50 GB 使用可能"
        );
        assert_eq!(
            format_items_and_free_with_lang(false, 4, Some(2_000)),
            "4 items, 2 KB available"
        );
        assert_eq!(format_items_and_free_with_lang(false, 4, None), "4 items");
        assert_eq!(
            format_items_and_free_with_lang(true, 4, Some(2_000)),
            "4 項目, 2 KB 使用可能"
        );
    }
}
