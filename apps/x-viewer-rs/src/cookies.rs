//! Per-column persistent WebKit `NetworkSession` setup and primary-to-secondary
//! X/Twitter cookie mirroring.

use std::cell::{Cell, RefCell};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use webkit6::prelude::*;

use crate::core::is_auth_domain;

pub fn create_sessions(user_data: &Path) -> Vec<webkit6::NetworkSession> {
    if let Some(ctx) = webkit6::WebContext::default() {
        ctx.set_preferred_languages(&["ja", "en-US", "en"]);
        ctx.set_spell_checking_enabled(false);
    }
    let mut mps = webkit6::MemoryPressureSettings::new();
    mps.set_memory_limit(512);
    mps.set_kill_threshold(0.0);
    mps.set_strict_threshold(0.75);
    mps.set_conservative_threshold(0.5);
    mps.set_poll_interval(30.0);
    webkit6::NetworkSession::set_memory_pressure_settings(&mut mps);
    let partitions_root = user_data.join("partitions");
    (0..3)
        .map(|index| {
            let part_dir = partitions_root.join(format!("x-column-{index}"));
            let data_dir = part_dir.join("data");
            let cache_dir = part_dir.join("cache");
            let _ = fs::create_dir_all(&data_dir);
            let _ = fs::create_dir_all(&cache_dir);
            let _ = fs::set_permissions(&part_dir, fs::Permissions::from_mode(0o700));
            let session = webkit6::NetworkSession::new(
                Some(&data_dir.to_string_lossy()),
                Some(&cache_dir.to_string_lossy()),
            );
            session.set_itp_enabled(false);
            session.set_persistent_credential_storage_enabled(true);
            session.connect_download_started(|_, dl| dl.cancel());
            if let Some(cm) = session.cookie_manager() {
                let sqlite = part_dir.join("cookies.sqlite");
                cm.set_persistent_storage(
                    &sqlite.to_string_lossy(),
                    webkit6::CookiePersistentStorage::Sqlite,
                );
                cm.set_accept_policy(webkit6::CookieAcceptPolicy::Always);
            }
            session
        })
        .collect()
}

pub fn cookie_key_parts(domain: &str, path: &str, name: &str) -> String {
    format!("{domain}|{path}|{name}")
}

fn cookie_key(cookie: &mut webkit6::soup::Cookie) -> String {
    let domain = cookie.domain().map(|s| s.to_string()).unwrap_or_default();
    let path = cookie.path().map(|s| s.to_string()).unwrap_or_default();
    let name = cookie.name().map(|s| s.to_string()).unwrap_or_default();
    cookie_key_parts(&domain, &path, &name)
}

fn cookie_domain(cookie: &mut webkit6::soup::Cookie) -> String {
    cookie.domain().map(|s| s.to_string()).unwrap_or_default()
}

pub fn cookie_value_signature(
    domain: &str,
    path: &str,
    name: &str,
    value: &str,
    secure: bool,
    http_only: bool,
) -> String {
    format!("{domain}|{path}|{name}={value}|s={secure}|h={http_only}")
}

pub fn auth_token_signature(domain: &str, path: &str, value: &str) -> String {
    format!("{domain}|{path}={value}")
}

fn cookie_signature(cookie: &mut webkit6::soup::Cookie) -> String {
    let domain = cookie.domain().map(|s| s.to_string()).unwrap_or_default();
    let path = cookie.path().map(|s| s.to_string()).unwrap_or_default();
    let name = cookie.name().map(|s| s.to_string()).unwrap_or_default();
    let value = cookie.value().map(|s| s.to_string()).unwrap_or_default();
    let secure = cookie.is_secure();
    let http_only = cookie.is_http_only();
    cookie_value_signature(&domain, &path, &name, &value, secure, http_only)
}

async fn mirror_once(
    sessions: &[webkit6::NetworkSession],
) -> Result<Option<String>, webkit6::glib::Error> {
    let Some(cm0) = sessions[0].cookie_manager() else {
        return Ok(None);
    };
    let all0 = cm0.all_cookies_future().await?;
    let mut primary: Vec<(String, String, webkit6::soup::Cookie)> = Vec::new();
    let mut auth_sigs: Vec<String> = Vec::new();

    for mut cookie in all0 {
        let dom = cookie_domain(&mut cookie);
        if !is_auth_domain(&dom) {
            continue;
        }
        let key = cookie_key(&mut cookie);
        let sig = cookie_signature(&mut cookie);
        if cookie.name().as_deref() == Some("auth_token") {
            let path = cookie.path().map(|s| s.to_string()).unwrap_or_default();
            let val = cookie.value().map(|s| s.to_string()).unwrap_or_default();
            auth_sigs.push(auth_token_signature(&dom, &path, &val));
        }
        primary.push((key, sig, cookie));
    }
    auth_sigs.sort();
    let auth_token_sig = (!auth_sigs.is_empty()).then(|| auth_sigs.join("\n"));

    for session in &sessions[1..] {
        let Some(cm) = session.cookie_manager() else {
            continue;
        };
        let existing_all = cm.all_cookies_future().await?;
        let mut existing_sigs: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        for mut item in existing_all {
            let dom = cookie_domain(&mut item);
            if !is_auth_domain(&dom) {
                continue;
            }
            let key = cookie_key(&mut item);
            if !primary.iter().any(|(pk, _, _)| pk == &key) {
                let _ = cm.delete_cookie_future(&item).await;
            } else {
                existing_sigs.insert(key, cookie_signature(&mut item));
            }
        }

        for (key, sig, cookie) in &primary {
            if existing_sigs.get(key) != Some(sig) {
                let _ = cm.add_cookie_future(cookie).await;
            }
        }
    }

    Ok(auth_token_sig)
}

pub struct CookieSyncHandle {
    stopped: Rc<Cell<bool>>,
    debounce_source: Rc<RefCell<Option<glib::SourceId>>>,
    sync_debounce_source: Rc<RefCell<Option<glib::SourceId>>>,
    signal_id: Option<(webkit6::CookieManager, glib::SignalHandlerId)>,
}

impl CookieSyncHandle {
    pub fn stop(&mut self) {
        self.stopped.set(true);
        if let Some(src) = self.debounce_source.borrow_mut().take() {
            src.remove();
        }
        if let Some(src) = self.sync_debounce_source.borrow_mut().take() {
            src.remove();
        }
        if let Some((cm, id)) = self.signal_id.take() {
            cm.disconnect(id);
        }
    }
}

pub fn connect_cookies<F, E>(
    sessions: Vec<webkit6::NetworkSession>,
    on_auth_change: F,
    on_error: E,
) -> CookieSyncHandle
where
    F: Fn() + 'static,
    E: Fn(&str) + 'static,
{
    let stopped = Rc::new(Cell::new(false));
    let running = Rc::new(Cell::new(false));
    let dirty = Rc::new(Cell::new(false));
    let pending_initial = Rc::new(Cell::new(true));
    let last_auth_sig: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let debounce_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let sync_debounce_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));

    let on_auth_rc: Rc<dyn Fn()> = Rc::new(on_auth_change);
    let on_err_rc: Rc<dyn Fn(&str)> = Rc::new(on_error);

    let trigger_sync: Rc<dyn Fn(bool)> = {
        let sessions = sessions.clone();
        let stopped = Rc::clone(&stopped);
        let running = Rc::clone(&running);
        let dirty = Rc::clone(&dirty);
        let pending_initial = Rc::clone(&pending_initial);
        let last_auth_sig = Rc::clone(&last_auth_sig);
        let debounce_source = Rc::clone(&debounce_source);
        let on_auth_rc = Rc::clone(&on_auth_rc);
        let on_err_rc = Rc::clone(&on_err_rc);

        Rc::new(move |is_initial: bool| {
            if stopped.get() {
                return;
            }
            if !is_initial {
                pending_initial.set(false);
            }
            dirty.set(true);
            if running.get() {
                return;
            }
            running.set(true);

            let sessions = sessions.clone();
            let stopped = Rc::clone(&stopped);
            let running = Rc::clone(&running);
            let dirty = Rc::clone(&dirty);
            let pending_initial = Rc::clone(&pending_initial);
            let last_auth_sig = Rc::clone(&last_auth_sig);
            let debounce_source = Rc::clone(&debounce_source);
            let on_auth_rc = Rc::clone(&on_auth_rc);
            let on_err_rc = Rc::clone(&on_err_rc);

            glib::MainContext::default().spawn_local(async move {
                while dirty.replace(false) {
                    if stopped.get() {
                        break;
                    }
                    let was_initial = pending_initial.replace(false);
                    match mirror_once(&sessions).await {
                        Ok(auth_sig) => {
                            let mut prev = last_auth_sig.borrow_mut();
                            if was_initial {
                                *prev = auth_sig;
                            } else if *prev != auth_sig {
                                *prev = auth_sig;
                                if let Some(old) = debounce_source.borrow_mut().take() {
                                    old.remove();
                                }
                                let stopped_t = Rc::clone(&stopped);
                                let on_auth_t = Rc::clone(&on_auth_rc);
                                let ds_t = Rc::clone(&debounce_source);
                                let sid = glib::timeout_add_local_once(
                                    Duration::from_millis(900),
                                    move || {
                                        *ds_t.borrow_mut() = None;
                                        if !stopped_t.get() {
                                            on_auth_t();
                                        }
                                    },
                                );
                                *debounce_source.borrow_mut() = Some(sid);
                            }
                        }
                        Err(err) => {
                            on_err_rc(&err.to_string());
                        }
                    }
                }
                running.set(false);
            });
        })
    };

    // Initial sync
    trigger_sync(true);

    let signal_id = sessions[0].cookie_manager().map(|cm| {
        let trigger = Rc::clone(&trigger_sync);
        let stopped_c = Rc::clone(&stopped);
        let sds = Rc::clone(&sync_debounce_source);
        let id = cm.connect_changed(move |_| {
            if stopped_c.get() {
                return;
            }
            if let Some(old) = sds.borrow_mut().take() {
                old.remove();
            }
            let trigger_t = Rc::clone(&trigger);
            let stopped_t = Rc::clone(&stopped_c);
            let sds_t = Rc::clone(&sds);
            let sid = glib::timeout_add_local_once(Duration::from_millis(450), move || {
                *sds_t.borrow_mut() = None;
                if !stopped_t.get() {
                    trigger_t(false);
                }
            });
            *sds.borrow_mut() = Some(sid);
        });
        (cm, id)
    });

    CookieSyncHandle {
        stopped,
        debounce_source,
        sync_debounce_source,
        signal_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_key_parts_preserve_domain_path_and_name() {
        assert_eq!(cookie_key_parts(".x.com", "/", "auth_token"), ".x.com|/|auth_token");
        assert_eq!(cookie_key_parts("x.com", "/home", "ct0"), "x.com|/home|ct0");
    }

    #[test]
    fn cookie_value_and_auth_signatures_ignore_expiry_and_track_changes() {
        let s1 = cookie_value_signature(".x.com", "/", "ct0", "abc", true, false);
        let s2 = cookie_value_signature(".x.com", "/", "ct0", "abc", true, false);
        assert_eq!(s1, s2);
        assert_ne!(
            s1,
            cookie_value_signature(".x.com", "/", "ct0", "def", true, false)
        );
        assert_ne!(
            s1,
            cookie_value_signature(".x.com", "/", "ct0", "abc", false, false)
        );
        assert_ne!(
            s1,
            cookie_value_signature(".x.com", "/", "ct0", "abc", true, true)
        );

        let a1 = auth_token_signature(".x.com", "/", "tok1");
        assert_eq!(a1, auth_token_signature(".x.com", "/", "tok1"));
        assert_ne!(a1, auth_token_signature(".x.com", "/", "tok2"));
        assert_ne!(a1, auth_token_signature("x.com", "/", "tok1"));
    }
}
