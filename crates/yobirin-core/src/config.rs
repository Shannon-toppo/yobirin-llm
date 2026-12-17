//! 設定（config.toml）の型と読み書き。
//!
//! 保存場所（`%APPDATA%\yobirin-llm\config.toml`）を決めるのは呼び出し側（app）の責務。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// 翻訳先の設定値。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TargetSetting {
    /// pot が送ってきた翻訳先に従う（不明なら auto）
    Pot,
    /// 日本語⇔英語を自動で切り替える
    #[default]
    Auto,
    Ja,
    En,
}

impl TargetSetting {
    pub const ALL: [TargetSetting; 4] = [Self::Pot, Self::Auto, Self::Ja, Self::En];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pot => "potに従う",
            Self::Auto => "auto",
            Self::Ja => "ja",
            Self::En => "en",
        }
    }
}

/// 設定画面とトレイのメニューの見た目（テーマ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeSetting {
    /// Windows の「アプリ モード」の設定に従う
    #[default]
    System,
    Dark,
    Light,
}

impl ThemeSetting {
    pub const ALL: [ThemeSetting; 3] = [Self::System, Self::Dark, Self::Light];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "システム設定（既定）",
            Self::Dark => "ダーク",
            Self::Light => "ライト",
        }
    }
}

/// 使う GPU。名前で保存し、起動のたびにデバイスの一覧から ID を引き直す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuSelector {
    /// `--list-devices` に出る名前（例: "NVIDIA GeForce RTX 4070 Ti"）
    pub name: String,
    /// 同じ名前の GPU が複数あるときに、何番目か（0 始まり）
    #[serde(default)]
    pub index: u32,
}

/// モデルごとのプロファイル。受けたリクエストをどう作り直すかを決める。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Profile {
    /// 空なら system メッセージを付けない。変数を使える。
    pub system: String,
    /// user メッセージのテンプレート。`{text}` `{target_code}` `{target_name}` を使える。
    pub user_template: String,
    /// 翻訳先が auto のとき、`target_code = "auto"` のままモデルに任せられるか。
    /// false なら、本文の文字の種類から ja / en を決める。
    pub native_auto: bool,
    /// 受けたリクエストから消すキー（例: top_p）。
    pub drop_params: Vec<String>,
    /// 上書きするパラメータ（temperature, stop など）。文字列の値には変数を使える。
    pub params: Map<String, Value>,
    /// `chat_template_kwargs` に入れる値。文字列の値には変数を使える。空なら付けない。
    pub chat_template_kwargs: Map<String, Value>,
}

/// モデルの定義。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelDef {
    /// 一意な ID（設定の active_model や /v1/models で使う）
    pub id: String,
    /// 表示名
    pub name: String,
    /// 使うエンジン（"llamacpp"。将来 "vllm" など）
    #[serde(default = "default_engine")]
    pub engine: String,
    /// モデルファイルのパス
    #[serde(default)]
    pub path: String,
    /// コンテキスト長
    #[serde(default = "default_ctx_size")]
    pub ctx_size: u32,
    /// エンジンに渡す追加の引数
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub profile: Profile,
}

fn default_engine() -> String {
    "llamacpp".into()
}
fn default_ctx_size() -> u32 {
    4096
}

/// アプリ全体の設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// プロキシが受けるポート（127.0.0.1 だけで受ける）
    pub port: u16,
    /// /v1/models で返す仮想モデル名
    pub model_alias: String,
    /// 使うモデルの ID
    pub active_model: String,
    /// 翻訳先
    pub target: TargetSetting,
    /// 最後の応答からアンロードまでの秒数。0 なら常駐。
    pub idle_timeout_sec: u64,
    /// アイドル時にプロセスを残してモデル本体だけ VRAM から下ろし、高速復帰するか（既定 false）
    pub sleep_on_idle: bool,
    /// 使う GPU。None なら最初に見つかった GPU。
    pub gpu: Option<GpuSelector>,
    /// llama-server.exe のパス。空なら PATH から探す。
    pub llama_server_path: String,
    /// 読み込みのタイムアウト（秒）
    pub load_timeout_sec: u64,
    /// 翻訳する本文と結果をログに残すか
    pub log_bodies: bool,
    /// 設定画面とトレイのメニューのテーマ
    pub theme: ThemeSetting,
    #[serde(rename = "models")]
    pub models: Vec<ModelDef>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: 8090,
            model_alias: "yobirin".into(),
            active_model: "plamo-3-translate-2b".into(),
            target: TargetSetting::Auto,
            idle_timeout_sec: 300,
            sleep_on_idle: false,
            gpu: None,
            llama_server_path: String::new(),
            load_timeout_sec: 120,
            log_bodies: false,
            theme: ThemeSetting::System,
            models: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("設定ファイルを読めません: {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("設定ファイルの書式が正しくありません: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("設定を書き出せません: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("設定の内容が正しくありません: {0}")]
    Invalid(String),
}

impl Config {
    /// 初回起動時の設定。PLaMo と Hy-MT2 のプロファイルを含む。
    /// `models_dir` は GGUF を置くフォルダ（パスの初期値に使う）。
    pub fn initial(models_dir: &Path) -> Self {
        let p = |file: &str| models_dir.join(file).to_string_lossy().into_owned();
        Self {
            models: vec![
                ModelDef {
                    id: "plamo-3-translate-2b".into(),
                    name: "PLaMo 3 Translate 2B".into(),
                    engine: default_engine(),
                    path: p("plamo-3-translate-2b-Q4_K_M.gguf"),
                    ctx_size: 4096,
                    extra_args: vec!["--jinja".into(), "--no-prefill-assistant".into()],
                    profile: Profile {
                        system: String::new(),
                        user_template: "{text}".into(),
                        native_auto: true,
                        drop_params: strings(&["top_p", "frequency_penalty", "presence_penalty"]),
                        params: obj(serde_json::json!({
                            "temperature": 0,
                            "stop": ["<|plamo:tag|>", "<|plamo:bos|>"],
                        })),
                        chat_template_kwargs: obj(serde_json::json!({
                            "target_lang": "{target_code}",
                        })),
                    },
                },
                ModelDef {
                    id: "hy-mt2-1.8b".into(),
                    name: "Hy-MT2 1.8B".into(),
                    engine: default_engine(),
                    path: p("hy-mt2-1.8b-q8_0.gguf"),
                    ctx_size: 4096,
                    extra_args: vec!["--jinja".into()],
                    profile: Profile {
                        system: String::new(),
                        user_template: "Translate the following segment into {target_name}, without additional explanation.\n\n{text}".into(),
                        native_auto: false,
                        drop_params: strings(&["frequency_penalty", "presence_penalty"]),
                        params: obj(serde_json::json!({
                            "temperature": 0.7,
                            "top_p": 0.6,
                            "top_k": 20,
                            "repeat_penalty": 1.05,
                        })),
                        chat_template_kwargs: Map::new(),
                    },
                },
            ],
            ..Self::default()
        }
    }

    pub fn from_toml_str(s: &str) -> Result<Self, ConfigError> {
        let cfg: Config = toml::from_str(s)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let s = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_owned(),
            source,
        })?;
        Self::from_toml_str(&s)
    }

    /// 一時ファイルに書いてから置き換える（書き込み途中で落ちても壊れないように）。
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        let s = self.to_toml_string()?;
        let io = |source| ConfigError::Io {
            path: path.to_owned(),
            source,
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, s).map_err(io)?;
        std::fs::rename(&tmp, path).map_err(io)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.port == 0 {
            return Err(ConfigError::Invalid("port に 0 は使えません".into()));
        }
        let mut seen = std::collections::HashSet::new();
        for m in &self.models {
            if m.id.trim().is_empty() {
                return Err(ConfigError::Invalid("models の id が空です".into()));
            }
            if !seen.insert(m.id.as_str()) {
                return Err(ConfigError::Invalid(format!("models の id が重複しています: {}", m.id)));
            }
        }
        if !self.models.is_empty() && self.active_model().is_none() {
            return Err(ConfigError::Invalid(format!(
                "active_model \"{}\" が models にありません",
                self.active_model
            )));
        }
        Ok(())
    }

    pub fn active_model(&self) -> Option<&ModelDef> {
        self.models.iter().find(|m| m.id == self.active_model)
    }

    /// 2 つの設定の差から、反映に必要なことを判定する（SPEC 3.8）。
    pub fn diff(&self, new: &Config) -> ConfigChange {
        type LaunchKey<'a> = (
            Option<(&'a String, &'a String, u32, &'a Vec<String>)>,
            &'a String,
            &'a Option<GpuSelector>,
            &'a String,
        );
        fn launch(c: &Config) -> LaunchKey<'_> {
            (
                c.active_model().map(|m| (&m.engine, &m.path, m.ctx_size, &m.extra_args)),
                &c.active_model,
                &c.gpu,
                &c.llama_server_path,
            )
        }
        let sleep_changed = self.sleep_on_idle != new.sleep_on_idle
            || ((self.sleep_on_idle || new.sleep_on_idle) && self.idle_timeout_sec != new.idle_timeout_sec);
        ConfigChange {
            restart_engine: launch(self) != launch(new) || sleep_changed,
            restart_proxy: self.port != new.port,
            idle_timeout: self.idle_timeout_sec != new.idle_timeout_sec,
        }
    }
}

/// 設定の変更を反映するのに必要なこと。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConfigChange {
    /// モデル・GPU・パス・コンテキスト長・追加引数のどれかが変わった（処理中の依頼の後で停止する）
    pub restart_engine: bool,
    /// プロキシのポートが変わった
    pub restart_proxy: bool,
    /// アンロードまでの時間が変わった
    pub idle_timeout: bool,
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_config_roundtrips_through_toml() {
        let cfg = Config::initial(Path::new(r"D:\models"));
        let s = cfg.to_toml_string().unwrap();
        let back = Config::from_toml_str(&s).unwrap();
        assert_eq!(cfg, back);
        assert!(s.contains("[[models]]"));
        assert!(s.contains(r"D:\\models\\plamo-3-translate-2b-Q4_K_M.gguf") || s.contains(r"'D:\models\plamo"));
    }

    #[test]
    fn missing_fields_use_defaults() {
        let cfg = Config::from_toml_str("port = 9000").unwrap();
        assert_eq!(cfg.port, 9000);
        assert_eq!(cfg.target, TargetSetting::Auto);
        assert_eq!(cfg.idle_timeout_sec, 300);
        assert!(!cfg.sleep_on_idle, "sleep_on_idle が無い古い config.toml は既定でオフ");
        assert_eq!(cfg.theme, ThemeSetting::System, "theme が無い古い config.toml はシステム設定に従う");
    }

    #[test]
    fn theme_round_trips_as_lowercase() {
        let cfg = Config::from_toml_str("theme = \"light\"").unwrap();
        assert_eq!(cfg.theme, ThemeSetting::Light);
        let s = toml::to_string(&Config { theme: ThemeSetting::Dark, ..Config::default() }).unwrap();
        assert!(s.contains("theme = \"dark\""), "{s}");
        assert!(Config::from_toml_str("theme = \"blue\"").is_err(), "知らない値は読めないことにする");
    }

    #[test]
    fn hand_written_profile_parses() {
        let s = r#"
active_model = "m"
target = "pot"
gpu = { name = "NVIDIA GeForce RTX 3070" }

[[models]]
id = "m"
name = "M"
path = 'D:\x.gguf'

[models.profile]
user_template = "{text}"
native_auto = true
[models.profile.params]
temperature = 0
stop = ["<|plamo:tag|>"]
[models.profile.chat_template_kwargs]
target_lang = "{target_code}"
"#;
        let cfg = Config::from_toml_str(s).unwrap();
        assert_eq!(cfg.target, TargetSetting::Pot);
        assert_eq!(cfg.gpu.as_ref().unwrap().index, 0);
        let m = cfg.active_model().unwrap();
        assert_eq!(m.engine, "llamacpp");
        assert_eq!(m.ctx_size, 4096);
        assert_eq!(m.profile.params["temperature"], 0);
    }

    #[test]
    fn rejects_unknown_active_model_and_duplicate_ids() {
        let base = Config::initial(Path::new("."));
        let mut c = base.clone();
        c.active_model = "nope".into();
        assert!(c.validate().is_err());
        let mut c = base.clone();
        c.models[1].id = c.models[0].id.clone();
        assert!(c.validate().is_err());
    }

    #[test]
    fn diff_distinguishes_restart_and_live_changes() {
        let a = Config::initial(Path::new("."));
        let mut b = a.clone();
        b.target = TargetSetting::En;
        b.models[0].profile.params.insert("temperature".into(), 0.2.into());
        assert_eq!(a.diff(&b), ConfigChange::default(), "翻訳先とプロファイルは再起動不要");

        let mut b = a.clone();
        b.gpu = Some(GpuSelector { name: "X".into(), index: 0 });
        assert!(a.diff(&b).restart_engine);

        let mut b = a.clone();
        b.active_model = "hy-mt2-1.8b".into();
        assert!(a.diff(&b).restart_engine);

        let mut b = a.clone();
        b.models[0].ctx_size = 8192;
        assert!(a.diff(&b).restart_engine);

        let mut b = a.clone();
        b.models[1].ctx_size = 8192; // 使っていないモデル
        assert!(!a.diff(&b).restart_engine);

        let mut b = a.clone();
        b.port = 8091;
        b.idle_timeout_sec = 0;
        let d = a.diff(&b);
        assert!(d.restart_proxy && d.idle_timeout && !d.restart_engine);

        // スリープ待機を切り替えたとき、またはスリープ待機中にアイドル時間を変えたときは再起動が必要
        let mut b = a.clone();
        b.sleep_on_idle = true;
        assert!(a.diff(&b).restart_engine);

        let mut c = b.clone();
        c.idle_timeout_sec = 60;
        assert!(b.diff(&c).restart_engine && b.diff(&c).idle_timeout);
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("yobirin-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let cfg = Config::initial(&dir);
        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), cfg);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
