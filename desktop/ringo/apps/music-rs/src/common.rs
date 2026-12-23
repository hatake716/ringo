//! 共通定数とログ出力。

use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

pub const APP_ID: &str = "org.nixos.Music";
pub const APP_NAME: &str = "ミュージック";
pub const VERSION: &str = "0.1.0";

pub fn log(message: &str) {
    eprintln!("cliamp-music: {message}");
}

/// プロセス起動からの単調増加時刻 (秒)。Python の time.monotonic() 相当。
pub fn monotonic_secs() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

pub fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/root".to_string())
}

pub fn xdg_config_home() -> String {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(v) if v.starts_with('/') => v,
        _ => format!("{}/.config", home_dir()),
    }
}

pub fn xdg_state_home() -> String {
    match std::env::var("XDG_STATE_HOME") {
        Ok(v) if v.starts_with('/') => v,
        _ => format!("{}/.local/state", home_dir()),
    }
}

pub fn xdg_cache_home() -> String {
    match std::env::var("XDG_CACHE_HOME") {
        Ok(v) if v.starts_with('/') => v,
        _ => format!("{}/.cache", home_dir()),
    }
}

/// 簡易イベントリスナー管理 (メインスレッド専用・再入安全)。
pub struct Listeners<T: ?Sized> {
    next_id: u64,
    items: Vec<(u64, Rc<T>)>,
}

impl<T: ?Sized> Default for Listeners<T> {
    fn default() -> Self {
        Self {
            next_id: 1,
            items: Vec::new(),
        }
    }
}

impl<T: ?Sized> Listeners<T> {
    pub fn add(&mut self, cb: Box<T>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.items.push((id, Rc::from(cb)));
        id
    }

    pub fn remove(&mut self, id: u64) {
        self.items.retain(|(i, _)| *i != id);
    }

    pub fn snapshot(&self) -> Vec<Rc<T>> {
        self.items.iter().map(|(_, cb)| Rc::clone(cb)).collect()
    }
}
