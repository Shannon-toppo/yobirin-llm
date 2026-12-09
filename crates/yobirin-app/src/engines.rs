//! 設定の `engine` の名前から、エンジンの実装を選ぶ。
//! 新しいエンジン（vLLM など）を足すときは、ここに 1 行足す。

use std::path::PathBuf;
use std::sync::Arc;
use yobirin_core::config::Config;
use yobirin_core::engine::{Engine, EngineError};
use yobirin_engine_llamacpp::LlamaCppEngine;
use yobirin_manager::EngineProvider;
use yobirin_platform::Job;

pub struct Engines {
    pub log_dir: PathBuf,
    pub job: Arc<Job>,
}

impl EngineProvider for Engines {
    fn engine(&self, kind: &str, config: &Config) -> Result<Arc<dyn Engine>, EngineError> {
        match kind {
            "llamacpp" => Ok(Arc::new(LlamaCppEngine::new(&config.llama_server_path, self.log_dir.clone(), self.job.clone())?)),
            other => Err(EngineError::Other(format!("未対応のエンジンです: {other}"))),
        }
    }
}
