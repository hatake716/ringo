//! Online Accounts settings page via GNOME Online Accounts D-Bus
//! (`org.gnome.OnlineAccounts`) and native `libgoa-backend-1.0` dialogs.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use glib::clone;

use crate::goa;
use crate::helpers;

const GOA: &str = "org.gnome.OnlineAccounts";
const GOA_PATH: &str = "/org/gnome/OnlineAccounts";
const ACCOUNT: &str = "org.gnome.OnlineAccounts.Account";
const PROPS: &str = "org.freedesktop.DBus.Properties";

const FEATURES: &[(&str, &str, &str, &str)] = &[
    ("Mail", "MailDisabled", "メール", "mail-unread-symbolic"),
    ("Calendar", "CalendarDisabled", "カレンダー", "x-office-calendar-symbolic"),
    ("Contacts", "ContactsDisabled", "連絡先", "x-office-address-book-symbolic"),
    ("Files", "FilesDisabled", "ファイル", "folder-symbolic"),
    ("Photos", "PhotosDisabled", "写真", "image-x-generic-symbolic"),
    ("Documents", "DocumentsDisabled", "ドキュメント", "x-office-document-symbolic"),
    ("Printers", "PrintersDisabled", "プリンター", "printer-symbolic"),
    ("Todo", "TodoDisabled", "ToDo", "checkbox-checked-symbolic"),
    ("Music", "MusicDisabled", "音楽", "folder-music-symbolic"),
    ("ReadLater", "ReadLaterDisabled", "あとで読む", "bookmark-new-symbolic"),
    ("Maps", "MapsDisabled", "地図", "mark-location-symbolic"),
    ("Chat", "ChatDisabled", "チャット", "user-available-symbolic"),
    ("Ticketing", "TicketingDisabled", "認証チケット", "dialog-password-symbolic"),
];

type GoaObjects = HashMap<
    glib::variant::ObjectPath,
    HashMap<String, HashMap<String, glib::Variant>>,
>;

enum ProvidersState {
    Loading,
    Ready(Vec<goa::GoaProvider>),
    Error(String),
}

#[derive(Clone)]
struct AccountsCtx {
    root: gtk::Box,
    client: Rc<RefCell<Option<goa::GoaClient>>>,
    cancellable: gio::Cancellable,
    busy: Rc<Cell<bool>>,
    schedule_rebuild: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
}

fn session_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()
}

struct GoaAccount {
    path: String,
    id: String,
    provider_type: String,
    provider: String,
    identity: String,
    attention_needed: bool,
    is_locked: bool,
    disabled_flags: HashMap<String, bool>,
    available: HashSet<String>,
}

fn fetch_accounts() -> Vec<GoaAccount> {
    let Some(bus) = session_bus() else {
        return Vec::new();
    };
    let Ok(res) = bus.call_sync(
        Some(GOA),
        GOA_PATH,
        "org.freedesktop.DBus.ObjectManager",
        "GetManagedObjects",
        None,
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) else {
        return Vec::new();
    };
    let Some((objs,)) = res.get::<(GoaObjects,)>() else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let prefix = format!("{GOA}.");
    for (path, ifaces) in objs {
        let Some(acct) = ifaces.get(ACCOUNT) else {
            continue;
        };
        let available: HashSet<String> = ifaces
            .keys()
            .filter_map(|name| {
                if name.starts_with(&prefix) {
                    name.rsplit('.').next().map(|s| s.to_string())
                } else {
                    None
                }
            })
            .collect();
        let id = acct
            .get("Id")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        let provider_type = acct
            .get("ProviderType")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        let provider = acct
            .get("ProviderName")
            .and_then(|v| v.get::<String>())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "アカウント".to_string());
        let identity = acct
            .get("PresentationIdentity")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        let attention_needed = acct
            .get("AttentionNeeded")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        let is_locked = acct
            .get("IsLocked")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        let mut disabled_flags = HashMap::new();
        for &(_, prop, _, _) in FEATURES {
            if let Some(val) = acct.get(prop).and_then(|v| v.get::<bool>()) {
                disabled_flags.insert(prop.to_string(), val);
            }
        }
        out.push(GoaAccount {
            path: path.to_string(),
            id,
            provider_type,
            provider,
            identity,
            attention_needed,
            is_locked,
            disabled_flags,
            available,
        });
    }
    out.sort_by(|a, b| a.provider.to_lowercase().cmp(&b.provider.to_lowercase()));
    out
}

fn set_disabled(path: &str, prop: &str, disabled: bool) -> Option<String> {
    let Some(bus) = session_bus() else {
        return Some("セッションバスに接続できない".to_string());
    };
    if let Err(err) = bus.call_sync(
        Some(GOA),
        path,
        PROPS,
        "Set",
        Some(&(ACCOUNT, prop, disabled.to_variant()).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) {
        Some(helpers::dbus_short_error(&err))
    } else {
        None
    }
}

pub fn remove_confirmation_body(identity: &str) -> String {
    if identity.is_empty() {
        "このアカウントの接続情報をこの PC から削除します。サービス側のデータ自体は消えません。"
            .to_string()
    } else {
        format!(
            "{identity} の接続情報をこの PC から削除します。サービス側のデータ自体は消えません。"
        )
    }
}

fn remove_account_async<F>(path: &str, callback: F)
where
    F: FnOnce(Result<(), String>) + 'static,
{
    let Some(bus) = session_bus() else {
        callback(Err("セッションバスに接続できない".to_string()));
        return;
    };
    bus.call(
        Some(GOA),
        path,
        ACCOUNT,
        "Remove",
        None,
        None,
        gio::DBusCallFlags::NONE,
        15000,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(_) => callback(Ok(())),
            Err(err) => callback(Err(helpers::dbus_short_error(&err))),
        },
    );
}

fn parent_widget(root: &gtk::Box) -> gtk::Widget {
    root.root()
        .and_downcast::<adw::ApplicationWindow>()
        .map(|w| w.upcast::<gtk::Widget>())
        .unwrap_or_else(|| root.clone().upcast::<gtk::Widget>())
}

fn trigger_rebuild(schedule_rebuild: &Rc<RefCell<Option<Rc<dyn Fn()>>>>) {
    if let Some(cb) = schedule_rebuild.borrow().as_ref() {
        cb();
    }
}

fn with_goa_client<F>(ctx: &AccountsCtx, on_ready: F)
where
    F: FnOnce(goa::GoaClient) + 'static,
{
    if let Some(client) = ctx.client.borrow().clone() {
        on_ready(client);
        return;
    }
    let ctx_cb = ctx.clone();
    goa::GoaClient::new_async(Some(&ctx.cancellable), move |res| {
        if ctx_cb.cancellable.is_cancelled() {
            ctx_cb.busy.set(false);
            return;
        }
        match res {
            Ok(client) => {
                *ctx_cb.client.borrow_mut() = Some(client.clone());
                on_ready(client);
            }
            Err(err) => {
                ctx_cb.busy.set(false);
                if !goa::is_dismissed_error(&err) {
                    helpers::show_error_for(
                        &ctx_cb.root,
                        "オンラインアカウントサービスに接続できない",
                        &goa::format_goa_error(&err),
                    );
                }
            }
        }
    });
}

fn start_add_account(ctx: &AccountsCtx, provider: goa::GoaProvider) {
    if ctx.busy.get() {
        return;
    }
    ctx.busy.set(true);
    let ctx_inner = ctx.clone();
    with_goa_client(ctx, move |client| {
        let parent = parent_widget(&ctx_inner.root);
        let ctx_done = ctx_inner.clone();
        provider.add_account_async(&client, Some(&parent), Some(&ctx_inner.cancellable), move |res| {
            ctx_done.busy.set(false);
            match res {
                Ok(()) => trigger_rebuild(&ctx_done.schedule_rebuild),
                Err(err) => {
                    if !goa::is_dismissed_error(&err) {
                        helpers::show_error_for(
                            &ctx_done.root,
                            "アカウントを追加できなかった",
                            &goa::format_goa_error(&err),
                        );
                    }
                }
            }
        });
    });
}

fn start_refresh_account(ctx: &AccountsCtx, account_id: String, provider_type: String) {
    if ctx.busy.get() {
        return;
    }
    if account_id.is_empty() || provider_type.is_empty() {
        helpers::show_error_for(
            &ctx.root,
            "ログインし直せなかった",
            "アカウント情報が不足している",
        );
        return;
    }
    let Some(provider) = goa::GoaProvider::for_type(&provider_type) else {
        helpers::show_error_for(
            &ctx.root,
            "ログインし直せなかった",
            "このアカウントのサービスプロバイダが見つからない",
        );
        return;
    };
    ctx.busy.set(true);
    let ctx_inner = ctx.clone();
    with_goa_client(ctx, move |client| {
        let Some(object) = client.lookup_by_id(&account_id) else {
            ctx_inner.busy.set(false);
            helpers::show_error_for(
                &ctx_inner.root,
                "ログインし直せなかった",
                "対象のアカウントが見つからない",
            );
            return;
        };
        let parent = parent_widget(&ctx_inner.root);
        let ctx_done = ctx_inner.clone();
        provider.refresh_account_async(
            &client,
            &object,
            Some(&parent),
            Some(&ctx_inner.cancellable),
            move |res| {
                ctx_done.busy.set(false);
                match res {
                    Ok(()) => trigger_rebuild(&ctx_done.schedule_rebuild),
                    Err(err) => {
                        if !goa::is_dismissed_error(&err) {
                            helpers::show_error_for(
                                &ctx_done.root,
                                "ログインし直せなかった",
                                &goa::format_goa_error(&err),
                            );
                        }
                    }
                }
            },
        );
    });
}

fn account_group(ctx: &AccountsCtx, account: GoaAccount) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(&account.provider)
        .description(&account.identity)
        .build();

    if account.attention_needed {
        let row = adw::ActionRow::builder()
            .title("ログインし直す必要がある")
            .subtitle("認証の有効期限が切れているため、もう一度ログインする")
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        let refresh_btn = gtk::Button::with_label("ログインし直す");
        refresh_btn.set_valign(gtk::Align::Center);
        refresh_btn.add_css_class("suggested-action");
        let ctx_ref = ctx.clone();
        let id_ref = account.id.clone();
        let ptype_ref = account.provider_type.clone();
        refresh_btn.connect_clicked(move |_| {
            start_refresh_account(&ctx_ref, id_ref.clone(), ptype_ref.clone());
        });
        row.add_suffix(&refresh_btn);
        group.add(&row);
    }

    let mut shown = 0usize;
    for &(feature, prop, title, icon) in FEATURES {
        if !account.available.contains(feature) {
            continue;
        }
        let row = adw::SwitchRow::builder().title(title).build();
        row.add_prefix(&gtk::Image::from_icon_name(icon));
        let disabled = account.disabled_flags.get(prop).copied().unwrap_or(false);
        row.set_active(!disabled);
        let root_err = ctx.root.clone();
        let path_cb = account.path.clone();
        row.connect_active_notify(move |sw| {
            if let Some(err) = set_disabled(&path_cb, prop, !sw.is_active()) {
                helpers::show_error_for(&root_err, &format!("{title} の設定を変えられなかった"), &err);
            }
        });
        group.add(&row);
        shown += 1;
    }

    if shown == 0 {
        group.add(&adw::ActionRow::builder().title("切り替えられる機能がない").build());
    }

    let remove_subtitle = if account.is_locked {
        "このアカウントはロックされているため削除できない"
    } else {
        "この PC から接続情報を削除する"
    };
    let remove_row = adw::ActionRow::builder()
        .title("アカウントを削除")
        .subtitle(remove_subtitle)
        .build();
    let remove_btn = gtk::Button::with_label("削除");
    remove_btn.set_valign(gtk::Align::Center);
    remove_btn.add_css_class("destructive-action");
    remove_btn.set_sensitive(!account.is_locked);

    let root_rm = ctx.root.clone();
    let schedule_rm = Rc::clone(&ctx.schedule_rebuild);
    let path_rm = account.path;
    let provider_rm = account.provider;
    let identity_rm = account.identity;
    remove_btn.connect_clicked(move |btn| {
        let heading = format!("{provider_rm} アカウントを削除しますか？");
        let body = remove_confirmation_body(&identity_rm);
        let dialog = adw::AlertDialog::new(Some(&heading), Some(&body));
        dialog.add_response("cancel", "キャンセル");
        dialog.add_response("remove", "削除");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let btn_weak = btn.downgrade();
        let root_cb = root_rm.clone();
        let schedule_cb = Rc::clone(&schedule_rm);
        let path_cb = path_rm.clone();
        dialog.connect_response(None, move |_, response| {
            if response != "remove" {
                return;
            }
            if let Some(b) = btn_weak.upgrade() {
                b.set_sensitive(false);
            }
            let btn_err = btn_weak.clone();
            let root_err = root_cb.clone();
            let schedule_ok = Rc::clone(&schedule_cb);
            remove_account_async(&path_cb, move |res| match res {
                Ok(()) => trigger_rebuild(&schedule_ok),
                Err(err) => {
                    if let Some(b) = btn_err.upgrade() {
                        b.set_sensitive(true);
                    }
                    helpers::show_error_for(&root_err, "アカウントを削除できなかった", &err);
                }
            });
        });

        let parent = parent_widget(&root_rm);
        dialog.present(Some(&parent));
    });
    remove_row.add_suffix(&remove_btn);
    group.add(&remove_row);

    group
}

fn provider_row(ctx: &AccountsCtx, provider: goa::GoaProvider) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(provider.provider_name())
        .activatable(true)
        .build();
    let summary = goa::feature_summary(provider.provider_features());
    if !summary.is_empty() {
        row.set_subtitle(&summary);
    }

    let img = match provider.provider_icon() {
        Some(icon) => gtk::Image::from_gicon(&icon),
        None => gtk::Image::from_icon_name("goa-account"),
    };
    img.set_pixel_size(28);
    row.add_prefix(&img);

    let chevron = gtk::Image::from_icon_name("go-next-symbolic");
    chevron.set_pixel_size(14);
    chevron.add_css_class("settings-chevron");
    row.add_suffix(&chevron);

    let ctx_cb = ctx.clone();
    row.connect_activated(move |_| {
        start_add_account(&ctx_cb, provider.clone());
    });
    row
}

fn add_provider_groups(
    page: &adw::PreferencesPage,
    ctx: &AccountsCtx,
    state: &ProvidersState,
) {
    match state {
        ProvidersState::Loading => {
            let group = adw::PreferencesGroup::builder()
                .title("アカウントを追加")
                .build();
            group.add(
                &adw::ActionRow::builder()
                    .title("利用可能なサービスを読み込み中…")
                    .build(),
            );
            page.add(&group);
        }
        ProvidersState::Error(msg) => {
            let group = adw::PreferencesGroup::builder()
                .title("アカウントを追加")
                .build();
            group.add(
                &adw::ActionRow::builder()
                    .title("利用可能なサービスを読み込めなかった")
                    .subtitle(msg)
                    .build(),
            );
            page.add(&group);
        }
        ProvidersState::Ready(providers) => {
            if providers.is_empty() {
                let group = adw::PreferencesGroup::builder()
                    .title("アカウントを追加")
                    .build();
                group.add(
                    &adw::ActionRow::builder()
                        .title("利用可能なサービスが見つからない")
                        .build(),
                );
                page.add(&group);
                return;
            }
            let (branded, other) =
                goa::partition_branded(providers.clone(), |p| p.is_branded());
            if !branded.is_empty() {
                let group = adw::PreferencesGroup::builder()
                    .title("アカウントを追加")
                    .description("接続するサービスを選ぶ")
                    .build();
                for p in branded {
                    group.add(&provider_row(ctx, p));
                }
                page.add(&group);
                if !other.is_empty() {
                    let other_group = adw::PreferencesGroup::builder()
                        .title("その他のアカウント")
                        .build();
                    for p in other {
                        other_group.add(&provider_row(ctx, p));
                    }
                    page.add(&other_group);
                }
            } else {
                let group = adw::PreferencesGroup::builder()
                    .title("アカウントを追加")
                    .description("接続するサービスを選ぶ")
                    .build();
                for p in other {
                    group.add(&provider_row(ctx, p));
                }
                page.add(&group);
            }
        }
    }
}

pub fn build_accounts_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page_holder: Rc<RefCell<Option<adw::PreferencesPage>>> = Rc::new(RefCell::new(None));
    let rebuild_id: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let providers_state: Rc<RefCell<ProvidersState>> = Rc::new(RefCell::new(ProvidersState::Loading));
    let cancellable = gio::Cancellable::new();
    let schedule_rebuild_cell: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));

    let ctx = AccountsCtx {
        root: root.clone(),
        client: Rc::new(RefCell::new(None)),
        cancellable: cancellable.clone(),
        busy: Rc::new(Cell::new(false)),
        schedule_rebuild: Rc::clone(&schedule_rebuild_cell),
    };

    let rebuild = Rc::new(clone!(
        #[weak]
        root,
        #[strong]
        page_holder,
        #[strong]
        rebuild_id,
        #[strong]
        providers_state,
        #[strong]
        ctx,
        move || {
            *rebuild_id.borrow_mut() = None;
            if let Some(old) = page_holder.borrow_mut().take() {
                root.remove(&old);
            }
            let page = adw::PreferencesPage::new();
            page.set_vexpand(true);
            let items = fetch_accounts();
            if items.is_empty() {
                page.add(&helpers::status_group(
                    "アカウントがまだない",
                    Some("下の「アカウントを追加」から登録する"),
                ));
            } else {
                for acct in items {
                    page.add(&account_group(&ctx, acct));
                }
            }
            add_provider_groups(&page, &ctx, &providers_state.borrow());
            root.append(&page);
            *page_holder.borrow_mut() = Some(page);
        }
    ));

    let schedule_rebuild: Rc<dyn Fn()> = Rc::new(clone!(
        #[strong]
        rebuild_id,
        #[strong]
        rebuild,
        move || {
            if rebuild_id.borrow().is_some() {
                return;
            }
            let r = Rc::clone(&rebuild);
            let src = glib::timeout_add_local_once(
                std::time::Duration::from_millis(300),
                move || r(),
            );
            *rebuild_id.borrow_mut() = Some(src);
        }
    ));
    *schedule_rebuild_cell.borrow_mut() = Some(Rc::clone(&schedule_rebuild));

    rebuild();

    let ctx_client = ctx.clone();
    goa::GoaClient::new_async(Some(&cancellable), move |res| {
        if ctx_client.cancellable.is_cancelled() {
            return;
        }
        if let Ok(client) = res {
            *ctx_client.client.borrow_mut() = Some(client);
        }
    });

    let root_prov = root.downgrade();
    let cancel_prov = cancellable.clone();
    let state_prov = Rc::clone(&providers_state);
    let rebuild_prov = Rc::clone(&rebuild);
    goa::GoaProvider::get_all_async(move |res| {
        if cancel_prov.is_cancelled() || root_prov.upgrade().is_none() {
            return;
        }
        *state_prov.borrow_mut() = match res {
            Ok(list) => ProvidersState::Ready(list),
            Err(err) => ProvidersState::Error(goa::format_goa_error(&err)),
        };
        rebuild_prov();
    });

    let subs: Rc<RefCell<Vec<(gio::DBusConnection, gio::SignalSubscriptionId)>>> =
        Rc::new(RefCell::new(Vec::new()));
    if let Some(bus) = session_bus() {
        for signal in ["InterfacesAdded", "InterfacesRemoved"] {
            let sched = Rc::clone(&schedule_rebuild);
            let sub = bus.signal_subscribe(
                Some(GOA),
                Some("org.freedesktop.DBus.ObjectManager"),
                Some(signal),
                Some(GOA_PATH),
                None,
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, _, _| sched(),
            );
            subs.borrow_mut().push((bus.clone(), sub));
        }
    }

    let rebuild_id_un = Rc::clone(&rebuild_id);
    root.connect_unrealize(move |_| {
        cancellable.cancel();
        if let Some(src) = rebuild_id_un.borrow_mut().take() {
            src.remove();
        }
        for (bus, id) in subs.borrow_mut().drain(..) {
            bus.signal_unsubscribe(id);
        }
    });

    root
}
