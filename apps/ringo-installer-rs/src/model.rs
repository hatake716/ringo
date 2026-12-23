//! Domain model, region/timezone catalog, validation, and resumable state persistence.

use std::fmt;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Japanese,
    English,
}

impl Language {
    pub fn code(self) -> &'static str {
        match self {
            Self::Japanese => "ja",
            Self::English => "en",
        }
    }

    pub fn locale(self) -> &'static str {
        match self {
            Self::Japanese => "ja_JP.UTF-8",
            Self::English => "en_US.UTF-8",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        match s {
            "ja" => Some(Self::Japanese),
            "en" => Some(Self::English),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardLayout {
    Japanese,
    English,
}

impl KeyboardLayout {
    pub fn code(self) -> &'static str {
        match self {
            Self::Japanese => "jp",
            Self::English => "us",
        }
    }

    pub fn console_keymap(self) -> &'static str {
        match self {
            Self::Japanese => "jp106",
            Self::English => "us",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        match s {
            "jp" | "jp106" => Some(Self::Japanese),
            "us" | "en" => Some(Self::English),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpModeChoice {
    None,
    Intel,
    Amd,
    Nvidia,
}

impl SpModeChoice {
    pub fn is_sp(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootMode {
    Uefi,
    Bios,
}

impl BootMode {
    pub fn code(self) -> &'static str {
        match self {
            Self::Uefi => "uefi",
            Self::Bios => "bios",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RegionSpec {
    pub code: &'static str,
    pub name_ja: &'static str,
    pub name_en: &'static str,
    pub locale: &'static str,
    pub ntp_servers: &'static [&'static str],
}

pub const REGIONS: &[RegionSpec] = &[
    RegionSpec {
        code: "JP",
        name_ja: "日本 (Japan)",
        name_en: "Japan (JP)",
        locale: "ja_JP.UTF-8",
        ntp_servers: &["ntp.nict.jp"],
    },
    RegionSpec {
        code: "US",
        name_ja: "アメリカ合衆国 (United States)",
        name_en: "United States (US)",
        locale: "en_US.UTF-8",
        ntp_servers: &["0.us.pool.ntp.org", "1.us.pool.ntp.org", "2.us.pool.ntp.org"],
    },
    RegionSpec {
        code: "GB",
        name_ja: "イギリス (United Kingdom)",
        name_en: "United Kingdom (GB)",
        locale: "en_GB.UTF-8",
        ntp_servers: &["0.uk.pool.ntp.org", "1.uk.pool.ntp.org", "2.uk.pool.ntp.org"],
    },
    RegionSpec {
        code: "CA",
        name_ja: "カナダ (Canada)",
        name_en: "Canada (CA)",
        locale: "en_CA.UTF-8",
        ntp_servers: &["0.ca.pool.ntp.org", "1.ca.pool.ntp.org", "2.ca.pool.ntp.org"],
    },
    RegionSpec {
        code: "AU",
        name_ja: "オーストラリア (Australia)",
        name_en: "Australia (AU)",
        locale: "en_AU.UTF-8",
        ntp_servers: &["0.au.pool.ntp.org", "1.au.pool.ntp.org", "2.au.pool.ntp.org"],
    },
    RegionSpec {
        code: "DE",
        name_ja: "ドイツ (Germany)",
        name_en: "Germany (DE)",
        locale: "de_DE.UTF-8",
        ntp_servers: &["0.de.pool.ntp.org", "1.de.pool.ntp.org", "2.de.pool.ntp.org"],
    },
    RegionSpec {
        code: "FR",
        name_ja: "フランス (France)",
        name_en: "France (FR)",
        locale: "fr_FR.UTF-8",
        ntp_servers: &["0.fr.pool.ntp.org", "1.fr.pool.ntp.org", "2.fr.pool.ntp.org"],
    },
    RegionSpec {
        code: "SG",
        name_ja: "シンガポール (Singapore)",
        name_en: "Singapore (SG)",
        locale: "en_SG.UTF-8",
        ntp_servers: &["0.sg.pool.ntp.org", "1.sg.pool.ntp.org", "2.sg.pool.ntp.org"],
    },
    RegionSpec {
        code: "TW",
        name_ja: "台湾 (Taiwan)",
        name_en: "Taiwan (TW)",
        locale: "zh_TW.UTF-8",
        ntp_servers: &["0.tw.pool.ntp.org", "1.tw.pool.ntp.org", "2.tw.pool.ntp.org"],
    },
    RegionSpec {
        code: "KR",
        name_ja: "韓国 (South Korea)",
        name_en: "South Korea (KR)",
        locale: "ko_KR.UTF-8",
        ntp_servers: &["0.kr.pool.ntp.org", "1.kr.pool.ntp.org", "2.kr.pool.ntp.org"],
    },
    RegionSpec {
        code: "OTHER",
        name_ja: "その他 / 国際標準 (International)",
        name_en: "Other / International",
        locale: "en_US.UTF-8",
        ntp_servers: &[
            "0.nixos.pool.ntp.org",
            "1.nixos.pool.ntp.org",
            "2.nixos.pool.ntp.org",
        ],
    },
];

pub fn find_region(code: &str) -> &'static RegionSpec {
    REGIONS
        .iter()
        .find(|r| r.code.eq_ignore_ascii_case(code))
        .unwrap_or(&REGIONS[0])
}

pub fn default_region_for_timezone(tz: &str, lang: Language) -> &'static str {
    if tz == "Asia/Tokyo" {
        "JP"
    } else if tz.starts_with("America/New_York")
        || tz.starts_with("America/Chicago")
        || tz.starts_with("America/Denver")
        || tz.starts_with("America/Los_Angeles")
        || tz.starts_with("Pacific/Honolulu")
    {
        "US"
    } else if tz == "Europe/London" {
        "GB"
    } else if tz.starts_with("America/Toronto") || tz.starts_with("America/Vancouver") {
        "CA"
    } else if tz.starts_with("Australia/") {
        "AU"
    } else if tz == "Europe/Berlin" {
        "DE"
    } else if tz == "Europe/Paris" {
        "FR"
    } else if tz == "Asia/Singapore" {
        "SG"
    } else if tz == "Asia/Taipei" {
        "TW"
    } else if tz == "Asia/Seoul" {
        "KR"
    } else {
        match lang {
            Language::Japanese => "JP",
            Language::English => "US",
        }
    }
}

pub const COMMON_TIMEZONES_JA: &[(&str, &str)] = &[
    ("Asia/Tokyo", "日本標準時 (JST / UTC+9)"),
    ("UTC", "協定世界時 (UTC)"),
    ("America/Los_Angeles", "米国太平洋時間 (PST/PDT)"),
    ("America/New_York", "米国東部時間 (EST/EDT)"),
    ("Europe/London", "英国時間 (GMT/BST)"),
    ("Europe/Berlin", "中央ヨーロッパ時間 (CET/CEST)"),
    ("Europe/Paris", "フランス時間 (CET/CEST)"),
    ("Asia/Singapore", "シンガポール時間 (SGT)"),
    ("Asia/Taipei", "台北時間 (CST)"),
    ("Asia/Seoul", "韓国標準時 (KST)"),
    ("Australia/Sydney", "シドニー時間 (AEST/AEDT)"),
    ("Pacific/Honolulu", "ハワイ時間 (HST)"),
];

pub const COMMON_TIMEZONES_EN: &[(&str, &str)] = &[
    ("Asia/Tokyo", "Japan Standard Time (JST / UTC+9)"),
    ("America/New_York", "US Eastern Time (EST/EDT)"),
    ("America/Chicago", "US Central Time (CST/CDT)"),
    ("America/Los_Angeles", "US Pacific Time (PST/PDT)"),
    ("UTC", "Coordinated Universal Time (UTC)"),
    ("Europe/London", "United Kingdom (GMT/BST)"),
    ("Europe/Berlin", "Central European Time (CET/CEST)"),
    ("Europe/Paris", "France (CET/CEST)"),
    ("Asia/Singapore", "Singapore Time (SGT)"),
    ("Asia/Taipei", "Taipei Time (CST)"),
    ("Asia/Seoul", "Korea Standard Time (KST)"),
    ("Australia/Sydney", "Sydney (AEST/AEDT)"),
];

#[derive(Debug, Clone)]
pub struct DiskInfo {
    pub path: String,
    pub size_bytes: u64,
    pub model: String,
    pub transport: String,
    pub removable: bool,
}

impl DiskInfo {
    pub fn size_human(&self) -> String {
        let gib = self.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        if gib >= 1024.0 {
            format!("{:.2} TiB", gib / 1024.0)
        } else {
            format!("{:.1} GiB", gib)
        }
    }

    pub fn display_label(&self) -> String {
        let mut parts = vec![self.path.clone(), self.size_human()];
        if !self.model.is_empty() {
            parts.push(self.model.clone());
        }
        if !self.transport.is_empty() {
            parts.push(format!("[{}]", self.transport.to_uppercase()));
        }
        if self.removable {
            parts.push("[USB/RM]".to_string());
        }
        parts.join("  ")
    }
}

#[derive(Debug, Clone)]
pub struct InstallAnswers {
    pub language: Language,
    pub keyboard: KeyboardLayout,
    pub timezone: String,
    pub region_code: String,
    pub host_name: String,
    pub user_name: String,
    pub user_is_admin: bool,
    pub user_password: String,
    pub admin_name: Option<String>,
    pub admin_password: String,
    pub sp_mode: SpModeChoice,
    pub target_disk: Option<DiskInfo>,
    pub boot_mode: BootMode,
    /// If SP mode was selected while offline and user chose deferred SP apply.
    pub defer_sp_online_install: bool,
}

impl Default for InstallAnswers {
    fn default() -> Self {
        Self {
            language: Language::Japanese,
            keyboard: KeyboardLayout::Japanese,
            timezone: "Asia/Tokyo".to_string(),
            region_code: "JP".to_string(),
            host_name: "ringo".to_string(),
            user_name: String::new(),
            user_is_admin: true,
            user_password: String::new(),
            admin_name: None,
            admin_password: String::new(),
            sp_mode: SpModeChoice::None,
            target_disk: None,
            boot_mode: BootMode::Uefi,
            defer_sp_online_install: false,
        }
    }
}

impl InstallAnswers {
    pub fn region(&self) -> &'static RegionSpec {
        find_region(&self.region_code)
    }

    pub fn effective_admin_name(&self) -> &str {
        if self.user_is_admin {
            &self.user_name
        } else {
            self.admin_name.as_deref().unwrap_or("root")
        }
    }

    /// Saves non-secret early state (language, keyboard, resume step) so the live
    /// Wayland session wrapper can restart with the selected XKB layout seamlessly.
    pub fn save_resume_state(&self, path: &Path, resume_step: usize) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create state dir: {e}"))?;
        }
        let body = format!(
            "language={}\nkeyboard={}\nresume_step={}\n",
            self.language.code(),
            self.keyboard.code(),
            resume_step
        );
        fs::write(path, body).map_err(|e| format!("write state: {e}"))
    }

    pub fn load_resume_state(path: &Path) -> Option<(Language, KeyboardLayout, usize)> {
        let content = fs::read_to_string(path).ok()?;
        let mut lang = None;
        let mut kb = None;
        let mut step = None;
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "language" => lang = Language::from_code(v.trim()),
                    "keyboard" => kb = KeyboardLayout::from_code(v.trim()),
                    "resume_step" => step = v.trim().parse::<usize>().ok(),
                    _ => {}
                }
            }
        }
        Some((lang?, kb?, step?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsernameError {
    Empty,
    TooLong,
    InvalidChars,
    Reserved,
    SameAsUser,
}

impl fmt::Display for UsernameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty"),
            Self::TooLong => write!(f, "too long"),
            Self::InvalidChars => write!(f, "invalid chars"),
            Self::Reserved => write!(f, "reserved"),
            Self::SameAsUser => write!(f, "same as user"),
        }
    }
}

const RESERVED_USERS: &[&str] = &[
    "root",
    "daemon",
    "bin",
    "sys",
    "sync",
    "games",
    "man",
    "lp",
    "mail",
    "news",
    "uucp",
    "proxy",
    "www-data",
    "backup",
    "list",
    "irc",
    "nobody",
    "nogroup",
    "greeter",
    "nixos",
    "messagebus",
    "avahi",
    "polkituser",
    "rtkit",
    "systemd-network",
    "systemd-resolve",
    "systemd-timesync",
    "systemd-coredump",
    "systemd-oom",
];

pub fn validate_username(name: &str, allow_root: bool) -> Result<(), UsernameError> {
    if name.is_empty() {
        return Err(UsernameError::Empty);
    }
    if name.len() > 32 {
        return Err(UsernameError::TooLong);
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !(first.is_ascii_lowercase() || first == '_') {
        return Err(UsernameError::InvalidChars);
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
        return Err(UsernameError::InvalidChars);
    }
    if name == "root" && allow_root {
        return Ok(());
    }
    if RESERVED_USERS.contains(&name)
        || name.starts_with("nixbld")
        || name.starts_with("systemd-")
    {
        return Err(UsernameError::Reserved);
    }
    Ok(())
}

pub fn validate_admin_name(admin: &str, primary_user: &str) -> Result<(), UsernameError> {
    if admin == primary_user {
        return Err(UsernameError::SameAsUser);
    }
    validate_username(admin, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_validation_rules() {
        assert!(validate_username("ringo", false).is_ok());
        assert!(validate_username("taro_01", false).is_ok());
        assert!(validate_username("user-name", false).is_ok());

        assert_eq!(validate_username("", false), Err(UsernameError::Empty));
        assert_eq!(validate_username("Root", false), Err(UsernameError::InvalidChars));
        assert_eq!(validate_username("1user", false), Err(UsernameError::InvalidChars));
        assert_eq!(validate_username("root", false), Err(UsernameError::Reserved));
        assert_eq!(validate_username("greeter", false), Err(UsernameError::Reserved));
        assert_eq!(validate_username("nixbld1", false), Err(UsernameError::Reserved));

        // Admin can explicitly be "root" or another user, but not duplicate of primary user
        assert!(validate_admin_name("root", "taro").is_ok());
        assert!(validate_admin_name("admin", "taro").is_ok());
        assert_eq!(validate_admin_name("taro", "taro"), Err(UsernameError::SameAsUser));
    }

    #[test]
    fn region_default_from_timezone() {
        assert_eq!(default_region_for_timezone("Asia/Tokyo", Language::English), "JP");
        assert_eq!(default_region_for_timezone("America/New_York", Language::Japanese), "US");
        assert_eq!(default_region_for_timezone("Europe/London", Language::Japanese), "GB");
        assert_eq!(default_region_for_timezone("UTC", Language::Japanese), "JP");
        assert_eq!(default_region_for_timezone("UTC", Language::English), "US");
    }
}
