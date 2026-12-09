//! リクエストの作り直し（Rewriter）。I/O を持たない純粋関数。
//!
//! 入力：受けた JSON、使うモデルの定義（プロファイル）、翻訳先の設定
//! 出力：上流へ送る JSON と、決めた翻訳先（ログ用）

use crate::config::{ModelDef, Profile, TargetSetting};
use crate::extract::{self, ExtractError, InputForm, PotTarget};
use crate::lang;
use serde_json::{Map, Value};

/// 翻訳先をどう決めたか（ログ用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetReason {
    /// 設定で ja / en が指定されていた
    Fixed,
    /// pot の指定に従った
    FromPot,
    /// 「potに従う」だったが、pot の指定が無い・未知だったので auto として扱った
    PotFallbackToAuto(Option<String>),
    /// auto をモデルに任せた
    AutoNative,
    /// auto を文字の種類で決めた
    AutoDetected,
}

/// 決まった翻訳先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    /// モデルに渡す言語コード（`auto` もありうる）
    pub code: String,
    /// 英語の言語名（auto のときは "auto"）
    pub name: String,
    pub reason: TargetReason,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rewritten {
    pub body: Value,
    pub target: ResolvedTarget,
    pub form: InputForm,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RewriteError {
    #[error("リクエストの本文が JSON オブジェクトではありません")]
    NotAnObject,
    #[error(transparent)]
    Extract(#[from] ExtractError),
}

/// 翻訳先を決める（SPEC 3.3）。
pub fn resolve_target(setting: TargetSetting, pot: &PotTarget, native_auto: bool, text: &str) -> ResolvedTarget {
    let fixed = |l: lang::Lang, reason| ResolvedTarget { code: l.code.into(), name: l.name.into(), reason };
    let auto = |fallback: Option<TargetReason>| {
        if native_auto {
            ResolvedTarget {
                code: "auto".into(),
                name: "auto".into(),
                reason: fallback.unwrap_or(TargetReason::AutoNative),
            }
        } else {
            fixed(lang::auto_ja_en(text), fallback.unwrap_or(TargetReason::AutoDetected))
        }
    };
    match setting {
        TargetSetting::Ja => fixed(lang::JA, TargetReason::Fixed),
        TargetSetting::En => fixed(lang::EN, TargetReason::Fixed),
        TargetSetting::Auto => auto(None),
        TargetSetting::Pot => match pot {
            PotTarget::Known(l) => fixed(*l, TargetReason::FromPot),
            PotTarget::Unknown(name) => auto(Some(TargetReason::PotFallbackToAuto(Some(name.clone())))),
            PotTarget::Absent => auto(Some(TargetReason::PotFallbackToAuto(None))),
        },
    }
}

/// 受けたリクエストを、モデルのプロファイルに従って作り直す（SPEC 3.2）。
pub fn rewrite(body: &Value, model: &ModelDef, setting: TargetSetting) -> Result<Rewritten, RewriteError> {
    let src = body.as_object().ok_or(RewriteError::NotAnObject)?;
    let ex = extract::extract(src.get("messages").unwrap_or(&Value::Null))?;
    let p: &Profile = &model.profile;
    let target = resolve_target(setting, &ex.pot_target, p.native_auto, &ex.text);
    let vars = Vars { text: &ex.text, target_code: &target.code, target_name: &target.name };

    let mut out: Map<String, Value> = src.clone();
    for k in &p.drop_params {
        if k != "messages" && k != "stream" {
            out.remove(k);
        }
    }

    let mut messages = Vec::new();
    if !p.system.is_empty() {
        messages.push(serde_json::json!({ "role": "system", "content": vars.apply(&p.system) }));
    }
    let user_template = if p.user_template.is_empty() { "{text}" } else { &p.user_template };
    messages.push(serde_json::json!({ "role": "user", "content": vars.apply(user_template) }));
    out.insert("messages".into(), Value::Array(messages));
    out.insert("model".into(), Value::String(model.id.clone()));

    for (k, v) in &p.params {
        out.insert(k.clone(), vars.apply_value(v));
    }
    if p.chat_template_kwargs.is_empty() {
        out.remove("chat_template_kwargs");
    } else {
        let kw = p.chat_template_kwargs.iter().map(|(k, v)| (k.clone(), vars.apply_value(v))).collect();
        out.insert("chat_template_kwargs".into(), Value::Object(kw));
    }

    Ok(Rewritten { body: Value::Object(out), target, form: ex.form })
}

/// テンプレートの変数。
struct Vars<'a> {
    text: &'a str,
    target_code: &'a str,
    target_name: &'a str,
}

impl Vars<'_> {
    /// `{text}` `{target_code}` `{target_name}` を 1 回の走査で置き換える。
    /// 差し込んだ本文の中にある `{…}` は置き換えない。未知の `{…}` はそのまま残す。
    fn apply(&self, template: &str) -> String {
        let mut out = String::with_capacity(template.len() + self.text.len());
        let mut rest = template;
        while let Some(i) = rest.find('{') {
            out.push_str(&rest[..i]);
            let after = &rest[i..];
            let hit = [("{text}", self.text), ("{target_code}", self.target_code), ("{target_name}", self.target_name)]
                .into_iter()
                .find(|(k, _)| after.starts_with(k));
            match hit {
                Some((k, v)) => {
                    out.push_str(v);
                    rest = &after[k.len()..];
                }
                None => {
                    out.push('{');
                    rest = &after[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    fn apply_value(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.apply(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.apply_value(x)).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), self.apply_value(x))).collect()),
            other => other.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vars_single_pass() {
        let v = Vars { text: "a {target_code} b", target_code: "en", target_name: "English" };
        assert_eq!(v.apply("[{target_name}] {text} {unknown} {"), "[English] a {target_code} b {unknown} {");
    }

    #[test]
    fn resolve() {
        let ja = PotTarget::Known(lang::JA);
        let r = |s, p: &PotTarget, n, t| resolve_target(s, p, n, t);
        assert_eq!(r(TargetSetting::En, &ja, true, "x").code, "en");
        assert_eq!(r(TargetSetting::Pot, &ja, true, "x").code, "ja");
        assert_eq!(r(TargetSetting::Pot, &ja, true, "x").reason, TargetReason::FromPot);
        assert_eq!(r(TargetSetting::Auto, &ja, true, "x").code, "auto");
        assert_eq!(r(TargetSetting::Auto, &ja, false, "こんにちは").code, "en");
        assert_eq!(r(TargetSetting::Auto, &ja, false, "hello").code, "ja");
        let p = r(TargetSetting::Pot, &PotTarget::Unknown("Klingon".into()), false, "hello");
        assert_eq!((p.code.as_str(), p.reason), ("ja", TargetReason::PotFallbackToAuto(Some("Klingon".into()))));
        let p = r(TargetSetting::Pot, &PotTarget::Absent, true, "hello");
        assert_eq!((p.code.as_str(), p.reason), ("auto", TargetReason::PotFallbackToAuto(None)));
    }
}
