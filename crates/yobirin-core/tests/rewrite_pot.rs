//! pot が送る形のリクエストを、初期設定の PLaMo / Hy-MT2 プロファイルで作り直すテスト。
//! フィクスチャは pot-desktop の OpenAI サービスの送信内容（ソースから再現）に合わせている。
//! 段階 3 で実際の pot の送信内容を記録したら、それも追加する。

use serde_json::{json, Value};
use std::path::Path;
use yobirin_core::extract::InputForm;
use yobirin_core::rewrite::TargetReason;
use yobirin_core::{rewrite, Config, ModelDef, TargetSetting};

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn models() -> (ModelDef, ModelDef) {
    let cfg = Config::initial(Path::new(r"D:\models"));
    (cfg.models[0].clone(), cfg.models[1].clone())
}

#[test]
fn plamo_auto_with_pot_default_prompt() {
    let (plamo, _) = models();
    let r = rewrite(&fixture("pot_default_nostream.json"), &plamo, TargetSetting::Auto).unwrap();
    assert_eq!(r.form, InputForm::PotDefault);
    assert_eq!(r.target.reason, TargetReason::AutoNative);
    assert_eq!(
        r.body,
        json!({
            "model": "plamo-3-translate-2b",
            "stream": false,
            "temperature": 0,
            "stop": ["<|plamo:tag|>", "<|plamo:bos|>"],
            "messages": [{"role": "user", "content": "The meeting has been moved to next Monday."}],
            "chat_template_kwargs": {"target_lang": "auto"}
        }),
        "pot の system と指示文は消え、top_p などの不要なキーも消える"
    );
}

#[test]
fn plamo_follows_pot_target_when_setting_is_pot() {
    let (plamo, _) = models();
    let r = rewrite(&fixture("pot_default_nostream.json"), &plamo, TargetSetting::Pot).unwrap();
    assert_eq!(r.body["chat_template_kwargs"], json!({"target_lang": "ja"}));
    assert_eq!(r.target.reason, TargetReason::FromPot);

    let r = rewrite(&fixture("pot_recommended_french.json"), &plamo, TargetSetting::Pot).unwrap();
    assert_eq!(r.form, InputForm::Recommended);
    assert_eq!(r.body["chat_template_kwargs"], json!({"target_lang": "fr"}));
}

#[test]
fn plamo_keeps_stream_flag() {
    let (plamo, _) = models();
    let r = rewrite(&fixture("pot_recommended_stream.json"), &plamo, TargetSetting::En).unwrap();
    assert_eq!(r.body["stream"], json!(true));
    assert_eq!(r.body["chat_template_kwargs"], json!({"target_lang": "en"}));
    assert_eq!(r.body["messages"][0]["content"], json!("会議は来週の月曜日に変更されました。"));
}

#[test]
fn hymt_auto_detects_direction_and_fills_template() {
    let (_, hymt) = models();
    let r = rewrite(&fixture("pot_recommended_stream.json"), &hymt, TargetSetting::Auto).unwrap();
    assert_eq!(r.target.reason, TargetReason::AutoDetected);
    assert_eq!(r.target.code, "en");
    assert_eq!(
        r.body["messages"],
        json!([{"role": "user", "content": "Translate the following segment into English, without additional explanation.\n\n会議は来週の月曜日に変更されました。"}])
    );
    assert!(r.body.get("chat_template_kwargs").is_none());
    assert_eq!(r.body["temperature"], json!(0.7));
    assert_eq!(r.body["top_p"], json!(0.6), "Hy-MT2 は top_p を上書きする（消すのではない）");
    assert_eq!(r.body["top_k"], json!(20));
    assert!(r.body.get("frequency_penalty").is_none());

    let r = rewrite(&fixture("pot_default_nostream.json"), &hymt, TargetSetting::Auto).unwrap();
    assert_eq!(r.target.code, "ja", "英文なので日本語へ");
    assert!(r.body["messages"][0]["content"].as_str().unwrap().starts_with("Translate the following segment into Japanese"));
}

#[test]
fn rejects_non_object_and_missing_user() {
    let (plamo, _) = models();
    assert!(rewrite(&json!([1, 2]), &plamo, TargetSetting::Auto).is_err());
    assert!(rewrite(&json!({"messages": [{"role": "system", "content": "x"}]}), &plamo, TargetSetting::Auto).is_err());
}
