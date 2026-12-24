//! Core data types for Ringo Software (`org.ringo.Software`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Primary macOS App Store-inspired sidebar category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StoreCategory {
    Create,
    Work,
    Play,
    Develop,
    Learn,
    Socialize,
    Utilities,
}

impl StoreCategory {
    pub const ALL: [StoreCategory; 7] = [
        StoreCategory::Create,
        StoreCategory::Work,
        StoreCategory::Play,
        StoreCategory::Develop,
        StoreCategory::Learn,
        StoreCategory::Socialize,
        StoreCategory::Utilities,
    ];

    pub const SIDEBAR: [StoreCategory; 6] = [
        StoreCategory::Create,
        StoreCategory::Work,
        StoreCategory::Play,
        StoreCategory::Develop,
        StoreCategory::Learn,
        StoreCategory::Socialize,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Create => "創作",
            Self::Work => "仕事",
            Self::Play => "遊ぶ",
            Self::Develop => "開発",
            Self::Learn => "学ぶ",
            Self::Socialize => "つながる",
            Self::Utilities => "ユーティリティ",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Create => "デザイン・映像・音楽・3D 制作アプリ",
            Self::Work => "オフィス・ドキュメント・生産性向上ツール",
            Self::Play => "ゲーム・エミュレーター・エンターテインメント",
            Self::Develop => "IDE・エディター・開発者向けユーティリティ",
            Self::Learn => "科学・教育・リファレンス・学習アプリ",
            Self::Socialize => "チャット・メール・SNS・ブラウザ",
            Self::Utilities => "システム管理・ファイル・日常ツール",
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Create => "app-store-create-symbolic",
            Self::Work => "app-store-work-symbolic",
            Self::Play => "app-store-play-symbolic",
            Self::Develop => "app-store-develop-symbolic",
            Self::Learn => "app-store-learn-symbolic",
            Self::Socialize => "app-store-socialize-symbolic",
            Self::Utilities => "applications-utilities-symbolic",
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            Self::Create => "cat-create",
            Self::Work => "cat-work",
            Self::Play => "cat-play",
            Self::Develop => "cat-develop",
            Self::Learn => "cat-learn",
            Self::Socialize => "cat-socialize",
            Self::Utilities => "cat-utilities",
        }
    }

    /// Subcategory filter pills: (display label, matching XDG categories).
    pub fn subcategories(self) -> &'static [(&'static str, &'static [&'static str])] {
        match self {
            Self::Create => &[
                ("グラフィック", &["Graphics", "2DGraphics", "RasterGraphics", "VectorGraphics"]),
                ("動画・配信", &["Video", "AudioVideoEditing", "TV", "Recorder"]),
                ("音楽・オーディオ", &["Audio", "Music", "Midi", "Sequencer", "Mixer"]),
                ("3D・CAD", &["3DGraphics", "Engineering"]),
                ("写真", &["Photography"]),
            ],
            Self::Work => &[
                ("オフィス", &["Office", "WordProcessor", "Spreadsheet", "Presentation"]),
                ("メモ・タスク", &["ProjectManagement", "Calendar", "ContactManagement", "TextEditor"]),
                ("PDF・閲覧", &["Viewer", "Publishing"]),
                ("財務・計算", &["Finance", "Calculator"]),
            ],
            Self::Play => &[
                ("アクション", &["ActionGame", "ArcadeGame", "Shooter"]),
                ("RPG・アドベンチャー", &["RolePlaying", "AdventureGame"]),
                ("ストラテジー・パズル", &["StrategyGame", "LogicGame", "BoardGame", "CardGame"]),
                ("シミュレーション", &["Simulation", "SportsGame", "BlocksGame"]),
                ("エミュレーター", &["Emulator"]),
            ],
            Self::Develop => &[
                ("IDE・エディター", &["IDE", "TextEditor", "WebDevelopment"]),
                ("デバッグ・ビルド", &["Debugger", "Building", "Profiling", "RevisionControl"]),
                ("データベース・端末", &["Database", "TerminalEmulator", "System"]),
                ("デザイン", &["GUIDesigner", "Translation"]),
            ],
            Self::Learn => &[
                ("科学・数学", &["Science", "Math", "Physics", "Chemistry", "Astronomy"]),
                ("教育・語学", &["Education", "Languages", "Literature", "Art"]),
                ("地図・地理", &["Geography", "Geoscience", "Maps"]),
                ("電子・工学", &["Electronics", "Engineering", "Robotics"]),
            ],
            Self::Socialize => &[
                ("チャット・通話", &["InstantMessaging", "Chat", "IRCClient", "VideoConference", "Telephony"]),
                ("メール・ニュース", &["Email", "Feed", "News"]),
                ("ブラウザ・Web", &["WebBrowser", "Network", "P2P", "RemoteAccess"]),
            ],
            Self::Utilities => &[
                ("ファイル・アーカイブ", &["FileManager", "FileTools", "Archiving", "Compression"]),
                ("システム・監視", &["System", "Monitor", "Settings", "Security"]),
                ("アクセサリ", &["Utility", "Clock", "Accessibility"]),
            ],
        }
    }

    pub fn from_xdg_categories(cats: &[String]) -> Vec<StoreCategory> {
        let mut out = Vec::new();
        let mut push = |c: StoreCategory| {
            if !out.contains(&c) {
                out.push(c);
            }
        };
        for raw in cats {
            match raw.as_str() {
                "Graphics" | "2DGraphics" | "3DGraphics" | "RasterGraphics"
                | "VectorGraphics" | "Photography" | "AudioVideo" | "Audio"
                | "Video" | "Music" | "AudioVideoEditing" | "Midi" | "Sequencer"
                | "Recorder" | "Mixer" | "Publishing" => push(Self::Create),

                "Office" | "WordProcessor" | "Spreadsheet" | "Presentation"
                | "Finance" | "ProjectManagement" | "Calendar" | "ContactManagement"
                | "Dictionary" | "Viewer" => push(Self::Work),

                "Game" | "ActionGame" | "AdventureGame" | "ArcadeGame"
                | "BoardGame" | "BlocksGame" | "CardGame" | "KidsGame"
                | "LogicGame" | "RolePlaying" | "Shooter" | "Simulation"
                | "SportsGame" | "StrategyGame" | "Emulator" | "Amusement" => push(Self::Play),

                "Development" | "IDE" | "Debugger" | "GUIDesigner" | "Building"
                | "Profiling" | "RevisionControl" | "WebDevelopment" | "Database"
                | "TerminalEmulator" => push(Self::Develop),

                "Education" | "Science" | "Math" | "Physics" | "Chemistry"
                | "Astronomy" | "Biology" | "Geology" | "Geoscience" | "Geography"
                | "Languages" | "Literature" | "History" | "Electronics"
                | "Engineering" | "Robotics" | "Art" => push(Self::Learn),

                "Network" | "InstantMessaging" | "Chat" | "Email" | "WebBrowser"
                | "Feed" | "News" | "IRCClient" | "VideoConference" | "Telephony"
                | "P2P" | "RemoteAccess" | "FileTransfer" => push(Self::Socialize),

                "Utility" | "System" | "FileManager" | "FileTools" | "Archiving"
                | "Compression" | "Monitor" | "Settings" | "Security" | "Clock"
                | "Calculator" | "Accessibility" | "TextEditor" => push(Self::Utilities),

                _ => {}
            }
        }
        if out.is_empty() {
            out.push(Self::Utilities);
        }
        out
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Screenshot {
    pub thumb_url: String,
    pub full_url: String,
    pub caption: Option<String>,
    pub is_default: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReleaseNote {
    pub version: String,
    pub timestamp: i64,
    pub description: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AppUrls {
    pub homepage: Option<String>,
    pub bugtracker: Option<String>,
    pub help: Option<String>,
    pub donation: Option<String>,
    pub vcs_browser: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub developer: String,
    pub license: String,
    pub is_free_license: bool,
    pub verified: bool,
    pub verification_website: Option<String>,
    pub remote: String,
    pub bundle_ref: String,
    pub runtime: String,
    pub launchable_desktop_id: Option<String>,
    pub local_icon_path: Option<PathBuf>,
    pub remote_icon_url: Option<String>,
    pub stock_icon: Option<String>,
    pub brand_light: Option<String>,
    pub brand_dark: Option<String>,
    pub xdg_categories: Vec<String>,
    pub store_categories: Vec<StoreCategory>,
    pub keywords: Vec<String>,
    pub screenshots: Vec<Screenshot>,
    pub releases: Vec<ReleaseNote>,
    pub age_rating: u8,
    pub urls: AppUrls,
}

impl AppEntry {
    pub fn latest_version(&self) -> Option<&str> {
        self.releases
            .first()
            .map(|r| r.version.as_str())
            .filter(|v| !v.is_empty())
    }

    pub fn latest_timestamp(&self) -> i64 {
        self.releases.first().map(|r| r.timestamp).unwrap_or(0)
    }

    pub fn age_rating_label(&self) -> String {
        match self.age_rating {
            0..=4 => "4+".to_string(),
            5..=12 => "12+".to_string(),
            13..=15 => "15+".to_string(),
            _ => "18+".to_string(),
        }
    }

    pub fn primary_screenshot_thumb(&self) -> Option<&str> {
        self.screenshots
            .iter()
            .find(|s| s.is_default && !s.thumb_url.is_empty())
            .or_else(|| self.screenshots.iter().find(|s| !s.thumb_url.is_empty()))
            .map(|s| s.thumb_url.as_str())
    }

    pub fn primary_category(&self) -> StoreCategory {
        self.store_categories
            .first()
            .copied()
            .unwrap_or(StoreCategory::Utilities)
    }

    pub fn flathub_url(&self) -> String {
        format!("https://flathub.org/apps/{}", self.id)
    }

    pub fn has_visual_richness(&self) -> bool {
        self.local_icon_path.is_some() && !self.screenshots.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InstallScope {
    User,
    System,
}

impl InstallScope {
    pub fn label_ja(self) -> &'static str {
        match self {
            Self::User => "ユーザー",
            Self::System => "システム",
        }
    }

    pub fn flag(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    pub version: String,
    pub branch: String,
    pub origin: String,
    pub scope: InstallScope,
    pub installed_size: String,
    pub is_runtime: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpdateItem {
    pub id: String,
    pub name: String,
    pub new_version: String,
    pub branch: String,
    pub origin: String,
    pub scope: InstallScope,
    pub download_size: String,
    pub is_runtime: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FirmwareUpdate {
    pub device_name: String,
    pub current_version: String,
    pub new_version: String,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteInfo {
    pub name: String,
    pub title: String,
    pub url: String,
    pub scope: InstallScope,
    pub disabled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FlathubCollections {
    pub fetched_at: i64,
    pub app_of_the_day: Option<String>,
    pub trending: Vec<String>,
    pub popular: Vec<String>,
    pub recently_updated: Vec<String>,
    pub recently_added: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppPrefs {
    pub default_scope: InstallScope,
    pub online_collections: bool,
    pub show_runtime_updates: bool,
}

impl Default for AppPrefs {
    fn default() -> Self {
        Self {
            default_scope: InstallScope::User,
            online_collections: true,
            show_runtime_updates: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum TaskKind {
    Install,
    Update,
    Uninstall,
    UpdateAll,
    RefreshCatalog,
    AddRemote,
    RemoveRemote,
}

#[derive(Clone, Debug)]
pub struct ActiveTask {
    pub app_id: Option<String>,
    pub title: String,
    pub kind: TaskKind,
    pub fraction: f64,
    pub status_text: String,
}

#[derive(Clone, Debug, Default)]
pub struct CatalogSnapshot {
    pub apps: Vec<AppEntry>,
    pub by_id: HashMap<String, usize>,
    pub installed: HashMap<String, InstalledApp>,
    pub updates: Vec<UpdateItem>,
    pub firmware_updates: Vec<FirmwareUpdate>,
    pub remotes: Vec<RemoteInfo>,
    pub collections: FlathubCollections,
    pub nixos_declared: HashSet<String>,
    pub declared_sources: HashMap<String, crate::declarative::DeclaredSource>,
    pub builtin_remotes: HashSet<String>,
    /// `(manifest_added_apps, excluded_profile_apps, custom_remotes)`
    pub manifest_counts: (usize, usize, usize),
}

impl CatalogSnapshot {
    pub fn get(&self, id: &str) -> Option<&AppEntry> {
        self.by_id.get(id).and_then(|&idx| self.apps.get(idx))
    }

    pub fn is_installed(&self, id: &str) -> bool {
        self.installed.contains_key(id)
    }

    pub fn pending_app_updates(&self) -> Vec<&UpdateItem> {
        self.updates.iter().filter(|u| !u.is_runtime).collect()
    }

    pub fn pending_runtime_updates(&self) -> Vec<&UpdateItem> {
        self.updates.iter().filter(|u| u.is_runtime).collect()
    }

    pub fn update_for(&self, id: &str) -> Option<&UpdateItem> {
        self.updates.iter().find(|u| u.id == id)
    }
}
