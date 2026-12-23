// appearance.js — 外観 (ライト / ダーク / 自動) とアクセントの切り替え。
//
// 唯一の元は org.gnome.desktop.interface の color-scheme と accent-color。
// accent-color は入力欄の地・記号・選択などにも効く。
// ここはそれを読んで次の 3 つを合わせ、「自動」のときは color-scheme を書く。
//
//   1. Shell テーマ    WhiteSur-{Light,Dark}-macOS/gnome-shell/gnome-shell.css
//   2. GTK3 とアイコン  gtk-theme / icon-theme (GSettings を読まない層の名前)
//      accent-color に応じて WhiteSur-{Light,Dark}-macOS-{accent} を試す。
//   3. 補助スクリプト   ringo-appearance-apply light|dark (Qt・fcitx5・
//                      kdeglobals・settings.ini。ファイルのキーを書き換える)
//
// 外観の判定は Main.getStyleVariant() に従う (currentVariant)。gnome-shell の
// overlay が 'user' モードに colorScheme 'prefer-light' を足してあるので、
// 'default' はライト、'prefer-dark' だけがダークになる。Shell の既定の
// stylesheet・拡張の stylesheet-{light,dark}.css・ここ・lib/liquid-glass.js が
// 同じ答えを使うので、面ごとに外観が食い違わない。
//
// ■ Shell テーマは user-theme 拡張から引き取った (2026-09-27)
//
// user-theme (gnome-shell-extensions 50.2 extensions/user-theme/extension.js)
// は name キーの 1 つのテーマを読むだけで、外観で読み分けない。外から name を
// 書き換えて切り替えると、Shell 本体が既定の stylesheet を先に読み替え、
// user-theme が少し遅れて追いつくので、その間の 1 コマは「既定はライト・
// テーマはダーク」の混ざった画面になりうる。
//
// ここでは St.Settings の notify::color-scheme で読み替える。main.js:177 が
// 同じシグナルで既定の stylesheet を読み替えており、そちらが先に繋がって
// いる (Shell の起動時) のので、同じシグナルの発火の中で「既定 → 拡張の
// stylesheet-{variant}.css (extensionSystem.js:44) → このテーマ」の順に
// 済み、間に描画は挟まらない。
//
// 読み方は user-theme と同じ Main.setThemeStylesheet(path) + Main.loadTheme()。
// loadTheme() は前の St.Theme の custom stylesheet (拡張の stylesheet.css・
// lib/liquid-glass.js の生成物) を新しいテーマへ引き継ぐ (main.js:613-633)。
// 探す場所も user-theme と同じ ~/.themes → $XDG_DATA_HOME/themes →
// $XDG_DATA_DIRS/themes の順。無効にするときは user-theme と同じく既定へ戻す。
// ロック画面では拡張が止まる (session-modes が user だけ) ので、ロック画面は
// Shell 本体の既定の stylesheet だけで描かれる。これも user-theme の頃と同じ。
//
// ■ 画面の切り替えの溶け (screenTransition)
//
// GNOME の「ダークスタイル」の切り替え (js/ui/status/darkMode.js:30) は、
// color-scheme を書く前に Main.layoutManager.screenTransition.run() で今の
// 画面を撮り、新しい画面の上で溶かす。ここで溶かすのは「自動」が自分で
// 書くときだけ。
//
// 外 (設定アプリ・コントロールセンター) から書かれたときは溶かさない。
// 知らせが届いた時点で Shell 本体はもう既定の stylesheet を読み替えており、
// そこで撮ると「既定だけ新しい」中途半端な画面が溶けの最初のコマになる。
// 先回りもできない。GSettings の変更の知らせは古い GSettings の順に配られ
// (glib 2.88.3 gio/gsettingsbackend.c:304-336。watch を先頭へ足し、配る
// 前に並びを裏返す)、St.Settings のものは Shell の起動時に作られて
// いるので、こちらの GSettings には必ず後から届く。ダークスタイルの
// 切り替えは自分で溶かしてから書くので、二重にもならない (run() は溶けの
// 最中なら何もしない。layout.js:1422)。
//
// ■ 自動 (desktop/APPEARANCE.md §2)
//
// appearance-auto が true の間、日の出から日の入りまでをライト、それ以外を
// ダークにする。書くのは次のときだけ:
//   - 拡張の有効化 (ログイン・ロック解除。ロック中に予定と逆の外観へ
//     手で変えられていたら、先に自動を降りるので書かない)
//   - 境目 (日の出・日の入り) を過ぎたとき
//   - スリープからの復帰 (GLib のタイマーは単調時計で、眠っている間は
//     進まない。login1 の PrepareForSleep(false) で見直す)
//   - appearance-auto が true になったとき
// 境目のタイマーは長くても 1 時間で見直す。壁時計が NTP で飛んだり時間帯が
// 変わったりしても、1 時間以内に正しい側へ戻る。見直しても今の外観が予定と
// 同じなら何も書かないので、手で選んだ外観を上書きすることは無い。
//
// 自動のまま、こちらが書いたのではない値で外観が予定と逆になったら、
// 利用者が手で選んだものとして appearance-auto を false にする (macOS と
// 同じく、設定アプリで「自動」を選び直すまで手動のまま)。拡張が止まって
// いる間 (ロック画面の上流の「ダークスタイル」) の変化も、次の有効化で
// 同じ決まりで読む。有効化の「書く」より先に読むので、ロック画面で選んだ
// 外観をロック解除が予定で上書きしない (lib/appearance-choice.js)。
//
// 座標は time.timeZone の代表地点 (zone1970.tab)。読めなければ 7:00 / 19:00。

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as LoginManager from 'resource:///org/gnome/shell/misc/loginManager.js';

import { Module } from './module.js';
import { resolveVariant } from './glass.js';
import { SCHEMES, SchemeTracker, schemeVariant } from './appearance-choice.js';
import {
    FALLBACK_TIMES, localMinutesToUnix, lookupZoneTabFile, sunPhase, sunTimes,
} from './sun.js';
import {
    normalizeAccent, appearanceKey, gtkThemeName, iconThemeName, isMulticolorActive, ApplyQueue,
} from './appearance-state.js';

const INTERFACE_SCHEMA = 'org.gnome.desktop.interface';
const BACKGROUND_SCHEMA = 'org.gnome.desktop.background';
const COLOR_SCHEME_KEY = 'color-scheme';
const ACCENT_CHOICE_KEY = 'accent-color-choice';
const MULTICOLOR_NATIVE_KEY = 'multicolor-native-accent';
export const AUTO_KEY = 'appearance-auto';

// 名前の約束 (desktop/APPEARANCE.md §4)。変えるときはあちらの表と、
// 補助スクリプト (apps/desktop-tools-rs/src/lib.rs の names_for) も直す。
const SHELL_THEMES = Object.freeze({ light: 'Ringo-Light', dark: 'Ringo-Dark' });
const ICON_THEMES = Object.freeze({ light: 'Ringo-Icons-Light', dark: 'Ringo-Icons-Dark' });
// 「自動」が書く値 (SCHEMES) と color-scheme の読み方 (schemeVariant) は
// lib/appearance-choice.js にある (ビルド中の試験がそちらを読むため)。

// 補助スクリプト。システムの PATH (/run/current-system/sw/bin) にある。
// gnome-shell は systemd のユーザーマネージャーの PATH を受け継ぐ。
const APPLY_COMMAND = 'ringo-appearance-apply';

// 自動の見直しの最長間隔。境目がこれより先なら、途中で一度見直す。
const AUTO_RECHECK_MS = 60 * 60 * 1000;
// 境目を過ぎてから見直すまでの猶予。GLib のタイマーは数ミリ秒早く
// 鳴ることがあり、境目の手前で見直すと何も変わらずにもう一度待つことになる。
const BOUNDARY_SLACK_MS = 1000;

// zone1970.tab を探す場所。NixOS は /etc/zoneinfo (tzdata への symlink)。
// TZDIR は NixOS がログインの環境へ入れる tzdata の場所。
const ZONEINFO_DIRS = ['/etc/zoneinfo', GLib.getenv('TZDIR'), '/usr/share/zoneinfo'];
// zone1970.tab に無い古い名前 (Asia/Calcutta など) は zone.tab にある。
const ZONE_TABS = ['zone1970.tab', 'zone.tab'];

// ---- モジュールの外に置く状態 ---------------------------------------------
//
// extension.js は有効化のたびに Appearance を作り直す。ロック画面で拡張が
// 止まって戻っても「補助スクリプトへ最後に渡した外観」を覚えておかないと、
// ロック解除のたびにスクリプトが走る (APPEARANCE.md: 走らせるのは外観が
// 変わったときだけ)。モジュールは Shell のプロセスが終わるまで読み込まれた
// ままなので、ここに置けば残る。
let appliedKey = null;
const applyQueue = new ApplyQueue();
// 見つからなかったテーマの名前。同じ警告をロック解除のたびに出さない。
const missingThemes = new Set();
// 最後に見た color-scheme と、自動が書いた直後の値。ロック中 (拡張が
// 止まっている間) に上流の「ダークスタイル」で変えられたかを、ロック解除の
// 有効化で見分けるためにここへ置く (lib/appearance-choice.js の冒頭)。
const schemeTracker = new SchemeTracker();

// 今の外観 ('light' / 'dark')。lib/menu-bar.js も使う。
//
// getStyleVariant() はセッションモードに colorScheme が無いと '' を返す
// (gnome-shell 50.4 js/ui/main.js:439-455)。そのときの読み方は
// lib/glass.js の resolveVariant (lib/liquid-glass.js と同じ判断)。
export function currentVariant() {
    return resolveVariant(
        Main.getStyleVariant?.(),
        St.Settings.get().color_scheme,
        St.SystemColorScheme.PREFER_DARK);
}

// ~/.<sub> → $XDG_DATA_HOME/<sub> → $XDG_DATA_DIRS/<sub> の順に relative を
// 探す。user-theme の getThemeDirs (extensions/user-theme/util.js) と同じ順。
function findDataFile(sub, relative) {
    const dirs = [
        GLib.build_filenamev([GLib.get_home_dir(), `.${sub}`]),
        GLib.build_filenamev([GLib.get_user_data_dir(), sub]),
        ...GLib.get_system_data_dirs().map(dir => GLib.build_filenamev([dir, sub])),
    ];
    for (const dir of dirs) {
        const path = GLib.build_filenamev([dir, ...relative]);
        if (GLib.file_test(path, GLib.FileTest.EXISTS))
            return path;
    }
    return null;
}

function warnMissing(what, name) {
    if (missingThemes.has(name))
        return;
    missingThemes.add(name);
    log(`macos-desktop: ${what} ${name} が見つからない`);
}

// ---- 補助スクリプト --------------------------------------------------------
//
// 非同期に走らせ、終わりを待たない。スクリプト自身が錠で直列にする
// (ringo-appearance-apply のファイルロック) が、切り替えを続けて押された
// ときにプロセスを積み上げないよう、ここでも 1 本ずつにし、待っている間の
// 分は最後の 1 つだけ残す。
//
// 拡張が止まっても (ロック) 走っているものは最後まで走らせる。ファイルの
// キーを外観に揃えるだけなので、途中で止めるほうが食い違いを残す。
function runApply(variant, native, choice = null, wallpaperKey = '') {
    const request = applyQueue.request(variant, native, choice, wallpaperKey);
    if (request)
        startApply(request);
}

function startApply(request) {
    let proc;
    try {
        // Subprocess receives only [APPLY_COMMAND, request.variant]
        proc = Gio.Subprocess.new([APPLY_COMMAND, request.variant],
            Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_PIPE);
    } catch (error) {
        logError(error, `macos-desktop: ${APPLY_COMMAND} ${request.variant} の起動に失敗した`);
        // Safely finish queue/advance on spawn exception
        const next = applyQueue.finish();
        if (next)
            startApply(next);
        return;
    }

    proc.communicate_utf8_async(null, null, (_proc, result) => {
        try {
            const [, , stderr] = proc.communicate_utf8_finish(result);
            const detail = (stderr ?? '').trim().slice(0, 2000);
            // スクリプトは問題を stderr へ書いて 0 で終える (ログインや
            // 切り替えを止めないため)。0 でも中身があれば残す。失敗は
            // check-log.sh が「に失敗した」で数える。
            if (!proc.get_successful())
                log(`macos-desktop: ${APPLY_COMMAND} ${request.variant} の実行に失敗した: ${detail}`);
            else if (detail)
                log(`macos-desktop: ${APPLY_COMMAND} ${request.variant}: ${detail}`);
        } catch (error) {
            logError(error, `macos-desktop: ${APPLY_COMMAND} ${request.variant} の結果の読み取りに失敗した`);
        }

        const next = applyQueue.finish();
        if (next)
            startApply(next);
    });
}

// ---- 自動の座標と時刻 ------------------------------------------------------

// 今の時間帯の名前 (Asia/Tokyo など)。GLib が名前を返さない形
// (/etc/localtime のままなど) なら、/etc/localtime の指す先から取る。
function localZone() {
    let zone = null;
    try {
        zone = GLib.TimeZone.new_local().get_identifier();
    } catch { /* 下で読む */ }
    if (!zone || zone.startsWith('/') || !zone.includes('/')) {
        try {
            const target = GLib.file_read_link('/etc/localtime');
            const at = target.lastIndexOf('zoneinfo/');
            if (at >= 0)
                zone = target.slice(at + 'zoneinfo/'.length);
        } catch { /* symlink でない */ }
    }
    return zone;
}

function zoneCoordinates(zone) {
    if (!zone)
        return null;
    const seen = new Set();
    for (const dir of ZONEINFO_DIRS) {
        if (!dir || seen.has(dir))
            continue;
        seen.add(dir);
        for (const name of ZONE_TABS) {
            const position = lookupZoneTabFile(GLib.build_filenamev([dir, name]), zone);
            if (position)
                return position;
        }
    }
    return null;
}

// その地方時の日付の日の出・日の入り (UNIX 時刻の秒)。
function dayEvents(date, position) {
    const [y, m, d] = [date.get_year(), date.get_month(), date.get_day_of_month()];
    // UTC からのずれはその日の正午で 1 つに決める。夏時間の切り替わる日に
    // 日の出と日の入りで別のずれを使うと、片方が 1 時間ずれる。
    const noon = GLib.DateTime.new_local(y, m, d, 12, 0, 0);
    const offset = noon.get_utc_offset() / 3600e6;   // GTimeSpan はマイクロ秒

    let times = position
        ? sunTimes(y, m, d, position.latitude, position.longitude, offset)
        : FALLBACK_TIMES;
    if (times.sunrise === null && times.sunset === null && times.polar === null)
        times = FALLBACK_TIMES;

    const toUnix = minutes => minutes === null
        ? null : localMinutesToUnix(y, m, d, offset, minutes);
    return { sunrise: toUnix(times.sunrise), sunset: toUnix(times.sunset), polar: times.polar };
}

export class Appearance extends Module {
    constructor() {
        super('appearance');
    }

    onEnable() {
        this._interface = new Gio.Settings({ schema_id: INTERFACE_SCHEMA });
        this._background = new Gio.Settings({ schema_id: BACKGROUND_SCHEMA });
        this._stylesheet = null;       // 読ませた Shell テーマ (無ければ null)
        this._autoTimer = undefined;
        this._positionZone = undefined;
        this._position = null;
        this._wallpaperMonitor = null;
        this._wallpaperMonitorId = 0;
        this._watchedWallpaperUri = null;
        this._wallpaperEpoch = 0;
        this._syncSource = null;

        // Check for accent-color key existence
        this._hasAccentKey = false;
        try {
            this._hasAccentKey = this._interface.settings_schema.has_key('accent-color');
        } catch (e) {
            this._hasAccentKey = false;
        }

        // 初めての有効化 (ログイン) では、今の外観を「適用済み」とみなす。
        // ログイン時の補助スクリプトは apply-ringo-desktop が呼ぶ。ここで
        // 外観が変わる (自動が書く) なら、下の _sync がスクリプトを走らせる。

        // GSettings の changed:: は、繋いだ後に一度読んだキーにしか出ない
        // ことがある (Gio.Settings::changed の説明)。先に繋いでから読む。
        this.connect(St.Settings.get(), 'notify::color-scheme', () => this._sync());
        this.connect(this._interface, `changed::${COLOR_SCHEME_KEY}`,
            () => this._onSchemeChanged(false));

        if (this._hasAccentKey) {
            this.connect(this._interface, 'changed::accent-color', () => this._queueSync());
        }
        if (this._hasSettingKey(ACCENT_CHOICE_KEY)) {
            this.connect(this.settings, `changed::${ACCENT_CHOICE_KEY}`, () => this._queueSync());
        }
        if (this._hasSettingKey(MULTICOLOR_NATIVE_KEY)) {
            this.connect(this.settings, `changed::${MULTICOLOR_NATIVE_KEY}`, () => this._queueSync());
        }
        const onBgChanged = () => {
            this._refreshWallpaperWatch();
            this._queueSync();
        };
        this.connect(this._background, 'changed', onBgChanged);
        for (const bgKey of ['picture-uri', 'picture-uri-dark', 'picture-options', 'primary-color']) {
            this.connect(this._background, `changed::${bgKey}`, onBgChanged);
        }

        // Unconditionally prime-read all watched background keys so GLib emits changed signals.
        this._background.get_string('picture-options');
        this._background.get_string('picture-uri');
        this._background.get_string('picture-uri-dark');
        this._background.get_string('primary-color');

        // Prime read after connect
        const currentVariantVal = currentVariant();
        const currentNative = this._readAccent();
        const currentChoice = this._readAccentChoice();
        const currentMulticolorNative = this._readMulticolorNative();
        const initialMulticolor = isMulticolorActive(
            currentChoice, currentNative, currentMulticolorNative);

        if (appliedKey === null) {
            const initialWpKey = initialMulticolor ? this._wallpaperKey(currentVariantVal) : '';
            appliedKey = appearanceKey(
                currentVariantVal,
                currentNative,
                initialMulticolor ? 'multicolor' : null,
                initialWpKey);
        }

        if (this._hasAutoKey()) {
            this.connect(this.settings, `changed::${AUTO_KEY}`, () => this._evaluateAuto(true));
            // 眠っている間は GLib のタイマーが進まない。起きたら見直す。
            this.connect(LoginManager.getLoginManager(), 'prepare-for-sleep',
                (_manager, aboutToSuspend) => {
                    if (!aboutToSuspend)
                        this._evaluateAuto(true);
                });
        } else {
            log(`macos-desktop: スキーマに ${AUTO_KEY} が無い。外観の自動は使えない`);
        }

        this.defer(() => {
            this.clearTimeout(this._syncSource);
            this._syncSource = null;
            this._clearWallpaperWatch();
            this._restoreStylesheet();
        });

        // 止まっている間 (ロック中) に color-scheme が変わっていたら、予定で
        // 書く前に、手で選んだものかを読む。逆にすると、ロック画面で選んだ
        // 外観を予定が先に上書きし、選んだ証拠 (今の値) が消える。最初の
        // 有効化 (ログイン) は前の値を知らないので読まない。
        this._onSchemeChanged(true);

        // 有効化のときは溶かさない (ログイン直後やロック解除の動きと重なる)。
        this._evaluateAuto(false);
        this._refreshWallpaperWatch();
        this._sync();
    }

    onDisable() {
        this.clearTimeout(this._syncSource);
        this._syncSource = null;
        this._clearWallpaperWatch();
        this._interface = null;
        this._background = null;
    }

    _hasSettingKey(key) {
        try {
            return this.settings?.settings_schema?.has_key(key) ?? false;
        } catch {
            return false;
        }
    }

    _readAccentChoice() {
        if (!this._hasSettingKey(ACCENT_CHOICE_KEY))
            return null;
        try {
            return this.settings.get_string(ACCENT_CHOICE_KEY);
        } catch {
            return null;
        }
    }

    _readMulticolorNative() {
        if (!this._hasSettingKey(MULTICOLOR_NATIVE_KEY))
            return '';
        try {
            return this.settings.get_string(MULTICOLOR_NATIVE_KEY);
        } catch {
            return '';
        }
    }

    _readAccent() {
        if (!this._hasAccentKey)
            return 'blue';
        try {
            const val = this._interface.get_string('accent-color');
            return normalizeAccent(val);
        } catch (e) {
            return 'blue';
        }
    }

    _wallpaperUriFor(variant) {
        if (!this._background)
            return '';
        const options = this._background.get_string('picture-options');
        if (options === 'none')
            return `none:${this._background.get_string('primary-color')}`;
        const key = variant === 'dark' ? 'picture-uri-dark' : 'picture-uri';
        const fallbackKey = variant === 'dark' ? 'picture-uri' : 'picture-uri-dark';
        return this._background.get_string(key) || this._background.get_string(fallbackKey) || '';
    }

    _wallpaperKey(variant) {
        const uri = this._wallpaperUriFor(variant);
        const options = this._background ? this._background.get_string('picture-options') : '';
        return `${options}|${uri}|${this._wallpaperEpoch}`;
    }

    _clearWallpaperWatch() {
        if (this._wallpaperMonitor) {
            if (this._wallpaperMonitorId) {
                this.disconnect(this._wallpaperMonitorId);
                this._wallpaperMonitorId = 0;
            }
            this._wallpaperMonitor.cancel();
            this._wallpaperMonitor = null;
        }
        this._watchedWallpaperUri = null;
    }

    _refreshWallpaperWatch() {
        const variant = currentVariant();
        const choice = this._readAccentChoice();
        if (choice !== 'multicolor' || !this._background) {
            this._clearWallpaperWatch();
            return;
        }
        const options = this._background.get_string('picture-options');
        if (options === 'none') {
            this._clearWallpaperWatch();
            return;
        }
        const uri = this._wallpaperUriFor(variant);
        if (!uri || uri.startsWith('none:') || uri.endsWith('.xml')) {
            this._clearWallpaperWatch();
            return;
        }
        if (uri === this._watchedWallpaperUri && this._wallpaperMonitor)
            return;
        this._clearWallpaperWatch();
        try {
            const file = Gio.File.new_for_commandline_arg(uri);
            const path = file.get_path();
            if (!path)
                return;
            const monitor = file.monitor_file(Gio.FileMonitorFlags.NONE, null);
            this._wallpaperMonitorId = this.connect(monitor, 'changed',
                (_m, _f, _o, event) => {
                    if (event === Gio.FileMonitorEvent.CHANGES_DONE_HINT ||
                        event === Gio.FileMonitorEvent.RENAMED) {
                        this._wallpaperEpoch++;
                        this._sync();
                    }
                });
            this._wallpaperMonitor = monitor;
            this._watchedWallpaperUri = uri;
        } catch (error) {
            logError(error, `macos-desktop: 壁紙 ${uri} の監視開始に失敗`);
        }
    }

    _readMatugenTheme(variant, kind) {
        try {
            const stateDir = GLib.getenv('XDG_STATE_HOME')
                || GLib.build_filenamev([GLib.get_home_dir(), '.local', 'state']);
            const path = GLib.build_filenamev([stateDir, 'ringo-appearance-apply', 'matugen-palette.json']);
            if (!GLib.file_test(path, GLib.FileTest.EXISTS))
                return null;
            const [ok, bytes] = GLib.file_get_contents(path);
            if (!ok)
                return null;
            const data = JSON.parse(new TextDecoder().decode(bytes));
            if (!data || data.active !== true)
                return null;
            if (kind === 'gtk')
                return variant === 'dark' ? data.dark_theme : data.light_theme;
            return variant === 'dark' ? data.dark_icon_theme : data.light_icon_theme;
        } catch {
            return null;
        }
    }

    // ---- 外観を合わせる ----------------------------------------------------

    _queueSync() {
        this.clearTimeout(this._syncSource);
        this._syncSource = this.timeout(50, () => {
            this._syncSource = null;
            this._sync();
        });
    }

    _sync() {
        this.clearTimeout(this._syncSource);
        this._syncSource = null;

        const variant = currentVariant();
        const native = this._readAccent();
        let choice = this._readAccentChoice();
        const multicolorNative = this._readMulticolorNative();
        const multicolor = isMulticolorActive(choice, native, multicolorNative);

        if ((choice === 'multicolor' || choice === 'manual') && !multicolor) {
            const fixedChoice = native === 'slate' ? 'graphite' : native;
            if (this._hasSettingKey(ACCENT_CHOICE_KEY) && this.settings.is_writable(ACCENT_CHOICE_KEY)) {
                this.settings.set_string(ACCENT_CHOICE_KEY, fixedChoice);
            }
            if (this._hasSettingKey(MULTICOLOR_NATIVE_KEY) && this.settings.is_writable(MULTICOLOR_NATIVE_KEY)) {
                this.settings.set_string(MULTICOLOR_NATIVE_KEY, '');
            }
            choice = fixedChoice;
        }

        this._refreshWallpaperWatch();
        this._loadShellTheme(variant);

        const dynamicGtk = multicolor ? this._readMatugenTheme(variant, 'gtk') : null;
        const gtkName = dynamicGtk && findDataFile('themes', [dynamicGtk, 'gtk-3.0', 'gtk.css'])
            ? dynamicGtk
            : gtkThemeName(variant, native, (candidate) => {
                return Boolean(findDataFile('themes', [candidate, 'gtk-3.0', 'gtk.css']));
            });

        this._setName('gtk-theme', gtkName, 'themes', ['gtk-3.0', 'gtk.css']);

        const dynamicIcon = multicolor ? this._readMatugenTheme(variant, 'icon') : null;
        const iconName = dynamicIcon && findDataFile('icons', [dynamicIcon, 'index.theme'])
            ? dynamicIcon
            : iconThemeName(variant, native, (candidate) => {
                return Boolean(findDataFile('icons', [candidate, 'index.theme']));
            });
        this._setName('icon-theme', iconName, 'icons', ['index.theme']);

        const wpKey = multicolor ? this._wallpaperKey(variant) : '';
        const key = appearanceKey(variant, native, multicolor ? 'multicolor' : null, wpKey);
        if (key !== appliedKey) {
            appliedKey = key;
            runApply(variant, native, multicolor ? 'multicolor' : null, wpKey);
        }
    }

    _loadShellTheme(variant) {
        const name = SHELL_THEMES[variant];
        const path = findDataFile('themes', [name, 'gnome-shell', 'gnome-shell.css']);
        if (!path)
            warnMissing('Shell テーマ', name);

        const current = Main.getThemeStylesheet()?.get_path() ?? null;
        this._stylesheet = path;
        if (current === path)
            return;

        // 見つからなければ既定 (null) へ。user-theme が名前の無いテーマで
        // したのと同じ。片方の外観の古いテーマを出し続けるより、Shell 本体の
        // 既定の stylesheet (overlay で macOS の層を足してある) のほうが
        // 外観と食い違わない。
        Main.setThemeStylesheet(path);
        Main.loadTheme();
    }

    _restoreStylesheet() {
        const ours = this._stylesheet;
        this._stylesheet = null;
        // 読ませたものが今も効いているときだけ戻す。別の誰かが差し替えた
        // 後なら、そちらを消さない。
        if (!ours || Main.getThemeStylesheet()?.get_path() !== ours)
            return;
        Main.setThemeStylesheet(null);
        Main.loadTheme();
    }

    // gtk-theme / icon-theme。違うときだけ書く (書くと GTK3 の全アプリが
    // テーマを読み直す)。入っていない名前は書かない。書くと GTK3 は
    // Adwaita へ、アイコンは hicolor へ落ちる。
    _setName(key, value, sub, relative) {
        if (this._interface.get_string(key) === value)
            return;
        if (!findDataFile(sub, [value, ...relative])) {
            warnMissing(key, value);
            return;
        }
        this._interface.set_string(key, value);
    }

    // ---- 自動 --------------------------------------------------------------

    _hasAutoKey() {
        try {
            return this.settings?.settings_schema?.has_key(AUTO_KEY) ?? false;
        } catch {
            return false;
        }
    }

    _autoEnabled() {
        return this._hasAutoKey() && this.settings.get_boolean(AUTO_KEY);
    }

    _coordinates() {
        const zone = localZone();
        if (zone !== this._positionZone) {
            this._positionZone = zone;
            this._position = zoneCoordinates(zone);
            if (!this._position)
                log(`macos-desktop: 時間帯 ${zone} の座標が分からない。自動は 7:00 / 19:00 で切り替える`);
        }
        return this._position;
    }

    // 今はライトか、次の境目はいつか (lib/sun.js の sunPhase)。前日から
    // 2 日後までを渡す。前日は日付が変わった直後の夜のため、2 日後は極地で
    // 境目が翌日に無いときのため。
    _autoPhase() {
        const position = this._coordinates();
        const today = GLib.DateTime.new_now_local();
        const days = [-1, 0, 1, 2].map(k => dayEvents(today.add_days(k), position));
        return sunPhase(GLib.get_real_time() / 1e6, days, 1);
    }

    _evaluateAuto(transition) {
        this.clearTimeout(this._autoTimer);
        this._autoTimer = undefined;
        if (!this._autoEnabled())
            return;

        let phase = null;
        try {
            phase = this._autoPhase();
        } catch (error) {
            logError(error, 'macos-desktop: 外観の自動の予定を出せなかった');
        }

        // 次の見直しは、書くより先に仕掛ける。書くところで何かが倒れても
        // タイマーは残り、自動はそこで止まらない。止まると、ロックも
        // スリープもしない設定 (lock-enabled=false と
        // sleep-inactive-ac-type='nothing'。2026-09-27 のレビューで見た
        // 実機の dconf がこれ) では拡張の有効化も PrepareForSleep も
        // 来ないので、次のログインまで誰も見直さない (同じレビューで、
        // 溶けの撮影が例外を投げるとタイマーが仕掛からないまま自動が
        // 止まるのを再現した)。
        // 書いたことで自動が切れたとき (_onSchemeChanged) は、そちらの
        // _evaluateAuto がこのタイマーを消す。
        let delay = AUTO_RECHECK_MS;
        if (Number.isFinite(phase?.next)) {
            const untilNext = (phase.next - GLib.get_real_time() / 1e6) * 1000;
            delay = Math.min(delay, Math.max(0, untilNext) + BOUNDARY_SLACK_MS);
        }
        this._autoTimer = this.timeout(Math.ceil(delay), () => {
            this._autoTimer = undefined;
            this._evaluateAuto(true);
        });

        if (phase)
            this._writeScheme(phase.light ? 'light' : 'dark', transition);
    }

    _writeScheme(variant, transition) {
        if (schemeVariant(this._interface.get_string(COLOR_SCHEME_KEY)) === variant)
            return;

        const scheme = SCHEMES[variant];
        log(`macos-desktop: 自動で外観を ${variant} にする`);
        // 書く前に今の画面を撮る (darkMode.js と同じ順)。ログインの途中と、
        // モニターが 1 枚も無い (全部切れている) ときは撮るものが無い。
        //
        // 溶けは見た目だけのもの。撮れなくても外観は書く。run() の
        // paint_to_content は GError を返す API で (layout.js:1434-1435)、
        // 映る面が無いと大きさ 0 の画を作ろうとして例外になる。
        if (transition && !Main.layoutManager._startingUp && Main.layoutManager.primaryMonitor) {
            try {
                Main.layoutManager.screenTransition.run();
            } catch (error) {
                logError(error, 'macos-desktop: 外観を切り替える溶けを作れなかった');
            }
        }
        schemeTracker.wrote(scheme);
        this._interface.set_string(COLOR_SCHEME_KEY, scheme);
    }

    // color-scheme の今の値を schemeTracker へ見せ、自動のまま、こちらが
    // 書いたのではない値で外観が予定と逆になっていたら、利用者が手で選んだ
    // ので自動を降りる。決まりは lib/appearance-choice.js の isManualOverride
    // (予定と同じ側なら何もしない。ライトどうしの 'default' と
    // 'prefer-light' の行き来は数えない)。
    //
    // away は有効化のとき (拡張が止まっていた間の変化を読む) に true。
    _onSchemeChanged(away) {
        const scheme = this._interface.get_string(COLOR_SCHEME_KEY);
        const wanted = this._autoEnabled() ? this._wantedVariant() : null;
        if (!schemeTracker.observe(scheme, wanted))
            return;
        const when = away ? '拡張が止まっている間 (ロック画面など) に' : '自動の間に';
        log(`macos-desktop: ${when}外観が ${scheme} へ手で変えられた。自動を切る`);
        this.settings.set_boolean(AUTO_KEY, false);
    }

    // 今の予定の外観。予定を出せなければ null (手で選んだかを読まない)。
    _wantedVariant() {
        try {
            return this._autoPhase().light ? 'light' : 'dark';
        } catch (error) {
            logError(error, 'macos-desktop: 外観の自動の予定を出せなかった');
            return null;
        }
    }
}
