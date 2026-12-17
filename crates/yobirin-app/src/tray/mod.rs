//! タスクトレイ（SPEC 3.6）。Win32 の Shell_NotifyIconW で直接作る。
//!
//! - メインスレッドで、見えないウィンドウとメッセージループを持つ。
//! - コアからの `UiUpdate` は、独自メッセージ（WM_WAKE）で起こされてから受け取る。
//! - メニューは右クリック・左クリックのたびに、その時点の状態から作り直す。

pub mod icon;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use yobirin_core::config::{Config, GpuSelector, TargetSetting, ThemeSetting};
use yobirin_core::engine::Device;
use yobirin_core::state::{status_line, ModelState, NotifyLevel};
use yobirin_platform::{autostart, menu_theme, wide};

use crate::ui::{UiCommand, UiSink, UiUpdate, Waker};

const WM_TRAY: u32 = WM_APP + 1;
const WM_WAKE: u32 = WM_APP + 2;
/// 別のプロセス（`yobirin-llm --exit`）からの終了の依頼
pub const WM_EXIT_REQUEST: u32 = WM_APP + 3;
pub const WINDOW_CLASS: &str = "yobirin-llm-tray";
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
const TIMER_EXIT: usize = 1;

const ID_STATUS: usize = 1;
const ID_UNLOAD: usize = 10;
const ID_RETRY: usize = 11;
const ID_AUTOSTART: usize = 12;
const ID_LOGS: usize = 13;
const ID_SETTINGS: usize = 14;
const ID_EXIT: usize = 15;
const ID_GPU_BASE: usize = 100;
const ID_IDLE_BASE: usize = 200;
const ID_IDLE_CUSTOM: usize = 299;

const AUTOSTART_NAME: &str = "yobirin-llm";

/// アンロードまでの時間のプリセット（秒、表示）
const IDLE_PRESETS: &[(u64, &str)] = &[(0, "常駐"), (60, "1分"), (300, "5分"), (900, "15分"), (3600, "60分")];

/// トレイが知っている現在の様子
struct Snapshot {
    state: ModelState,
    devices: Vec<Device>,
    config: Arc<Config>,
    proxy_error: Option<String>,
    exiting: bool,
}

struct Tray {
    hwnd: HWND,
    icons: Vec<(ModelStateKey, HICON)>,
    snap: Snapshot,
    cmd: UnboundedSender<UiCommand>,
    rx: Receiver<UiUpdate>,
    taskbar_created: u32,
    log_dir: PathBuf,
    config_path: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelStateKey {
    Unloaded,
    Loading,
    Ready,
    Sleeping,
    Busy,
    Failed,
}

fn key(s: &ModelState) -> ModelStateKey {
    match s {
        ModelState::Unloaded => ModelStateKey::Unloaded,
        ModelState::Loading => ModelStateKey::Loading,
        ModelState::Ready => ModelStateKey::Ready,
        ModelState::Sleeping => ModelStateKey::Sleeping,
        ModelState::Busy => ModelStateKey::Busy,
        ModelState::Failed(_) => ModelStateKey::Failed,
    }
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

pub struct TrayArgs {
    pub config: Config,
    pub config_path: PathBuf,
    pub log_dir: PathBuf,
    /// 起動時に知らせること（設定ファイルを読めなかったなど）
    pub startup_notice: Option<String>,
}

/// トレイを作ってメッセージループを回す。終了したら戻る。
pub fn run(args: TrayArgs) -> i32 {
    unsafe {
        let hinst = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        let class = wide(WINDOW_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        let title = wide("yobirin-llm");
        // 見えないトップレベルのウィンドウ（メッセージ専用ウィンドウだと、メニューの外をクリックしても閉じない）
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return 1;
        }

        let size = GetSystemMetrics(SM_CXSMICON).max(16) as u32;
        let icons = [
            ModelState::Unloaded,
            ModelState::Loading,
            ModelState::Ready,
            ModelState::Sleeping,
            ModelState::Busy,
            ModelState::Failed(String::new()),
        ]
        .iter()
        .map(|s| (key(s), icon::create_hicon(size, &icon::render(size, icon::dot_color(s)))))
        .collect();

        let (tx, rx) = std::sync::mpsc::channel();
        let hwnd_addr = hwnd as usize;
        let waker = Waker::new(move || {
            PostMessageW(hwnd_addr as HWND, WM_WAKE, 0, 0);
        });
        let cmd = crate::service::spawn(args.config_path.clone(), args.config.clone(), args.log_dir.clone(), UiSink::new(tx, waker));
        apply_menu_theme(args.config.theme);

        let tray = Tray {
            hwnd,
            icons,
            snap: Snapshot {
                state: ModelState::Unloaded,
                devices: Vec::new(),
                config: Arc::new(args.config),
                proxy_error: None,
                exiting: false,
            },
            cmd,
            rx,
            taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            log_dir: args.log_dir,
            config_path: args.config_path,
        };
        tray.add_icon();
        if let Some(n) = &args.startup_notice {
            tray.balloon(NotifyLevel::Error, "yobirin-llm", n);
        }
        TRAY.with(|t| *t.borrow_mut() = Some(tray));

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        TRAY.with(|t| {
            if let Some(tray) = t.borrow_mut().take() {
                tray.remove_icon();
                for (_, i) in &tray.icons {
                    DestroyIcon(*i);
                }
            }
        });
        DestroyWindow(hwnd);
    }
    0
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lparam & 0xFFFF) as u32;
            if ev == WM_CONTEXTMENU || ev == NIN_SELECT || ev == NIN_KEYSELECT {
                show_menu(hwnd);
            }
            0
        }
        WM_WAKE => {
            let quit = TRAY.with(|t| t.borrow_mut().as_mut().map(|tray| tray.drain()).unwrap_or(false));
            if quit {
                unsafe { PostQuitMessage(0) };
            }
            0
        }
        WM_EXIT_REQUEST => {
            TRAY.with(|t| {
                if let Some(tray) = t.borrow_mut().as_mut()
                    && !tray.snap.exiting
                {
                    tracing::info!("別のプロセスから終了を依頼されました");
                    tray.on_command(ID_EXIT, &[]);
                }
            });
            0
        }
        WM_SETTINGCHANGE => {
            // Windows の明るさ（アプリ モード）が変わった：「システム設定」なら、メニューの見た目を合わせ直す
            TRAY.with(|t| {
                if let Some(tray) = t.borrow().as_ref()
                    && tray.snap.config.theme == ThemeSetting::System
                {
                    apply_menu_theme(ThemeSetting::System);
                }
            });
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER if wparam == TIMER_EXIT => {
            // 終了処理が時間内に終わらなかった（ジョブオブジェクトがあるので、llama-server は OS が止める）
            tracing::warn!("終了処理を待ちきれずに終了します");
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => {
            let tb = TRAY.with(|t| t.borrow().as_ref().map(|x| x.taskbar_created).unwrap_or(0));
            if tb != 0 && msg == tb {
                // エクスプローラーが再起動した：アイコンを付け直す
                TRAY.with(|t| {
                    if let Some(tray) = t.borrow().as_ref() {
                        tray.add_icon();
                    }
                });
                return 0;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

/// メニューを表示して、選ばれた項目を処理する。
/// メニューの表示中は入れ子でメッセージが処理されるので、その間は TRAY を借りたままにしない。
fn show_menu(hwnd: HWND) {
    let Some((menu, gpu_items)) = TRAY.with(|t| t.borrow().as_ref().map(|tray| tray.build_menu())) else { return };
    let cmd = unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let c = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, pt.x, pt.y, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        c as usize
    };
    if cmd != 0 {
        TRAY.with(|t| {
            if let Some(tray) = t.borrow_mut().as_mut() {
                tray.on_command(cmd, &gpu_items);
            }
        });
    }
}

impl Tray {
    fn nid(&self) -> NOTIFYICONDATAW {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = 1;
        nid
    }

    fn current_icon(&self) -> HICON {
        let k = if self.snap.proxy_error.is_some() { ModelStateKey::Failed } else { key(&self.snap.state) };
        self.icons.iter().find(|(kk, _)| *kk == k).map(|(_, i)| *i).unwrap_or(std::ptr::null_mut())
    }

    fn add_icon(&self) {
        let mut nid = self.nid();
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = self.current_icon();
        copy_wide(&mut nid.szTip, &self.tooltip());
        unsafe {
            Shell_NotifyIconW(NIM_ADD, &nid);
            nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            Shell_NotifyIconW(NIM_SETVERSION, &nid);
        }
    }

    fn remove_icon(&self) {
        let nid = self.nid();
        unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    }

    fn refresh_icon(&self) {
        let mut nid = self.nid();
        nid.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        nid.hIcon = self.current_icon();
        copy_wide(&mut nid.szTip, &self.tooltip());
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    fn balloon(&self, level: NotifyLevel, title: &str, message: &str) {
        let mut nid = self.nid();
        nid.uFlags = NIF_INFO;
        copy_wide(&mut nid.szInfoTitle, title);
        copy_wide(&mut nid.szInfo, message);
        nid.dwInfoFlags = match level {
            NotifyLevel::Info => NIIF_INFO,
            NotifyLevel::Warning => NIIF_WARNING,
            NotifyLevel::Error => NIIF_ERROR,
        };
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    /// コアからの更新を受け取る。終了処理が終わったら true。
    fn drain(&mut self) -> bool {
        let mut quit = false;
        let mut changed = false;
        while let Ok(u) = self.rx.try_recv() {
            match u {
                UiUpdate::State(s) => {
                    self.snap.state = s;
                    changed = true;
                }
                UiUpdate::Devices(d) => {
                    self.snap.devices = d;
                    changed = true;
                }
                UiUpdate::Config(c) => {
                    if c.theme != self.snap.config.theme {
                        apply_menu_theme(c.theme);
                    }
                    self.snap.config = c;
                    changed = true;
                }
                UiUpdate::Proxy(r) => {
                    self.snap.proxy_error = r.err();
                    changed = true;
                }
                UiUpdate::Notify { level, title, message } => self.balloon(level, &title, &message),
                UiUpdate::Exited => quit = true,
            }
        }
        if changed {
            self.refresh_icon();
        }
        quit
    }

    fn gpu_label(&self) -> Option<String> {
        yobirin_manager::resolve_device(self.snap.config.gpu.as_ref(), &self.snap.devices)
            .ok()
            .flatten()
            .map(|d| d.label().split(" (").next().unwrap_or_default().to_string())
    }

    fn status(&self) -> String {
        if self.snap.exiting {
            return "● 終了中…".into();
        }
        if self.snap.proxy_error.is_some() {
            return format!("● 異常 — ポート {} を使えません", self.snap.config.port);
        }
        let cfg = &self.snap.config;
        let model = cfg.active_model().map(|m| m.name.as_str()).unwrap_or(cfg.active_model.as_str());
        let target = (cfg.target != TargetSetting::Auto).then(|| cfg.target.label());
        status_line(&self.snap.state, model, self.gpu_label().as_deref(), target)
    }

    /// メニューの先頭に出す状態の行。1 行にまとめるとメニューの幅が広がるので、項目ごとに分ける。
    fn status_rows(&self) -> Vec<String> {
        if self.snap.exiting {
            return vec!["● 終了中…".into()];
        }
        if self.snap.proxy_error.is_some() {
            return vec!["● 異常".into(), format!("ポート {} を使えません", self.snap.config.port)];
        }
        let cfg = &self.snap.config;
        let mut rows = vec![format!("● {}", self.snap.state.label())];
        if let ModelState::Failed(reason) = &self.snap.state {
            rows.extend(wrap(reason, STATUS_WRAP));
        }
        rows.push(cfg.active_model().map(|m| m.name.clone()).unwrap_or_else(|| cfg.active_model.clone()));
        if let Some(g) = self.gpu_label() {
            rows.push(g);
        }
        if cfg.target != TargetSetting::Auto {
            rows.push(format!("翻訳先：{}", cfg.target.label()));
        }
        rows
    }

    fn tooltip(&self) -> String {
        // ツールチップは 127 文字まで
        let s = format!("yobirin-llm\n{}", self.status().trim_start_matches("● "));
        s.chars().take(127).collect()
    }

    /// メニューを作る。戻り値の 2 つ目は GPU の項目の並び（コマンド ID から引くため）。
    fn build_menu(&self) -> (HMENU, Vec<GpuSelector>) {
        unsafe {
            let m = CreatePopupMenu();
            for row in self.status_rows() {
                append(m, MF_STRING | MF_GRAYED, ID_STATUS, &row);
            }
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());

            // GPU
            let gpu = CreatePopupMenu();
            let mut gpu_items = Vec::new();
            if self.snap.devices.is_empty() {
                append(gpu, MF_STRING | MF_GRAYED, 0, "（一覧を取得中…）");
            } else {
                let current = yobirin_manager::resolve_device(self.snap.config.gpu.as_ref(), &self.snap.devices).ok().flatten();
                let mut checked = None;
                for (i, d) in self.snap.devices.iter().enumerate() {
                    let index = self.snap.devices[..i].iter().filter(|x| x.name == d.name).count() as u32;
                    gpu_items.push(GpuSelector { name: d.name.clone(), index });
                    append(gpu, MF_STRING, ID_GPU_BASE + i, &d.label());
                    if current.as_ref().is_some_and(|c| c.id == d.id) {
                        checked = Some(ID_GPU_BASE + i);
                    }
                }
                if let Some(c) = checked {
                    CheckMenuRadioItem(gpu, ID_GPU_BASE as u32, (ID_GPU_BASE + gpu_items.len() - 1) as u32, c as u32, MF_BYCOMMAND);
                }
            }
            append(m, MF_POPUP, gpu as usize, "GPU");

            // アンロードまで
            let idle = CreatePopupMenu();
            let cur = self.snap.config.idle_timeout_sec;
            for (i, (_, label)) in IDLE_PRESETS.iter().enumerate() {
                append(idle, MF_STRING, ID_IDLE_BASE + i, label);
            }
            let mut last = ID_IDLE_BASE + IDLE_PRESETS.len() - 1;
            let checked = match IDLE_PRESETS.iter().position(|(s, _)| *s == cur) {
                Some(i) => ID_IDLE_BASE + i,
                None => {
                    let label = if cur.is_multiple_of(60) { format!("カスタム（{}分）", cur / 60) } else { format!("カスタム（{cur}秒）") };
                    append(idle, MF_STRING, ID_IDLE_CUSTOM, &label);
                    last = ID_IDLE_CUSTOM;
                    ID_IDLE_CUSTOM
                }
            };
            CheckMenuRadioItem(idle, ID_IDLE_BASE as u32, last as u32, checked as u32, MF_BYCOMMAND);
            append(m, MF_POPUP, idle as usize, "アンロードまで");

            let loaded = matches!(self.snap.state, ModelState::Ready | ModelState::Sleeping | ModelState::Busy | ModelState::Loading);
            append(m, MF_STRING | if loaded { 0 } else { MF_GRAYED }, ID_UNLOAD, "今すぐアンロード");
            if matches!(self.snap.state, ModelState::Failed(_)) || self.snap.proxy_error.is_some() {
                append(m, MF_STRING, ID_RETRY, "再試行");
            }
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            append(m, MF_STRING | if autostart::is_enabled(AUTOSTART_NAME) { MF_CHECKED } else { 0 }, ID_AUTOSTART, "Windows起動時に開始");
            append(m, MF_STRING, ID_LOGS, "ログを開く");
            append(m, MF_STRING, ID_SETTINGS, "設定…");
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            append(m, MF_STRING, ID_EXIT, "終了");
            (m, gpu_items)
        }
    }

    fn on_command(&mut self, id: usize, gpu_items: &[GpuSelector]) {
        let send = |c: UiCommand| {
            let _ = self.cmd.send(c);
        };
        match id {
            ID_UNLOAD => send(UiCommand::UnloadNow),
            ID_RETRY => send(UiCommand::Retry),
            ID_AUTOSTART => self.toggle_autostart(),
            ID_LOGS => {
                let _ = std::fs::create_dir_all(&self.log_dir);
                let _ = std::process::Command::new("explorer.exe").arg(&self.log_dir).spawn();
            }
            ID_SETTINGS => self.open_settings(),
            ID_EXIT => {
                self.snap.exiting = true;
                self.refresh_icon();
                send(UiCommand::Exit);
                unsafe { SetTimer(self.hwnd, TIMER_EXIT, 15_000, None) };
            }
            ID_IDLE_CUSTOM => {}
            i if (ID_GPU_BASE..ID_GPU_BASE + gpu_items.len()).contains(&i) => {
                send(UiCommand::SetGpu(Some(gpu_items[i - ID_GPU_BASE].clone())));
            }
            i if (ID_IDLE_BASE..ID_IDLE_BASE + IDLE_PRESETS.len()).contains(&i) => {
                send(UiCommand::SetIdle(IDLE_PRESETS[i - ID_IDLE_BASE].0));
            }
            _ => {}
        }
    }

    fn toggle_autostart(&self) {
        let r = if autostart::is_enabled(AUTOSTART_NAME) {
            autostart::disable(AUTOSTART_NAME)
        } else {
            match std::env::current_exe() {
                Ok(p) => autostart::enable(AUTOSTART_NAME, &format!("\"{}\"", p.display())),
                Err(e) => Err(e),
            }
        };
        if let Err(e) = r {
            self.balloon(NotifyLevel::Error, "yobirin-llm：自動起動を設定できません", &e.to_string());
        }
    }

    /// 設定画面を、別のプロセス（`--settings`）として開く。すでに開いていれば、そちらが前に出る。
    fn open_settings(&self) {
        let r = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe).arg("--settings").arg("--config").arg(&self.config_path).spawn()
        });
        if let Err(e) = r {
            self.balloon(NotifyLevel::Error, "yobirin-llm：設定画面を開けません", &e.to_string());
        }
    }
}
/// メニューの状態の行の、1 行あたりの最大の文字数（異常の理由を折り返す）
const STATUS_WRAP: usize = 20;

/// 長い文を、文字数で折り返す（情報は落とさない）。
fn wrap(s: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    chars.chunks(width.max(1)).map(|c| c.iter().collect()).collect()
}

fn apply_menu_theme(t: ThemeSetting) {
    let mode = match t {
        ThemeSetting::System => menu_theme::Mode::FollowSystem,
        ThemeSetting::Dark => menu_theme::Mode::Dark,
        ThemeSetting::Light => menu_theme::Mode::Light,
    };
    if !menu_theme::apply(mode) {
        tracing::warn!(?t, "メニューのテーマを設定できません（この Windows では既定の見た目のままです）");
    }
}

unsafe fn append(menu: HMENU, flags: u32, id: usize, text: &str) {
    let w = wide(text);
    unsafe { AppendMenuW(menu, flags, id, w.as_ptr()) };
}

fn copy_wide(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn wrap_splits_by_chars_without_losing_text() {
        let s = "llama-server が 60 秒以内に 3 回終了しました";
        let rows = wrap(s, 10);
        assert!(rows.iter().all(|r| r.chars().count() <= 10));
        assert_eq!(rows.concat(), s);
        assert_eq!(wrap("短い", 20), vec!["短い".to_string()]);
        assert!(wrap("", 20).is_empty());
    }
}
