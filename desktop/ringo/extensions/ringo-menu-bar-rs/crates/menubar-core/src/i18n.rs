//! Four-language localization table (`en`, `it`, `es`, `ja`) matching `bar.js`
//! and `pulsar-menu-bar.patch`.

/// Supported UI languages derived from `GLib.get_language_names()[0]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    It,
    Es,
    Ja,
}

impl Lang {
    /// Detect language from `GLib.get_language_names()` slice, inspecting the
    /// first two characters of the primary locale entry.
    pub fn from_language_names<S: AsRef<str>>(names: &[S]) -> Self {
        let first = names.first().map(AsRef::as_ref).unwrap_or("");
        Self::from_code(first)
    }

    /// Detect language from a locale string such as `"ja_JP.UTF-8"` or `"ja"`.
    pub fn from_code(locale: &str) -> Self {
        let mut chars = locale.chars();
        match (chars.next(), chars.next()) {
            (Some('j'), Some('a')) => Self::Ja,
            (Some('e'), Some('s')) => Self::Es,
            (Some('i'), Some('t')) => Self::It,
            _ => Self::En,
        }
    }
}

/// Select the localized string from the 4-language tuple `(en, it, es, ja)`.
#[inline]
pub fn t<'a>(lang: Lang, en: &'a str, it: &'a str, es: &'a str, ja: &'a str) -> &'a str {
    match lang {
        Lang::En => en,
        Lang::It => it,
        Lang::Es => es,
        Lang::Ja => ja,
    }
}

pub fn control_center(lang: Lang) -> &'static str {
    t(
        lang,
        "Control Center",
        "Centro di Controllo",
        "Centro de control",
        "コントロールセンター",
    )
}

pub fn wifi_title(lang: Lang) -> &'static str {
    t(lang, "Wi-Fi", "Wi-Fi", "Wi-Fi", "Wi-Fi")
}

pub fn wifi_off(lang: Lang) -> &'static str {
    t(
        lang,
        "Wi-Fi, off",
        "Wi-Fi, disattivato",
        "Wi-Fi, desactivado",
        "Wi-Fi オフ",
    )
}

pub fn wifi_not_connected(lang: Lang) -> &'static str {
    t(
        lang,
        "Wi-Fi, not connected",
        "Wi-Fi, non connesso",
        "Wi-Fi, no conectado",
        "Wi-Fi 未接続",
    )
}

pub fn wifi_connected_to(lang: Lang, active: &str) -> String {
    match lang {
        Lang::Ja => format!("Wi-Fi、{active}に接続中"),
        Lang::Es => format!("Wi-Fi, conectado a {active}"),
        Lang::It => format!("Wi-Fi, connesso a {active}"),
        Lang::En => format!("Wi-Fi, connected to {active}"),
    }
}

pub fn wifi_settings(lang: Lang) -> &'static str {
    t(
        lang,
        "Wi-Fi Settings…",
        "Impostazioni Wi-Fi…",
        "Ajustes de Wi-Fi…",
        "Wi-Fi 設定…",
    )
}

pub fn wifi_disconnect(lang: Lang, name: &str) -> String {
    match lang {
        Lang::Ja => format!("{name}から切断"),
        Lang::Es => format!("Desconectar de {name}"),
        Lang::It => format!("Disconnetti da {name}"),
        Lang::En => format!("Disconnect from {name}"),
    }
}

pub fn wifi_connect(lang: Lang, name: &str) -> String {
    match lang {
        Lang::Ja => format!("{name}に接続"),
        Lang::Es => format!("Conectar a {name}"),
        Lang::It => format!("Connetti a {name}"),
        Lang::En => format!("Connect to {name}"),
    }
}

pub fn bluetooth_title(lang: Lang) -> &'static str {
    t(lang, "Bluetooth", "Bluetooth", "Bluetooth", "Bluetooth")
}

pub fn bluetooth_unavailable(lang: Lang) -> &'static str {
    t(
        lang,
        "Bluetooth, unavailable",
        "Bluetooth, non disponibile",
        "Bluetooth, no disponible",
        "Bluetooth 利用不可",
    )
}

pub fn bluetooth_off(lang: Lang) -> &'static str {
    t(
        lang,
        "Bluetooth, off",
        "Bluetooth, disattivato",
        "Bluetooth, desactivado",
        "Bluetooth オフ",
    )
}

pub fn bluetooth_on(lang: Lang) -> &'static str {
    t(
        lang,
        "Bluetooth, on",
        "Bluetooth, attivo",
        "Bluetooth, activado",
        "Bluetooth オン",
    )
}

pub fn bluetooth_connected_to(lang: Lang, name: &str) -> String {
    match lang {
        Lang::Ja => format!("Bluetooth、{name}に接続中"),
        Lang::Es => format!("Bluetooth, conectado a {name}"),
        Lang::It => format!("Bluetooth, connesso a {name}"),
        Lang::En => format!("Bluetooth, connected to {name}"),
    }
}

pub fn bluetooth_settings(lang: Lang) -> &'static str {
    t(
        lang,
        "Bluetooth Settings…",
        "Impostazioni Bluetooth…",
        "Ajustes de Bluetooth…",
        "Bluetooth 設定…",
    )
}

pub fn bluetooth_disconnect(lang: Lang, name: &str) -> String {
    match lang {
        Lang::Ja => format!("{name}から切断"),
        Lang::Es => format!("Desconectar {name}"),
        Lang::It => format!("Disconnetti {name}"),
        Lang::En => format!("Disconnect {name}"),
    }
}

pub fn bluetooth_connect(lang: Lang, name: &str) -> String {
    match lang {
        Lang::Ja => format!("{name}に接続"),
        Lang::Es => format!("Conectar {name}"),
        Lang::It => format!("Connetti {name}"),
        Lang::En => format!("Connect {name}"),
    }
}

pub fn unavailable(lang: Lang) -> &'static str {
    t(
        lang,
        "Unavailable",
        "Non disponibile",
        "No disponible",
        "利用できません",
    )
}

pub fn searching_networks(lang: Lang) -> &'static str {
    t(
        lang,
        "Searching for networks…",
        "Ricerca reti…",
        "Buscando redes…",
        "ネットワークを検索中…",
    )
}

pub fn known_networks(lang: Lang) -> &'static str {
    t(
        lang,
        "Known Networks",
        "Reti conosciute",
        "Redes conocidas",
        "接続したことのあるネットワーク",
    )
}

pub fn other_networks(lang: Lang) -> &'static str {
    t(
        lang,
        "Other Networks",
        "Altre reti",
        "Otras redes",
        "ほかのネットワーク",
    )
}

pub fn networks(lang: Lang) -> &'static str {
    t(lang, "Networks", "Reti", "Redes", "ネットワーク")
}

pub fn saved_devices(lang: Lang) -> &'static str {
    t(
        lang,
        "Saved Devices",
        "Dispositivi salvati",
        "Dispositivos guardados",
        "登録済みのデバイス",
    )
}

pub fn nearby_devices(lang: Lang) -> &'static str {
    t(
        lang,
        "Nearby Devices",
        "Dispositivi vicini",
        "Dispositivos cercanos",
        "近くのデバイス",
    )
}

pub fn searching_devices(lang: Lang) -> &'static str {
    t(
        lang,
        "Searching for devices…",
        "Ricerca dispositivi…",
        "Buscando dispositivos…",
        "デバイスを検索中…",
    )
}

pub fn no_devices_found(lang: Lang) -> &'static str {
    t(
        lang,
        "No devices found",
        "Nessun dispositivo",
        "No se encontraron dispositivos",
        "デバイスが見つかりません",
    )
}

pub fn battery_title(lang: Lang) -> &'static str {
    t(lang, "Battery", "Batteria", "Batería", "バッテリー")
}

pub fn charging(lang: Lang) -> &'static str {
    t(lang, "Charging", "In carica", "Cargando", "充電中")
}

pub fn fully_charged(lang: Lang) -> &'static str {
    t(
        lang,
        "Fully Charged",
        "Carica completa",
        "Carga completa",
        "充電完了",
    )
}

pub fn on_battery(lang: Lang) -> &'static str {
    t(
        lang,
        "On Battery",
        "A batteria",
        "En uso",
        "バッテリー使用中",
    )
}

pub fn system_manager(lang: Lang) -> &'static str {
    t(
        lang,
        "System Manager…",
        "Gestione sistema…",
        "Gestión del sistema…",
        "システム管理…",
    )
}

pub fn power_settings(lang: Lang) -> &'static str {
    t(
        lang,
        "Power Settings…",
        "Impostazioni batteria…",
        "Ajustes de energía…",
        "電源設定…",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_detection_matches_two_char_prefix() {
        assert_eq!(Lang::from_language_names(&["ja_JP.UTF-8", "en_US"]), Lang::Ja);
        assert_eq!(Lang::from_language_names(&["it_IT"]), Lang::It);
        assert_eq!(Lang::from_language_names(&["es_ES.UTF-8"]), Lang::Es);
        assert_eq!(Lang::from_language_names(&["en_US.UTF-8"]), Lang::En);
        assert_eq!(Lang::from_language_names(&["fr_FR"]), Lang::En);
        assert_eq!(Lang::from_language_names::<&str>(&[]), Lang::En);
    }

    #[test]
    fn japanese_translations_match_nixos_patch() {
        let ja = Lang::Ja;
        assert_eq!(control_center(ja), "コントロールセンター");
        assert_eq!(wifi_off(ja), "Wi-Fi オフ");
        assert_eq!(wifi_not_connected(ja), "Wi-Fi 未接続");
        assert_eq!(wifi_connected_to(ja, "HomeNet"), "Wi-Fi、HomeNetに接続中");
        assert_eq!(wifi_settings(ja), "Wi-Fi 設定…");
        assert_eq!(wifi_disconnect(ja, "Cafe"), "Cafeから切断");
        assert_eq!(wifi_connect(ja, "Cafe"), "Cafeに接続");
        assert_eq!(bluetooth_unavailable(ja), "Bluetooth 利用不可");
        assert_eq!(bluetooth_off(ja), "Bluetooth オフ");
        assert_eq!(bluetooth_on(ja), "Bluetooth オン");
        assert_eq!(bluetooth_connected_to(ja, "AirPods"), "Bluetooth、AirPodsに接続中");
        assert_eq!(bluetooth_settings(ja), "Bluetooth 設定…");
        assert_eq!(bluetooth_disconnect(ja, "Mouse"), "Mouseから切断");
        assert_eq!(bluetooth_connect(ja, "Mouse"), "Mouseに接続");
        assert_eq!(unavailable(ja), "利用できません");
        assert_eq!(searching_networks(ja), "ネットワークを検索中…");
        assert_eq!(known_networks(ja), "接続したことのあるネットワーク");
        assert_eq!(other_networks(ja), "ほかのネットワーク");
        assert_eq!(networks(ja), "ネットワーク");
        assert_eq!(saved_devices(ja), "登録済みのデバイス");
        assert_eq!(nearby_devices(ja), "近くのデバイス");
        assert_eq!(searching_devices(ja), "デバイスを検索中…");
        assert_eq!(no_devices_found(ja), "デバイスが見つかりません");
        assert_eq!(battery_title(ja), "バッテリー");
        assert_eq!(charging(ja), "充電中");
        assert_eq!(fully_charged(ja), "充電完了");
        assert_eq!(on_battery(ja), "バッテリー使用中");
        assert_eq!(system_manager(ja), "システム管理…");
        assert_eq!(power_settings(ja), "電源設定…");
    }

    #[test]
    fn italian_and_spanish_translations_work() {
        assert_eq!(wifi_settings(Lang::It), "Impostazioni Wi-Fi…");
        assert_eq!(wifi_settings(Lang::Es), "Ajustes de Wi-Fi…");
        assert_eq!(power_settings(Lang::It), "Impostazioni batteria…");
        assert_eq!(power_settings(Lang::Es), "Ajustes de energía…");
        assert_eq!(system_manager(Lang::It), "Gestione sistema…");
        assert_eq!(system_manager(Lang::Es), "Gestión del sistema…");
    }
}
