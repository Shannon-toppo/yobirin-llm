//! 設定画面の保存。画面を開いている間に、トレイのメニューや手での編集で config.toml が
//! 変わっていることがあるので、保存の直前にファイルを読み直し、画面で変えた項目だけを反映する。

use yobirin_core::config::Config;

/// `orig`（画面を開いたときの設定）から `edit`（画面の内容）へ変わった項目だけを、
/// `latest`（保存の直前に読み直した設定）に反映して返す。
pub fn merge(latest: &Config, orig: &Config, edit: &Config) -> Config {
    let mut out = latest.clone();
    macro_rules! take {
        ($($f:ident),*) => { $( if edit.$f != orig.$f { out.$f = edit.$f.clone(); } )* };
    }
    take!(port, active_model, target, idle_timeout_sec, sleep_on_idle, gpu, llama_server_path, load_timeout_sec, theme);

    // モデルごとのパスとコンテキスト長（プロファイルは画面では扱わないので触らない）
    for em in &edit.models {
        let Some(om) = orig.models.iter().find(|m| m.id == em.id) else { continue };
        let Some(lm) = out.models.iter_mut().find(|m| m.id == em.id) else { continue };
        if em.path != om.path {
            lm.path = em.path.clone();
        }
        if em.ctx_size != om.ctx_size {
            lm.ctx_size = em.ctx_size;
        }
    }
    // 画面で選んだモデルが、読み直した設定に無ければ（手で消された）元に戻す
    if out.active_model().is_none() && !out.models.is_empty() {
        out.active_model = latest.active_model.clone();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use yobirin_core::config::{GpuSelector, TargetSetting};

    #[test]
    fn keeps_changes_made_elsewhere_while_the_window_was_open() {
        let orig = Config::initial(Path::new("."));
        // 画面では翻訳先とモデルのパスだけを変えた
        let mut edit = orig.clone();
        edit.target = TargetSetting::En;
        edit.sleep_on_idle = true;
        edit.models[0].path = r"E:\models\plamo.gguf".into();
        // その間に、トレイのメニューで GPU とアンロードまでの時間が変わっていた
        let mut latest = orig.clone();
        latest.gpu = Some(GpuSelector { name: "RTX 3070".into(), index: 0 });
        latest.idle_timeout_sec = 60;
        latest.models[0].profile.params.insert("temperature".into(), 0.3.into()); // 手で編集したプロファイル

        let out = merge(&latest, &orig, &edit);
        assert_eq!(out.target, TargetSetting::En, "画面で変えた項目は反映");
        assert!(out.sleep_on_idle, "画面で変えたスリープ待機は反映");
        assert_eq!(out.models[0].path, r"E:\models\plamo.gguf");
        assert_eq!(out.gpu.as_ref().unwrap().name, "RTX 3070", "画面で変えていない項目は、読み直した値のまま");
        assert_eq!(out.idle_timeout_sec, 60);
        assert_eq!(out.models[0].profile.params["temperature"], 0.3, "プロファイルは触らない");
    }

    #[test]
    fn unchanged_form_changes_nothing() {
        let orig = Config::initial(Path::new("."));
        let mut latest = orig.clone();
        latest.port = 9999;
        assert_eq!(merge(&latest, &orig, &orig), latest);
    }
}
