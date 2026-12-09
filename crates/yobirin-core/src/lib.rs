//! yobirin-llm のコア。
//!
//! - 設定（config.toml）の型と読み書き
//! - モデルごとのプロファイルと、リクエストを作り直す Rewriter（純粋関数）
//! - 翻訳先の決定と言語の対応表
//! - エンジン・上流の trait と、状態・イベントの型
//!
//! OS にも非同期ランタイムにも依存しない。I/O を持つのは `Config::load` / `Config::save` だけ。

pub mod config;
pub mod engine;
pub mod extract;
pub mod lang;
pub mod rewrite;
pub mod state;
pub mod upstream;

pub use config::{Config, ConfigError, GpuSelector, ModelDef, Profile, TargetSetting};
pub use rewrite::{rewrite, RewriteError, Rewritten};
