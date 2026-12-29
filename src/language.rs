//! Plan the utterance before starting a worker. Every run has an explicit
//! pronunciation language and voice, including after a length-limit retry.
use crate::{native::Voices, voices};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug)]
pub struct Run {
    pub text: String,
    pub language: String,
    pub voice: String,
}

pub struct Selection<'a> {
    pub requested: Option<&'a str>,
    pub default: &'a str,
    pub custom_language: Option<&'a str>,
    pub language: Option<&'a str>,
    pub fixed: bool,
    pub enabled: &'a [String],
    pub voices: &'a Voices,
}

impl Selection<'_> {
    pub fn plan(&self, input: &str) -> Result<Vec<Run>, &'static str> {
        let name = self.requested.unwrap_or(self.default);
        let alias = voices::ALIASES.contains(&name);
        let native = self
            .custom_language
            .or_else(|| {
                self.voices
                    .get(if alias { self.default } else { name })
                    .map(|v| v.language.as_str())
            })
            .ok_or("Unknown voice")?;
        let forced = self.language.filter(|s| *s != "auto");
        let enabled = |lang: &str| self.enabled.iter().any(|s| s == lang);
        if forced.is_some_and(|lang| !enabled(lang)) {
            return Err("Unsupported language");
        }
        let spans = match forced {
            Some(language) => vec![(input, language)],
            None => detect(input, native),
        };
        let mut runs: Vec<Run> = Vec::new();
        for (text, lang) in spans {
            let lang = if enabled(lang) { lang } else { native };
            let voice = if self.fixed && !runs.is_empty() {
                runs[0].voice.as_str()
            } else if alias {
                voices::alias(name, lang).ok_or("Voice unavailable for this language")?
            } else if self.custom_language.is_some()
                || native == lang
                || self.fixed
                || (forced.is_some() && self.requested.is_some())
            {
                name
            } else {
                voices::counterpart(name, lang).ok_or("Voice unavailable for this language")?
            };
            if self.custom_language.is_none() && !self.voices.contains_key(voice) {
                return Err("Voice unavailable for this language");
            }
            if runs.last().is_some_and(|prev| prev.language == lang) {
                let prev = runs.last_mut().unwrap();
                prev.text.push_str(text);
                continue;
            }
            if runs.len() >= 128 {
                return Err("Too many language switches; split the input or specify language");
            }
            runs.push(Run {
                text: text.to_owned(),
                language: lang.to_owned(),
                voice: voice.to_owned(),
            });
        }
        Ok(runs)
    }
}

fn kana(c: char) -> bool {
    matches!(c,'\u{3041}'..='\u{3096}'|'\u{30a1}'..='\u{30fa}'|'\u{ff66}'..='\u{ff9d}')
}
fn hangul(c: char) -> bool {
    matches!(c,'\u{ac00}'..='\u{d7a3}'|'\u{1100}'..='\u{11ff}'|'\u{3131}'..='\u{318e}')
}

fn detect<'a>(input: &'a str, native: &'a str) -> Vec<(&'a str, &'a str)> {
    // Resolve Han + kana at sentence scope, so a Japanese sentence doesn't
    // change the language of a Chinese paragraph elsewhere in the request.
    let latin = match native {
        "fr" | "de" | "it" | "pt" | "es" => native,
        _ => "en",
    };
    let mut runs = Vec::new();
    let mut start = 0;
    let mut last_end = 0;
    let mut current = None;
    let mut offset = 0;
    for sentence in input.split_inclusive(['。', '！', '？', '!', '?', '\n']) {
        let han = if sentence.contains(kana) { "ja" } else { "zh" };
        for (i, g) in sentence.grapheme_indices(true) {
            let pos = offset + i;
            let c = g.chars().next().unwrap();
            let lang = match c {
                'A'..='Z' | 'a'..='z' | '\u{00c0}'..='\u{024f}' | 'Ａ'..='Ｚ' | 'ａ'..='ｚ'
                    if c.is_alphabetic() =>
                {
                    latin
                }
                '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}' => {
                    han
                }
                c if kana(c) => "ja",
                c if hangul(c) => "ko",
                _ => continue,
            };
            if let Some(prev) = current
                && prev != lang
            {
                let gap = &input[last_end..pos];
                let split = last_end + boundary(gap, prev == latin, lang == latin, c);
                runs.push((&input[start..split], prev));
                start = split;
            }
            current = Some(lang);
            last_end = pos + g.len();
        }
        offset += sentence.len();
    }
    runs.push((&input[start..], current.unwrap_or(native)));
    runs
}

// Punctuation closes the preceding phrase. Keep leading quotes and opening
// brackets with the next one, and keep product versions and dates intact.
fn boundary(gap: &str, from_latin: bool, to_latin: bool, next: char) -> usize {
    let mut split = gap.len();
    if let Some(idx) = gap.find(|c: char| c.is_ascii_digit()) {
        let after = &gap[idx..];
        let attached = !after.ends_with(char::is_whitespace);
        if (from_latin && attached && "年月日号点时分秒岁个次台件元公里天周".contains(next))
            || (to_latin && attached && !after.contains(['。', '，', '！', '？', '\n']))
        {
            split = idx;
        }
    }
    gap[..split]
        .trim_end_matches(['“', '‘', '「', '『', '(', '（', '【', '[', '$', '£', '€'])
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn script_boundaries_keep_words_dates_and_numbers() {
        for (text, expected) in [
            (
                "Please check your email.",
                vec![("Please check your email.", "en")],
            ),
            (
                "用 OpenAI API 生成语音。",
                vec![("用 ", "zh"), ("OpenAI API ", "en"), ("生成语音。", "zh")],
            ),
            (
                "版本v2.1已经发布。",
                vec![("版本", "zh"), ("v2.1", "en"), ("已经发布。", "zh")],
            ),
            (
                "2026年发布iPhone 16。",
                vec![("2026年发布", "zh"), ("iPhone 16。", "en")],
            ),
            (
                "你好。今日は晴れです。Hello! 안녕하세요.",
                vec![
                    ("你好。", "zh"),
                    ("今日は晴れです。", "ja"),
                    ("Hello! ", "en"),
                    ("안녕하세요.", "ko"),
                ],
            ),
            ("3.14", vec![("3.14", "zh")]),
        ] {
            assert_eq!(detect(text, "zh"), expected);
        }
    }
}
