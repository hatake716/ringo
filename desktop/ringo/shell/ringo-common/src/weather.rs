//! Shared weather location preset catalog, Open-Meteo URL builders, and
//! geocoding search response parser for Notch, Desktop Widgets, and System Settings.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_WEATHER_NAME: &str = "東京";
pub const DEFAULT_WEATHER_LATITUDE: f64 = 35.6762;
pub const DEFAULT_WEATHER_LONGITUDE: f64 = 139.6503;
pub const DEFAULT_WEATHER_TIMEZONE: &str = "Asia/Tokyo";

/// Selected geographic location for Open-Meteo weather forecasts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherLocation {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub timezone: String,
}

impl Default for WeatherLocation {
    fn default() -> Self {
        Self {
            name: DEFAULT_WEATHER_NAME.to_string(),
            latitude: DEFAULT_WEATHER_LATITUDE,
            longitude: DEFAULT_WEATHER_LONGITUDE,
            timezone: DEFAULT_WEATHER_TIMEZONE.to_string(),
        }
    }
}

/// Returns the default Tokyo weather location.
pub fn default_weather_location() -> WeatherLocation {
    WeatherLocation::default()
}

impl WeatherLocation {
    /// Normalizes text fields and validates finite geographic coordinates,
    /// falling back to Tokyo defaults when required fields are invalid.
    pub fn sanitized(mut self) -> Self {
        self.name = self.name.trim().to_string();
        let valid_coords = self.latitude.is_finite()
            && self.longitude.is_finite()
            && (-90.0..=90.0).contains(&self.latitude)
            && (-180.0..=180.0).contains(&self.longitude);
        if self.name.is_empty() || !valid_coords {
            return Self::default();
        }
        self.timezone = self.timezone.trim().to_string();
        if self.timezone.is_empty() {
            self.timezone = "auto".to_string();
        }
        self
    }
}

/// Built-in weather forecast region preset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherPreset {
    pub name: &'static str,
    pub label: &'static str,
    pub latitude: f64,
    pub longitude: f64,
    pub timezone: &'static str,
}

impl WeatherPreset {
    pub fn to_location(self) -> WeatherLocation {
        WeatherLocation {
            name: self.name.to_string(),
            latitude: self.latitude,
            longitude: self.longitude,
            timezone: self.timezone.to_string(),
        }
    }
}

/// All 47 Japanese prefectural capitals plus major international cities.
pub const WEATHER_PRESETS: &[WeatherPreset] = &[
    WeatherPreset { name: "東京", label: "東京（東京都）", latitude: 35.6762, longitude: 139.6503, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "札幌", label: "札幌（北海道）", latitude: 43.0621, longitude: 141.3544, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "青森", label: "青森（青森県）", latitude: 40.8244, longitude: 140.7400, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "盛岡", label: "盛岡（岩手県）", latitude: 39.7036, longitude: 141.1527, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "仙台", label: "仙台（宮城県）", latitude: 38.2688, longitude: 140.8721, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "秋田", label: "秋田（秋田県）", latitude: 39.7186, longitude: 140.1024, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "山形", label: "山形（山形県）", latitude: 38.2404, longitude: 140.3636, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "福島", label: "福島（福島県）", latitude: 37.7503, longitude: 140.4676, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "水戸", label: "水戸（茨城県）", latitude: 36.3418, longitude: 140.4468, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "宇都宮", label: "宇都宮（栃木県）", latitude: 36.5657, longitude: 139.8836, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "前橋", label: "前橋（群馬県）", latitude: 36.3911, longitude: 139.0608, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "さいたま", label: "さいたま（埼玉県）", latitude: 35.8617, longitude: 139.6455, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "千葉", label: "千葉（千葉県）", latitude: 35.6050, longitude: 140.1233, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "横浜", label: "横浜（神奈川県）", latitude: 35.4437, longitude: 139.6380, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "新潟", label: "新潟（新潟県）", latitude: 37.9026, longitude: 139.0236, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "富山", label: "富山（富山県）", latitude: 36.6953, longitude: 137.2113, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "金沢", label: "金沢（石川県）", latitude: 36.5947, longitude: 136.6256, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "福井", label: "福井（福井県）", latitude: 36.0652, longitude: 136.2216, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "甲府", label: "甲府（山梨県）", latitude: 35.6642, longitude: 138.5684, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "長野", label: "長野（長野県）", latitude: 36.6513, longitude: 138.1810, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "岐阜", label: "岐阜（岐阜県）", latitude: 35.3912, longitude: 136.7223, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "静岡", label: "静岡（静岡県）", latitude: 34.9769, longitude: 138.3831, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "名古屋", label: "名古屋（愛知県）", latitude: 35.1815, longitude: 136.9066, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "津", label: "津（三重県）", latitude: 34.7303, longitude: 136.5086, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "大津", label: "大津（滋賀県）", latitude: 35.0045, longitude: 135.8686, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "京都", label: "京都（京都府）", latitude: 35.0116, longitude: 135.7681, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "大阪", label: "大阪（大阪府）", latitude: 34.6937, longitude: 135.5023, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "神戸", label: "神戸（兵庫県）", latitude: 34.6901, longitude: 135.1955, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "奈良", label: "奈良（奈良県）", latitude: 34.6851, longitude: 135.8048, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "和歌山", label: "和歌山（和歌山県）", latitude: 34.2260, longitude: 135.1675, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "鳥取", label: "鳥取（鳥取県）", latitude: 35.5036, longitude: 134.2383, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "松江", label: "松江（島根県）", latitude: 35.4723, longitude: 133.0505, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "岡山", label: "岡山（岡山県）", latitude: 34.6618, longitude: 133.9344, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "広島", label: "広島（広島県）", latitude: 34.3963, longitude: 132.4594, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "山口", label: "山口（山口県）", latitude: 34.1858, longitude: 131.4714, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "徳島", label: "徳島（徳島県）", latitude: 34.0658, longitude: 134.5593, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "高松", label: "高松（香川県）", latitude: 34.3401, longitude: 134.0434, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "松山", label: "松山（愛媛県）", latitude: 33.8416, longitude: 132.7657, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "高知", label: "高知（高知県）", latitude: 33.5597, longitude: 133.5311, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "福岡", label: "福岡（福岡県）", latitude: 33.5902, longitude: 130.4017, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "佐賀", label: "佐賀（佐賀県）", latitude: 33.2494, longitude: 130.2988, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "長崎", label: "長崎（長崎県）", latitude: 32.7503, longitude: 129.8777, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "熊本", label: "熊本（熊本県）", latitude: 32.7898, longitude: 130.7417, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "大分", label: "大分（大分県）", latitude: 33.2382, longitude: 131.6126, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "宮崎", label: "宮崎（宮崎県）", latitude: 31.9111, longitude: 131.4239, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "鹿児島", label: "鹿児島（鹿児島県）", latitude: 31.5966, longitude: 130.5571, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "那覇", label: "那覇（沖縄県）", latitude: 26.2124, longitude: 127.6809, timezone: "Asia/Tokyo" },
    WeatherPreset { name: "ロンドン", label: "ロンドン（イギリス）", latitude: 51.5074, longitude: -0.1278, timezone: "Europe/London" },
    WeatherPreset { name: "ニューヨーク", label: "ニューヨーク（アメリカ）", latitude: 40.7128, longitude: -74.0060, timezone: "America/New_York" },
    WeatherPreset { name: "サンフランシスコ", label: "サンフランシスコ（アメリカ）", latitude: 37.7749, longitude: -122.4194, timezone: "America/Los_Angeles" },
    WeatherPreset { name: "パリ", label: "パリ（フランス）", latitude: 48.8566, longitude: 2.3522, timezone: "Europe/Paris" },
    WeatherPreset { name: "シンガポール", label: "シンガポール", latitude: 1.3521, longitude: 103.8198, timezone: "Asia/Singapore" },
    WeatherPreset { name: "ソウル", label: "ソウル（韓国）", latitude: 37.5665, longitude: 126.9780, timezone: "Asia/Seoul" },
    WeatherPreset { name: "台北", label: "台北（台湾）", latitude: 25.0330, longitude: 121.5654, timezone: "Asia/Taipei" },
    WeatherPreset { name: "シドニー", label: "シドニー（オーストラリア）", latitude: -33.8688, longitude: 151.2093, timezone: "Australia/Sydney" },
];

/// Returns the matching index inside [`WEATHER_PRESETS`] if `loc` matches a preset.
pub fn preset_index_for(loc: &WeatherLocation) -> Option<usize> {
    WEATHER_PRESETS.iter().position(|p| {
        p.name == loc.name
            && (p.latitude - loc.latitude).abs() < 0.05
            && (p.longitude - loc.longitude).abs() < 0.05
    })
}

/// Formats a human-readable Japanese summary such as `東京（北緯 35.68° / 東経 139.65°）`.
pub fn format_location_summary(loc: &WeatherLocation) -> String {
    let lat_dir = if loc.latitude >= 0.0 { "北緯" } else { "南緯" };
    let lon_dir = if loc.longitude >= 0.0 { "東経" } else { "西経" };
    format!(
        "{}（{} {:.2}° / {} {:.2}°）",
        loc.name,
        lat_dir,
        loc.latitude.abs(),
        lon_dir,
        loc.longitude.abs(),
    )
}

/// Percent-encodes UTF-8 strings per RFC 3986 unreserved characters.
pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 3);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Builds the Open-Meteo `/v1/forecast` URL for the given location.
pub fn open_meteo_forecast_url(loc: &WeatherLocation) -> String {
    let tz = if loc.timezone.trim().is_empty() {
        "auto"
    } else {
        loc.timezone.trim()
    };
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}&current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m&daily=temperature_2m_max,temperature_2m_min,precipitation_probability_max&wind_speed_unit=ms&forecast_days=1&timezone={}",
        loc.latitude,
        loc.longitude,
        percent_encode(tz),
    )
}

/// Builds the Open-Meteo geocoding search URL for a city query, or `None` if empty.
pub fn open_meteo_geocoding_url(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=8&language=ja&format=json",
        percent_encode(trimmed),
    ))
}

/// A parsed Open-Meteo geocoding candidate suitable for UI display and persistence.
#[derive(Debug, Clone, PartialEq)]
pub struct WeatherSearchResult {
    pub location: WeatherLocation,
    pub subtitle: String,
}

/// Parses Open-Meteo geocoding JSON responses into validated candidates.
pub fn parse_geocoding_response(bytes: &[u8]) -> Vec<WeatherSearchResult> {
    let Ok(val) = serde_json::from_slice::<Value>(bytes) else {
        return Vec::new();
    };
    let Some(arr) = val.get("results").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(name) = item
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(lat) = item
            .get("latitude")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite() && (-90.0..=90.0).contains(v))
        else {
            continue;
        };
        let Some(lon) = item
            .get("longitude")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite() && (-180.0..=180.0).contains(v))
        else {
            continue;
        };
        let timezone = item
            .get("timezone")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("auto")
            .to_string();

        let admin1 = item
            .get("admin1")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let country = item
            .get("country")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let subtitle = match (admin1, country) {
            (Some(a), Some(c)) if a != c => format!("{a}・{c}"),
            (Some(a), _) => a.to_string(),
            (None, Some(c)) => c.to_string(),
            (None, None) => String::new(),
        };

        out.push(WeatherSearchResult {
            location: WeatherLocation {
                name: name.to_string(),
                latitude: lat,
                longitude: lon,
                timezone,
            }
            .sanitized(),
            subtitle,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn weather_presets_cover_47_prefectures_and_international_cities() {
        assert_eq!(WEATHER_PRESETS.len(), 55);
        assert_eq!(preset_index_for(&default_weather_location()), Some(0));

        let mut names = HashSet::new();
        for p in WEATHER_PRESETS {
            assert!(names.insert(p.name), "duplicate preset name: {}", p.name);
            assert!(p.latitude.is_finite() && (-90.0..=90.0).contains(&p.latitude));
            assert!(p.longitude.is_finite() && (-180.0..=180.0).contains(&p.longitude));
            assert!(!p.timezone.is_empty());
        }
        assert!(WEATHER_PRESETS.iter().any(|p| p.name == "札幌"));
        assert!(WEATHER_PRESETS.iter().any(|p| p.name == "那覇"));
        assert!(WEATHER_PRESETS.iter().any(|p| p.name == "ロンドン"));
    }

    #[test]
    fn weather_location_sanitizes_invalid_fields() {
        let fallback = WeatherLocation {
            name: "   ".to_string(),
            latitude: 35.0,
            longitude: 139.0,
            timezone: "Asia/Tokyo".to_string(),
        }
        .sanitized();
        assert_eq!(fallback, WeatherLocation::default());

        let nan_coords = WeatherLocation {
            name: "Osaka".to_string(),
            latitude: f64::NAN,
            longitude: 135.5,
            timezone: "Asia/Tokyo".to_string(),
        }
        .sanitized();
        assert_eq!(nan_coords, WeatherLocation::default());

        let out_of_range = WeatherLocation {
            name: "Bad".to_string(),
            latitude: 95.0,
            longitude: 135.0,
            timezone: "Asia/Tokyo".to_string(),
        }
        .sanitized();
        assert_eq!(out_of_range, WeatherLocation::default());

        let empty_tz = WeatherLocation {
            name: " 浜松 ".to_string(),
            latitude: 34.7108,
            longitude: 137.7261,
            timezone: "".to_string(),
        }
        .sanitized();
        assert_eq!(empty_tz.name, "浜松");
        assert_eq!(empty_tz.timezone, "auto");
    }

    #[test]
    fn urls_and_summary_handle_encoding_and_hemispheres() {
        let tokyo = default_weather_location();
        let url = open_meteo_forecast_url(&tokyo);
        assert!(url.contains("latitude=35.6762&longitude=139.6503"));
        assert!(url.contains("timezone=Asia%2FTokyo"));
        assert_eq!(
            format_location_summary(&tokyo),
            "東京（北緯 35.68° / 東経 139.65°）"
        );

        let ny = WEATHER_PRESETS
            .iter()
            .find(|p| p.name == "ニューヨーク")
            .unwrap()
            .to_location();
        assert_eq!(
            format_location_summary(&ny),
            "ニューヨーク（北緯 40.71° / 西経 74.01°）"
        );

        let sydney = WEATHER_PRESETS
            .iter()
            .find(|p| p.name == "シドニー")
            .unwrap()
            .to_location();
        assert_eq!(
            format_location_summary(&sydney),
            "シドニー（南緯 33.87° / 東経 151.21°）"
        );

        assert!(open_meteo_geocoding_url("   ").is_none());
        let search = open_meteo_geocoding_url("札幌").unwrap();
        assert_eq!(
            search,
            "https://geocoding-api.open-meteo.com/v1/search?name=%E6%9C%AD%E5%B9%8C&count=8&language=ja&format=json"
        );
    }

    #[test]
    fn geocoding_parser_extracts_valid_results_and_skips_bad_entries() {
        let json = r#"{
          "results": [
            {
              "name": "浜松",
              "latitude": 34.7108,
              "longitude": 137.7261,
              "timezone": "Asia/Tokyo",
              "admin1": "静岡県",
              "country": "日本"
            },
            {
              "name": "",
              "latitude": 10.0,
              "longitude": 10.0
            },
            {
              "name": "InvalidCoords",
              "latitude": 120.0,
              "longitude": 10.0
            }
          ]
        }"#
        .as_bytes();
        let results = parse_geocoding_response(json);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].location.name, "浜松");
        assert_eq!(results[0].location.timezone, "Asia/Tokyo");
        assert_eq!(results[0].subtitle, "静岡県・日本");
        assert!(parse_geocoding_response(b"{}").is_empty());
    }
}
