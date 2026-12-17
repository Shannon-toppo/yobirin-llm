//! 設定画面（SPEC 3.7）。
//!
//! トレイとは別のプロセス（`yobirin-llm --settings`）として開く。
//! - 閉じればメモリがすべて解放される（常駐するトレイのメモリを増やさない）
//! - トレイとは config.toml だけでつながる（保存すると、トレイがファイルの変更を見て反映する）

mod merge;

use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use yobirin_core::config::{Config, GpuSelector, TargetSetting, ThemeSetting};
use yobirin_core::engine::Device;
use yobirin_platform::autostart;

pub const TITLE: &str = "yobirin-llm の設定";
const AUTOSTART_NAME: &str = "yobirin-llm";

pub fn run(config_path: PathBuf, log_dir: PathBuf) -> i32 {
    // 設定画面も 1 つだけ。すでに開いていれば、それを前に出す。
    let _single = match yobirin_platform::SingleInstance::acquire("Local\\yobirin-llm-settings") {
        Ok(Some(s)) => s,
        Ok(None) => {
            focus_existing();
            return 0;
        }
        Err(_) => return 1,
    };

    let (cfg, load_error) = match Config::load(&config_path) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e.to_string())),
    };
    let dev_rx = list_devices_in_background(cfg.clone(), log_dir);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([600.0, 800.0])
            .with_min_inner_size([480.0, 480.0])
            .with_icon(window_icon()),
        // OpenGL（glow）だと、この PC（GPU が 3 つ）ではウィンドウが真っ白になった。原因は未確認（段階 5）。
        // wgpu（DirectX 12）なら、別の GPU の画面への表示も OS が受け持つ。
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let app = SettingsApp::new(config_path, cfg, load_error, dev_rx);
    let r = eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            setup_fonts(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    );
    if r.is_err() { 1 } else { 0 }
}

fn focus_existing() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE};
        let t = yobirin_platform::wide(TITLE);
        let h = FindWindowW(std::ptr::null(), t.as_ptr());
        if !h.is_null() {
            ShowWindow(h, SW_RESTORE);
            SetForegroundWindow(h);
        }
    }
}

/// GPU の一覧は llama-server に聞くので時間がかかる。別スレッドで取る。
fn list_devices_in_background(cfg: Config, log_dir: PathBuf) -> Receiver<Result<Vec<Device>, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = (|| -> Result<Vec<Device>, String> {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
            let job = Arc::new(yobirin_platform::Job::new_kill_on_close().map_err(|e| e.to_string())?);
            let engine = yobirin_engine_llamacpp::LlamaCppEngine::new(&cfg.llama_server_path, log_dir, job).map_err(|e| e.to_string())?;
            rt.block_on(yobirin_core::engine::Engine::list_devices(&engine)).map_err(|e| e.to_string())
        })();
        let _ = tx.send(r);
    });
    rx
}

/// 日本語を表示できるように、Windows のフォントを読み込む。
fn theme_preference(t: ThemeSetting) -> egui::ThemePreference {
    match t {
        ThemeSetting::System => egui::ThemePreference::System,
        ThemeSetting::Dark => egui::ThemePreference::Dark,
        ThemeSetting::Light => egui::ThemePreference::Light,
    }
}

/// ウィンドウのアイコン（タスクバーに出る）。トレイと同じベルを、状態の点なしで描く。
fn window_icon() -> egui::IconData {
    const SIZE: u32 = 64;
    egui::IconData { rgba: crate::tray::icon::render_bell(SIZE), width: SIZE, height: SIZE }
}

fn setup_fonts(ctx: &egui::Context) {
    let candidates = [r"C:\Windows\Fonts\YuGothM.ttc", r"C:\Windows\Fonts\meiryo.ttc", r"C:\Windows\Fonts\msgothic.ttc"];
    let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) else { return };
    let mut fonts = egui::FontDefinitions::default();
    // 游ゴシックなどは下側の余白が大きく、そのままだとボタンや入力欄の中で字が約 3.5 px（文字の大きさの約 1/4）
    // 上に寄る。字を文字の大きさに比例して下げ、上下の余白をそろえる。
    let tweak = egui::FontTweak { y_offset_factor: 0.26, ..Default::default() };
    fonts.font_data.insert("jp".into(), Arc::new(egui::FontData::from_owned(bytes).tweak(tweak)));
    if let Some(f) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        f.insert(0, "jp".into());
    }
    if let Some(f) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        f.push("jp".into());
    }
    ctx.set_fonts(fonts);
}

struct SettingsApp {
    path: PathBuf,
    /// 画面を開いたとき（または最後に保存したとき）の設定
    orig: Config,
    /// 画面の内容
    edit: Config,
    load_error: Option<String>,
    devices: Option<Result<Vec<Device>, String>>,
    dev_rx: Receiver<Result<Vec<Device>, String>>,
    autostart_orig: bool,
    autostart: bool,
    message: Option<(bool, String)>,
    /// いま画面に当てているテーマ（選び直したときだけ egui に伝える）
    applied_theme: Option<ThemeSetting>,
}

impl SettingsApp {
    fn new(path: PathBuf, cfg: Config, load_error: Option<String>, dev_rx: Receiver<Result<Vec<Device>, String>>) -> Self {
        let a = autostart::is_enabled(AUTOSTART_NAME);
        Self {
            path,
            orig: cfg.clone(),
            edit: cfg,
            load_error,
            devices: None,
            dev_rx,
            autostart_orig: a,
            autostart: a,
            message: None,
            applied_theme: None,
        }
    }

    fn dirty(&self) -> bool {
        self.edit != self.orig || self.autostart != self.autostart_orig
    }

    fn save(&mut self) {
        let latest = match Config::load(&self.path) {
            Ok(c) => c,
            Err(e) => {
                self.message = Some((false, format!("config.toml を読めないため保存できません: {e}")));
                return;
            }
        };
        let merged = merge::merge(&latest, &self.orig, &self.edit);
        if let Err(e) = merged.save(&self.path) {
            self.message = Some((false, format!("保存できません: {e}")));
            return;
        }
        if self.autostart != self.autostart_orig {
            let r = if self.autostart {
                std::env::current_exe().and_then(|p| autostart::enable(AUTOSTART_NAME, &format!("\"{}\"", p.display())))
            } else {
                autostart::disable(AUTOSTART_NAME)
            };
            if let Err(e) = r {
                self.message = Some((false, format!("自動起動を設定できません: {e}")));
                return;
            }
            self.autostart_orig = self.autostart;
        }
        let restart = latest.diff(&merged).restart_engine;
        self.orig = merged.clone();
        self.edit = merged;
        self.message = Some((
            true,
            if restart {
                "保存しました。トレイが数秒で反映し、次の依頼でモデルを読み込み直します。".into()
            } else {
                "保存しました。トレイが数秒で反映します。".into()
            },
        ));
    }
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        tracing::debug!(rect = ?ui.max_rect(), frame = ctx.cumulative_frame_nr(), "settings ui");
        // テーマは選んだらすぐこの画面に当てる（保存はまだ）。トレイのメニューには保存したときに反映される。
        if self.applied_theme != Some(self.edit.theme) {
            ctx.set_theme(theme_preference(self.edit.theme));
            self.applied_theme = Some(self.edit.theme);
        }
        match self.dev_rx.try_recv() {
            Ok(d) => self.devices = Some(d),
            Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(200)),
            Err(TryRecvError::Disconnected) => {}
        }

        egui::Panel::bottom("buttons").show(ui, |ui| {
            ui.add_space(6.0);
            if let Some((ok, msg)) = &self.message {
                let color = if *ok { egui::Color32::from_rgb(0x1E, 0x8E, 0x3E) } else { egui::Color32::from_rgb(0xC5, 0x22, 0x1F) };
                ui.colored_label(color, msg);
            }
            ui.horizontal(|ui| {
                if ui.button("config.toml を開く").on_hover_text("プロファイルなど、この画面にない項目はここで編集します").clicked() {
                    let _ = std::process::Command::new("notepad.exe").arg(&self.path).spawn();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_save = self.dirty() && self.load_error.is_none();
                    if ui.add_enabled(can_save, egui::Button::new("保存")).clicked() {
                        self.save();
                    }
                    if ui.button("閉じる").clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if self.dirty() {
                        ui.label("未保存の変更があります");
                    }
                });
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                if let Some(e) = &self.load_error {
                    ui.colored_label(egui::Color32::from_rgb(0xC5, 0x22, 0x1F), format!("config.toml を読めません。「config.toml を開く」から直してください。\n{e}"));
                    return;
                }
                self.model_section(ui);
                ui.add_space(8.0);
                self.target_section(ui);
                ui.add_space(8.0);
                self.gpu_section(ui);
                ui.add_space(8.0);
                self.server_section(ui);
                ui.add_space(8.0);
                self.display_section(ui);
                ui.add_space(8.0);
                ui.checkbox(&mut self.autostart, "Windows 起動時に開始");
                ui.add_space(8.0);
                ui.small("※ モデル・GPU・パス・コンテキスト長・スリープ待機を変えると、処理中の翻訳が終わってから止め、次の依頼で読み込み直します。翻訳先とアンロードまでの時間（スリープ待機オフ時）は、すぐに反映されます。");
            });
        });
    }
}

impl SettingsApp {
    fn model_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "モデル", |ui| {
            let names: Vec<(String, String)> = self.edit.models.iter().map(|m| (m.id.clone(), m.name.clone())).collect();
            let current = names.iter().find(|(id, _)| *id == self.edit.active_model).map(|(_, n)| n.clone()).unwrap_or_else(|| self.edit.active_model.clone());
            egui::Grid::new("model").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("使うモデル");
                egui::ComboBox::from_id_salt("active_model").selected_text(current).width(320.0).show_ui(ui, |ui| {
                    for (id, name) in &names {
                        ui.selectable_value(&mut self.edit.active_model, id.clone(), name);
                    }
                });
                ui.end_row();

                let active = self.edit.active_model.clone();
                if let Some(m) = self.edit.models.iter_mut().find(|m| m.id == active) {
                    ui.label("モデルファイル");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut m.path).desired_width(320.0));
                        if ui.button("参照…").clicked()
                            && let Some(p) = yobirin_platform::open_file_dialog("モデルファイルを選ぶ", &[("GGUF", "*.gguf"), ("すべてのファイル", "*.*")], &m.path)
                        {
                            m.path = p.display().to_string();
                        }
                    });
                    ui.end_row();
                    ui.label("");
                    file_status(ui, &m.path);
                    ui.end_row();

                    ui.label("コンテキスト長");
                    ui.add(egui::DragValue::new(&mut m.ctx_size).range(512..=131072).speed(256.0).suffix(" トークン"));
                    ui.end_row();
                }
            });
        });
    }

    fn target_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "翻訳先", |ui| {
            ui.horizontal(|ui| {
                for t in TargetSetting::ALL {
                    ui.radio_value(&mut self.edit.target, t, t.label());
                }
            });
            ui.small(match self.edit.target {
                TargetSetting::Auto => "日本語の文章は英語へ、それ以外は日本語へ訳します。",
                TargetSetting::Pot => "pot の翻訳ウィンドウで選んだ言語に従います（pot のプロンプトを「$to」「$text」にしておく必要があります）。",
                TargetSetting::Ja => "常に日本語へ訳します。",
                TargetSetting::En => "常に英語へ訳します。",
            });
        });
    }

    fn display_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "表示", |ui| {
            ui.horizontal(|ui| {
                ui.label("テーマ");
                ui.add_space(8.0);
                for t in ThemeSetting::ALL {
                    ui.radio_value(&mut self.edit.theme, t, t.label());
                }
            });
            ui.small("設定画面とトレイのメニューの見た目です。この画面にはすぐに反映され、トレイのメニューには保存すると反映されます。");
        });
    }

    fn gpu_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "GPU とメモリ", |ui| {
            egui::Grid::new("gpu").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("GPU");
                match &self.devices {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("GPU の一覧を取得しています…");
                        });
                    }
                    Some(Err(e)) => {
                        ui.colored_label(egui::Color32::from_rgb(0xC5, 0x22, 0x1F), format!("GPU の一覧を取れません: {e}"));
                    }
                    Some(Ok(list)) => {
                        let items: Vec<(Option<GpuSelector>, String)> = std::iter::once((None, "自動（最初の GPU）".to_string()))
                            .chain(list.iter().enumerate().map(|(i, d)| {
                                let index = list[..i].iter().filter(|x| x.name == d.name).count() as u32;
                                (Some(GpuSelector { name: d.name.clone(), index }), d.label())
                            }))
                            .collect();
                        let selected = items
                            .iter()
                            .find(|(s, _)| *s == self.edit.gpu)
                            .map(|(_, l)| l.clone())
                            .unwrap_or_else(|| format!("（見つかりません）{}", self.edit.gpu.as_ref().map(|g| g.name.as_str()).unwrap_or("")));
                        egui::ComboBox::from_id_salt("gpu").selected_text(selected).width(320.0).show_ui(ui, |ui| {
                            for (sel, label) in items {
                                ui.selectable_value(&mut self.edit.gpu, sel, label);
                            }
                        });
                    }
                }
                ui.end_row();

                ui.label("アンロードまで");
                ui.horizontal(|ui| {
                    let secs = self.edit.idle_timeout_sec;
                    if secs.is_multiple_of(60) {
                        let mut min = secs / 60;
                        if ui.add(egui::DragValue::new(&mut min).range(0..=1440).suffix(" 分")).changed() {
                            self.edit.idle_timeout_sec = min * 60;
                        }
                    } else {
                        let mut s = secs;
                        if ui.add(egui::DragValue::new(&mut s).range(0..=86400).suffix(" 秒")).changed() {
                            self.edit.idle_timeout_sec = s;
                        }
                    }
                    ui.label(if self.edit.idle_timeout_sec == 0 { "（常駐させたまま）" } else { "使わない時間が続いたら VRAM から下ろす" });
                });
                ui.end_row();

                ui.label("スリープ待機");
                ui.checkbox(&mut self.edit.sleep_on_idle, "プロセスを残して高速復帰する");
                ui.end_row();
                ui.label("");
                ui.small("オンにすると、アイドル時にモデル本体だけ VRAM から下ろしてプロセスを残し、次の読み込みを速くします（待機中も VRAM 約 200 MB・RAM 約 400 MB を使用。「今すぐアンロード」で完全に終了できます）。");
                ui.end_row();
            });
        });
    }

    fn server_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "llama-server と接続", |ui| {
            egui::Grid::new("server").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("llama-server.exe");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.edit.llama_server_path).desired_width(320.0).hint_text("空なら PATH から探す"));
                    if ui.button("参照…").clicked()
                        && let Some(p) = yobirin_platform::open_file_dialog("llama-server.exe を選ぶ", &[("llama-server.exe", "llama-server.exe"), ("実行ファイル", "*.exe")], &self.edit.llama_server_path)
                    {
                        self.edit.llama_server_path = p.display().to_string();
                    }
                });
                ui.end_row();
                ui.label("");
                if self.edit.llama_server_path.trim().is_empty() {
                    ui.small("PATH 上の llama-server.exe を使います");
                } else {
                    file_status(ui, &self.edit.llama_server_path);
                }
                ui.end_row();

                ui.label("ポート");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.edit.port).range(1024..=65535));
                    ui.small(format!("pot のリクエストパス: http://127.0.0.1:{}/v1/chat/completions", self.edit.port));
                });
                ui.end_row();

                ui.label("読み込みのタイムアウト");
                ui.add(egui::DragValue::new(&mut self.edit.load_timeout_sec).range(10..=600).suffix(" 秒"));
                ui.end_row();
            });
        });
    }
}

fn section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.group(|ui| {
        ui.set_width(ui.available_width());
        ui.strong(title);
        ui.add_space(4.0);
        body(ui);
    });
}

fn file_status(ui: &mut egui::Ui, path: &str) {
    let p = Path::new(path.trim().trim_matches('"'));
    if path.trim().is_empty() {
        ui.colored_label(egui::Color32::from_rgb(0xC5, 0x22, 0x1F), "パスが空です");
    } else if p.is_file() {
        let len = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let size = if len >= 1024 * 1024 { format!("{} MB", len / 1024 / 1024) } else { format!("{} KB", len.div_ceil(1024)) };
        ui.small(format!("✔ ファイルがあります（{size}）"));
    } else {
        ui.colored_label(egui::Color32::from_rgb(0xC5, 0x22, 0x1F), "ファイルが見つかりません");
    }
}
