//! 受けた `messages` から、翻訳する本文と pot の翻訳先を取り出す（SPEC 3.2 の手順 1）。

use crate::lang::{self, Lang};
use serde_json::Value;

/// pot が指定した翻訳先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PotTarget {
    /// 対応表にある言語
    Known(Lang),
    /// 言語名らしきものはあったが、対応表にない（または `Auto`）
    Unknown(String),
    /// 翻訳先の情報がない
    Absent,
}

/// どの形式として読んだか（ログ用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputForm {
    /// 推奨形式：system = `$to`、user = `$text`
    Recommended,
    /// pot の初期プロンプト：user = `Translate into $to:\n"""\n$text\n"""`
    PotDefault,
    /// それ以外：最後の user の内容全体を本文とする
    Plain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    pub text: String,
    pub pot_target: PotTarget,
    pub form: InputForm,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtractError {
    #[error("messages がありません")]
    NoMessages,
    #[error("role が user のメッセージがありません")]
    NoUserMessage,
}

/// `messages` の配列から本文と翻訳先を取り出す。
pub fn extract(messages: &Value) -> Result<Extracted, ExtractError> {
    let msgs = messages.as_array().filter(|a| !a.is_empty()).ok_or(ExtractError::NoMessages)?;

    let user = msgs
        .iter()
        .rev()
        .find(|m| role(m) == Some("user"))
        .map(content_text)
        .ok_or(ExtractError::NoUserMessage)?;

    // pot の初期プロンプト
    if let Some((name, text)) = parse_pot_default(&user) {
        return Ok(Extracted {
            text,
            pot_target: classify(&name),
            form: InputForm::PotDefault,
        });
    }

    // 推奨形式：system が言語名だけ
    let system = msgs
        .iter()
        .find(|m| role(m) == Some("system"))
        .map(content_text);
    if let Some(sys) = system.as_deref().map(str::trim).filter(|s| looks_like_lang_name(s)) {
        return Ok(Extracted {
            text: user,
            pot_target: classify(sys),
            form: InputForm::Recommended,
        });
    }

    Ok(Extracted {
        text: user,
        pot_target: PotTarget::Absent,
        form: InputForm::Plain,
    })
}

fn role(m: &Value) -> Option<&str> {
    m.get("role").and_then(Value::as_str)
}

/// `content` が文字列ならそのまま、配列（`[{type:"text", text:"…"}]`）ならテキスト部分をつなげる。
fn content_text(m: &Value) -> String {
    match m.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn classify(name: &str) -> PotTarget {
    match lang::from_pot_name(name) {
        Some(l) => PotTarget::Known(l),
        None => PotTarget::Unknown(name.trim().to_string()),
    }
}

/// 言語名として扱ってよい短い 1 行か（推奨形式の判定用）。
fn looks_like_lang_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && !s.contains('\n') && (lang::from_pot_name(s).is_some() || s.eq_ignore_ascii_case("auto"))
}

/// `Translate into X:\n"""\n本文\n"""` を読む。改行は `\r\n` でもよい。
fn parse_pot_default(user: &str) -> Option<(String, String)> {
    let s = user.replace("\r\n", "\n");
    let rest = s.strip_prefix("Translate into ")?;
    let (name, rest) = rest.split_once(":\n")?;
    if name.contains('\n') || name.trim().is_empty() {
        return None;
    }
    let body = rest.strip_prefix("\"\"\"\n")?;
    let body = body.trim_end_matches(['\n', ' ']);
    let body = body.strip_suffix("\"\"\"")?;
    let body = body.strip_suffix('\n').unwrap_or(body);
    Some((name.trim().to_string(), body.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const POT_SYSTEM: &str = "You are a professional translation engine, please translate the text into a colloquial, professional, elegant and fluent content, without the style of machine translation. You must only translate the text content, never interpret it.";

    #[test]
    fn pot_default_prompt() {
        let m = json!([
            {"role": "system", "content": POT_SYSTEM},
            {"role": "user", "content": "Translate into Japanese:\n\"\"\"\nHello, world.\nSecond line.\n\"\"\""}
        ]);
        let e = extract(&m).unwrap();
        assert_eq!(e.form, InputForm::PotDefault);
        assert_eq!(e.text, "Hello, world.\nSecond line.");
        assert_eq!(e.pot_target, PotTarget::Known(lang::JA));
    }

    #[test]
    fn pot_default_prompt_with_quotes_inside_and_crlf() {
        let m = json!([
            {"role": "system", "content": POT_SYSTEM},
            {"role": "user", "content": "Translate into Simplified Chinese:\r\n\"\"\"\r\nHe said \"\"\"hi\"\"\".\r\n\"\"\""}
        ]);
        let e = extract(&m).unwrap();
        assert_eq!(e.text, "He said \"\"\"hi\"\"\".");
        assert_eq!(e.pot_target.clone(), PotTarget::Known(lang::from_pot_name("Simplified Chinese").unwrap()));
    }

    #[test]
    fn recommended_form() {
        let m = json!([
            {"role": "system", "content": "English"},
            {"role": "user", "content": "会議は来週の月曜日に変更されました。"}
        ]);
        let e = extract(&m).unwrap();
        assert_eq!(e.form, InputForm::Recommended);
        assert_eq!(e.text, "会議は来週の月曜日に変更されました。");
        assert_eq!(e.pot_target, PotTarget::Known(lang::EN));
    }

    #[test]
    fn recommended_form_with_unknown_language() {
        let m = json!([
            {"role": "system", "content": "Auto"},
            {"role": "user", "content": "text"}
        ]);
        let e = extract(&m).unwrap();
        assert_eq!(e.form, InputForm::Recommended);
        assert_eq!(e.pot_target, PotTarget::Unknown("Auto".into()));
    }

    #[test]
    fn plain_form_keeps_whole_user_content() {
        let m = json!([
            {"role": "system", "content": "Be helpful."},
            {"role": "user", "content": "Translate this please: hello"}
        ]);
        let e = extract(&m).unwrap();
        assert_eq!(e.form, InputForm::Plain);
        assert_eq!(e.text, "Translate this please: hello");
        assert_eq!(e.pot_target, PotTarget::Absent);
    }

    #[test]
    fn uses_last_user_message_and_array_content() {
        let m = json!([
            {"role": "user", "content": "old"},
            {"role": "assistant", "content": "古い"},
            {"role": "user", "content": [{"type": "text", "text": "new "}, {"type": "text", "text": "text"}]}
        ]);
        assert_eq!(extract(&m).unwrap().text, "new text");
    }

    #[test]
    fn errors() {
        assert_eq!(extract(&json!([])), Err(ExtractError::NoMessages));
        assert_eq!(extract(&json!(null)), Err(ExtractError::NoMessages));
        assert_eq!(
            extract(&json!([{"role": "system", "content": "English"}])),
            Err(ExtractError::NoUserMessage)
        );
    }
}
