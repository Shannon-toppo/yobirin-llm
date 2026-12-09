//! 言語の対応表と、文字の種類による判定。

/// 言語の情報。`code` はモデルに渡す言語コード（PLaMo の表記に合わせる）、`name` は英語の言語名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lang {
    pub code: &'static str,
    pub name: &'static str,
}

/// pot の言語名（OpenAI サービスの `$to` に入る文字列）と言語コードの対応表。
/// pot-desktop `src/services/translate/openai/info.ts` の `Language` に合わせている（`Auto` を除く 31 言語）。
const POT_LANGS: &[(&str, &str)] = &[
    ("Simplified Chinese", "zh-hans"),
    ("Traditional Chinese", "zh-hant"),
    ("Cantonese", "yue"),
    ("Japanese", "ja"),
    ("English", "en"),
    ("Korean", "ko"),
    ("French", "fr"),
    ("Spanish", "es"),
    ("Russian", "ru"),
    ("German", "de"),
    ("Italian", "it"),
    ("Turkish", "tr"),
    ("Portuguese", "pt"),
    ("Brazilian Portuguese", "pt-br"),
    ("Vietnamese", "vi"),
    ("Indonesian", "id"),
    ("Thai", "th"),
    ("Malay", "ms"),
    ("Arabic", "ar"),
    ("Hindi", "hi"),
    ("Mongolian", "mn"),
    ("Mongolian(Cyrillic)", "mn"),
    ("Khmer", "km"),
    ("Norwegian Bokmål", "nb"),
    ("Norwegian Nynorsk", "nn"),
    ("Persian", "fa"),
    ("Swedish", "sv"),
    ("Polish", "pl"),
    ("Dutch", "nl"),
    ("Ukrainian", "uk"),
    ("Hebrew", "he"),
];

pub const JA: Lang = Lang { code: "ja", name: "Japanese" };
pub const EN: Lang = Lang { code: "en", name: "English" };

/// pot の言語名から言語を引く。大文字・小文字と前後の空白は無視する。
/// `Auto` や未知の名前は None。
pub fn from_pot_name(name: &str) -> Option<Lang> {
    let n = name.trim();
    POT_LANGS
        .iter()
        .find(|(pot, _)| pot.eq_ignore_ascii_case(n))
        .map(|&(pot, code)| Lang { code, name: pot })
}

/// 本文に日本語の文字（ひらがな・カタカナ・漢字）が含まれているか。
///
/// 漢字だけの中国語も「日本語」と判定するが、auto（日本語⇔英語）の用途では
/// 「英語に訳す」側に倒れるので問題にならない。
pub fn contains_japanese(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c,
            '\u{3040}'..='\u{309F}'   // ひらがな
            | '\u{30A0}'..='\u{30FF}' // カタカナ
            | '\u{31F0}'..='\u{31FF}' // カタカナ拡張
            | '\u{FF66}'..='\u{FF9F}' // 半角カタカナ
            | '\u{4E00}'..='\u{9FFF}' // CJK 統合漢字
            | '\u{3400}'..='\u{4DBF}' // CJK 統合漢字拡張 A
        )
    })
}

/// 日本語⇔英語の自動切り替え：日本語の文字があれば英語へ、なければ日本語へ。
pub fn auto_ja_en(text: &str) -> Lang {
    if contains_japanese(text) { EN } else { JA }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pot_names() {
        assert_eq!(from_pot_name("Japanese"), Some(JA));
        assert_eq!(from_pot_name(" english "), Some(EN));
        assert_eq!(from_pot_name("Simplified Chinese").unwrap().code, "zh-hans");
        assert_eq!(from_pot_name("Norwegian Bokmål").unwrap().code, "nb");
        assert_eq!(from_pot_name("Auto"), None);
        assert_eq!(from_pot_name("Klingon"), None);
        assert_eq!(POT_LANGS.len(), 31, "pot の Language から Auto を除いた 31 言語");
    }

    #[test]
    fn japanese_detection() {
        assert!(contains_japanese("会議は来週です"));
        assert!(contains_japanese("ｶﾀｶﾅ"));
        assert!(contains_japanese("Hello 世界"));
        assert!(!contains_japanese("Hello, world! 123"));
        assert!(!contains_japanese("Ünïcödé — “quotes”"));
        assert_eq!(auto_ja_en("こんにちは"), EN);
        assert_eq!(auto_ja_en("Good morning"), JA);
    }
}
