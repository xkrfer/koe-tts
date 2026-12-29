//! Split at sentence/clause boundaries, keeping UTF-8 grapheme clusters intact.
use unicode_segmentation::UnicodeSegmentation;

fn boundary(s: &str, end: usize) -> u8 {
    let prefix = s[..end].trim_end_matches(['”', '’', '」', '』', '"', ')', '）', '】']);
    let rest = &s[end..];
    if rest.starts_with([
        '”', '’', '」', '』', '"', ')', '）', '】', '!', '?', '！', '？',
    ]) {
        return 0;
    }
    match prefix.chars().next_back() {
        Some('\n' | '。' | '！' | '？' | '!' | '?' | '…') => 4,
        Some('.') if rest.is_empty() || rest.starts_with(char::is_whitespace) => 4,
        Some('；' | ';' | '：' | ':' | '，' | '、' | ',')
            if !rest.starts_with(|c: char| c.is_ascii_digit()) =>
        {
            3
        }
        Some(c) if c.is_whitespace() => 2,
        _ => 1,
    }
}

// Digits may expand to several spoken words. The engine's truncation flag is
// authoritative; a weighted length is only a first guess for each call.
fn cost(g: &str) -> usize {
    if g.as_bytes()[0].is_ascii_digit() {
        6
    } else if g.is_ascii() {
        1
    } else {
        4
    }
}

pub fn chunks(mut s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    while !s.is_empty() {
        let budget = if out.is_empty() { 96 } else { 208 };
        let mut score = (0, 0);
        let mut total = 0;
        for (offset, g) in s.grapheme_indices(true) {
            total += cost(g);
            let end = offset + g.len();
            if total > budget {
                if score.1 == 0 {
                    score.1 = offset;
                }
                break;
            }
            let rank = boundary(s, end);
            if end == s.len() || (rank == 4 && total >= budget / 4) {
                score.1 = end;
                break;
            }
            if rank > 0 && (total >= budget / 3 || score.1 == 0) {
                score = score.max((if total < budget / 3 { 1 } else { rank }, end));
            }
        }
        let (part, tail) = s.split_at(score.1);
        out.push(part);
        s = tail;
    }
    out
}

pub fn smaller(s: &str) -> Option<(&str, &str)> {
    let s = s.trim();
    let n = s.graphemes(true).count();
    let (_, pos) = s
        .grapheme_indices(true)
        .enumerate()
        .filter(|(i, _)| *i > 0 && *i >= n / 4 && *i <= (n * 3).div_ceil(4))
        .map(|(i, (pos, _))| ((boundary(s, pos), usize::MAX - i.abs_diff(n / 2)), pos))
        .max()?;
    Some(s.split_at(pos))
}

pub fn pause(s: &str) -> usize {
    if s.ends_with('\n') {
        200
    } else {
        match boundary(s, s.len()) {
            4 => 110,
            3 => 50,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splits_losslessly() {
        for s in [
            "今天天气很不错。我们去郊外走走吧！".repeat(200),
            "no spaces".repeat(350),
            "巨大的数字 0123456789，こんにちは。👨‍👩‍👦e\u{301}\n".repeat(50),
            "测".repeat(5000),
        ] {
            let parts = chunks(&s);
            assert_eq!(parts.concat(), s);
            assert!(
                parts
                    .iter()
                    .all(|p| !p.is_empty() && p.graphemes(true).map(cost).sum::<usize>() <= 208)
            );
        }
        assert!(smaller("👨‍👩‍👦").is_none());
        assert_eq!(smaller("甲乙，丙丁"), Some(("甲乙，", "丙丁")));
        assert_eq!(
            chunks("今天的气温是23.5度。明天呢？")[0],
            "今天的气温是23.5度。"
        );
    }
}
