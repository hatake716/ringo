#![allow(dead_code)]

mod album;
mod app;
mod artwork;
mod browser_profiles;
mod catalog;
mod charts;
mod client;
mod common;
mod context;
mod equalizer;
mod fullscreen;
mod glass;
mod importer;
mod local_album;
mod miniplayer;
mod pages;
mod panels;
mod playerbar;
mod playlist_picker;
mod protocol;
mod radio;
mod sidebar;
mod soloist_setup;
mod spotify_import;
mod state;
mod store;
mod track_match;
mod widgets;
mod window;
mod youtube_account;
mod ytmusic;

fn main() {
    let opts = app::parse_args();
    let code = app::run(opts);
    if code != 0 {
        std::process::exit(code);
    }
}
