//! Port of kuroshiro 1.1.2 core.js convert() + util.js patchTokens, on top of
//! lindera (IPADIC) as a kuromoji 0.1.2 replacement.
//!
//! Fidelity notes:
//! - JS strings are UTF-16; token surfaces are handled as `Vec<u16>` wherever
//!   kuroshiro indexes by position.
//! - kuromoji's Tokenizer.splitByPunctuation cuts the input after every 、 or
//!   。 and tokenizes each chunk independently (lattice boundary).
//! - Unknown-word tokens get no reading/pronunciation (kuromoji's
//!   formatUnknownEntry), which patchTokens then backfills.

use super::romaji::{to_raw_hiragana, to_raw_katakana, to_raw_romaji_hepburn};
use lindera::segmenter::Segmenter;

#[derive(Debug, Clone)]
pub struct KToken {
    pub surface: String,
    pub pos: String,
    pub reading: Option<String>,
    pub pronunciation: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum To {
    Hiragana,
    Katakana,
    Romaji,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConvMode {
    Normal,
    Okurigana,
    Furigana,
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn from_utf16(v: &[u16]) -> String {
    String::from_utf16_lossy(v)
}

// ---- kuroshiro util.js char classes (per first UTF-16 unit) ----

fn is_hiragana(u: u16) -> bool {
    (0x3040..=0x309f).contains(&u)
}
fn is_katakana(u: u16) -> bool {
    (0x30a0..=0x30ff).contains(&u)
}
fn is_kana(u: u16) -> bool {
    is_hiragana(u) || is_katakana(u)
}
fn is_kanji(u: u16) -> bool {
    (0x4e00..=0x9fcf).contains(&u)
        || (0xf900..=0xfaff).contains(&u)
        || (0x3400..=0x4dbf).contains(&u)
}
fn is_japanese(u: u16) -> bool {
    is_kana(u) || is_kanji(u)
}
fn has_japanese(s: &str) -> bool {
    utf16(s).iter().any(|&u| is_japanese(u))
}
fn has_kanji(s: &str) -> bool {
    utf16(s).iter().any(|&u| is_kanji(u))
}
fn has_hiragana(s: &str) -> bool {
    utf16(s).iter().any(|&u| is_hiragana(u))
}
fn has_katakana(s: &str) -> bool {
    utf16(s).iter().any(|&u| is_katakana(u))
}

/// JS String.prototype.trim whitespace set.
fn is_js_ws(u: u16) -> bool {
    matches!(
        u,
        0x0009..=0x000d
            | 0x0020
            | 0x00a0
            | 0x1680
            | 0x2000..=0x200a
            | 0x2028
            | 0x2029
            | 0x202f
            | 0x205f
            | 0x3000
            | 0xfeff
    )
}

pub fn js_trim(s: &str) -> &str {
    s.trim_matches(|c| is_js_ws(c as u32 as u16) && (c as u32) <= 0xffff)
}

/// kuromoji Tokenizer.splitByPunctuation: cut after every 、 or 。.
fn split_by_punctuation(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    for ch in text.chars() {
        cur.push(ch);
        if ch == '、' || ch == '。' {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Tokenize like kuroshiro-analyzer-kuromoji: "" (after trim) -> [], else
/// kuromoji.tokenize(str) with punctuation sentence splitting.
pub fn analyze(seg: &Segmenter, text: &str) -> Vec<KToken> {
    if js_trim(text).is_empty() {
        return vec![];
    }
    let mut out = vec![];
    for chunk in split_by_punctuation(text) {
        let mut worker = seg.new_worker();
        // IPADIC char.def puts TAB/LF/VT in the SPACE class with ' '; kuromoji
        // costs them like ' ', but lindera's lattice treats them differently
        // (e.g. "\n三行目" -> 三|行 instead of kuromoji's 三行). All are one
        // byte, so segment a ' '-substituted copy and take surfaces from the
        // original by byte offset.
        let subst: String = chunk
            .chars()
            .map(|c| {
                if matches!(c, '\t' | '\n' | '\u{0b}') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let toks = match worker.segment(&subst) {
            Ok(t) => t,
            Err(_) => continue,
        };
        for mut t in toks {
            let details: Vec<String> = t.details().iter().map(|d| d.to_string()).collect();
            let surface = chunk[t.byte_start..t.byte_end].to_string();
            // kuromoji: KNOWN tokens get reading (features[8]) / pronunciation
            // (features[9]); UNKNOWN tokens get neither (formatUnknownEntry).
            // lindera fills unknown/missing fields with "*" -> undefined.
            let field = |k: usize| details.get(k).filter(|v| v.as_str() != "*").cloned();
            out.push(KToken {
                surface,
                pos: details.first().cloned().unwrap_or_default(),
                reading: field(7),
                pronunciation: field(8),
            });
        }
    }
    out
}

/// Intentional divergence from legacy (stronghold): IPADIC sometimes groups
/// kanji into a token it has no reading for (e.g. 試着), and kuroshiro then
/// "reads" the kanji as itself (<rt>試着</rt>, romaji "試着shita…"). Legacy
/// kuromoji was wrong on the same input too (試 unread). For such tokens, ask
/// JUMANDIC: if every sub-token of the surface is a known word with a
/// reading, use the concatenated reading. Otherwise leave the token as is.
pub fn fill_unknown_kanji_readings(tokens: &mut [KToken], juman: &Segmenter) {
    for t in tokens.iter_mut() {
        if t.reading.as_deref().is_some_and(|r| !r.is_empty()) || !has_kanji(&t.surface) {
            continue;
        }
        let mut worker = juman.new_worker();
        let Ok(subs) = worker.segment(&t.surface) else {
            continue;
        };
        let mut reading = String::new();
        let mut ok = !subs.is_empty();
        for mut st in subs {
            let r = st.details().get(5).map(|d| d.to_string());
            match r {
                Some(r) if !st.word_id.is_unknown() && r != "*" && !r.is_empty() => {
                    reading.push_str(&r)
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            t.reading = Some(to_raw_katakana(&reading));
        }
    }
}

/// kuroshiro util.js patchTokens, verbatim.
pub fn patch_tokens(tokens: &mut Vec<KToken>) {
    // patch for token structure
    for t in tokens.iter_mut() {
        if has_japanese(&t.surface) {
            let reading = t.reading.clone().unwrap_or_default();
            if reading.is_empty() {
                let units = utf16(&t.surface);
                if units.iter().all(|&u| is_kana(u)) {
                    t.reading = Some(to_raw_katakana(&t.surface));
                } else {
                    t.reading = Some(t.surface.clone());
                }
            } else if has_hiragana(&reading) {
                t.reading = Some(to_raw_katakana(&reading));
            }
        } else {
            t.reading = Some(t.surface.clone());
        }
    }

    // patch for 助動詞"う" after 動詞
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].pos == "助動詞"
            && (tokens[i].surface == "う" || tokens[i].surface == "ウ")
            && i >= 1
            && tokens[i - 1].pos == "動詞"
        {
            {
                let next = tokens.remove(i);
                let prev = &mut tokens[i - 1];
                prev.surface.push('う');
                match &mut prev.pronunciation {
                    Some(p) => p.push('ー'),
                    slot @ None => {
                        *slot = Some(format!("{}ー", prev.reading.clone().unwrap_or_default()));
                    }
                }
                if let Some(r) = &mut prev.reading {
                    r.push('ウ');
                }
                drop(next);
                i -= 1;
                continue;
            }
        }
        i += 1;
    }

    // patch for "っ" at the tail of 動詞、形容詞
    let mut j = 0;
    while j < tokens.len() {
        let surf_u = utf16(&tokens[j].surface);
        if (tokens[j].pos == "動詞" || tokens[j].pos == "形容詞")
            && surf_u.len() > 1
            && (*surf_u.last().unwrap() == 'っ' as u16 || *surf_u.last().unwrap() == 'ッ' as u16)
            && j + 1 < tokens.len()
            && (tokens[j + 1].pos == "動詞" || tokens[j + 1].pos == "助動詞")
        {
            {
                let next = tokens.remove(j + 1);
                let prev = &mut tokens[j];
                prev.surface.push_str(&next.surface);
                match &mut prev.pronunciation {
                    Some(p) => {
                        // JS: pron += next.pronunciation (undefined -> "undefined")
                        p.push_str(next.pronunciation.as_deref().unwrap_or("undefined"));
                    }
                    slot @ None => {
                        *slot = Some(format!(
                            "{}{}",
                            prev.reading.clone().unwrap_or_default(),
                            next.reading.clone().unwrap_or_default()
                        ));
                    }
                }
                if let Some(r) = &mut prev.reading {
                    r.push_str(&next.reading.unwrap_or_default());
                }
                j = j.saturating_sub(1);
                continue;
            }
        }
        j += 1;
    }
}

// ---- regex emulation for the (.*) group patterns ----

#[derive(Debug, Clone, Copy)]
enum Pat {
    Lit(u16),
    Star,
}

fn is_line_terminator(u: u16) -> bool {
    // JS `.` excludes \n \r \u2028 \u2029
    matches!(u, 0x0a | 0x0d | 0x2028 | 0x2029)
}

/// Backtracking match; returns group spans (UTF-16 indices) on success.
/// `anchored` emulates `^...$`, otherwise emulates unanchored RegExp.exec
/// (leftmost match).
fn pattern_exec(pat: &[Pat], input: &[u16], anchored: bool) -> Option<Vec<(usize, usize)>> {
    fn rec(
        pat: &[Pat],
        input: &[u16],
        pi: usize,
        ii: usize,
        groups: &mut Vec<(usize, usize)>,
        need_end: bool,
    ) -> Option<usize> {
        if pi == pat.len() {
            if need_end && ii != input.len() {
                return None;
            }
            return Some(ii);
        }
        match pat[pi] {
            Pat::Lit(c) => {
                if ii < input.len() && input[ii] == c {
                    rec(pat, input, pi + 1, ii + 1, groups, need_end)
                } else {
                    None
                }
            }
            Pat::Star => {
                let mut max = ii;
                while max < input.len() && !is_line_terminator(input[max]) {
                    max += 1;
                }
                let mut take = max;
                loop {
                    groups.push((ii, take));
                    if let Some(end) = rec(pat, input, pi + 1, take, groups, need_end) {
                        return Some(end);
                    }
                    groups.pop();
                    if take == ii {
                        return None;
                    }
                    take -= 1;
                }
            }
        }
    }

    if anchored {
        let mut groups = vec![];
        return rec(pat, input, 0, 0, &mut groups, true).map(|_| groups);
    }
    for start in 0..=input.len() {
        let mut groups = vec![];
        if rec(pat, input, 0, start, &mut groups, false).is_some() {
            return Some(groups);
        }
    }
    None
}

/// One notation: [basic, basic_type(1=kanji,2=kana,3=others), notation(hiragana), pronunciation]
#[derive(Debug)]
struct Notation {
    basic: String,
    ntype: u8,
    notation: String,
    #[allow(dead_code)]
    pronunciation: String,
}

/// kuroshiro getStrType: 0 pure kanji, 1 kanji-kana mixed, 2 pure kana, 3 others.
fn get_str_type(surface_u: &[u16]) -> u8 {
    let mut has_kj = false;
    let mut has_hk = false;
    for &u in surface_u {
        if is_kanji(u) {
            has_kj = true;
        } else if is_hiragana(u) || is_katakana(u) {
            has_hk = true;
        }
    }
    if has_kj && has_hk {
        1
    } else if has_kj {
        0
    } else if has_hk {
        2
    } else {
        3
    }
}

/// Full convert(). Errors mirror kuroshiro throwing (endpoint returns 500).
pub fn convert(seg: &Segmenter, text: &str, to: To, mode: ConvMode) -> Result<String, String> {
    let mut tokens = analyze(seg, text);
    fill_unknown_kanji_readings(&mut tokens, &super::tokenizers().juman);
    patch_tokens(&mut tokens);

    if mode == ConvMode::Normal {
        match to {
            To::Katakana => {
                return Ok(tokens
                    .iter()
                    .map(|t| t.reading.clone().unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(""));
            }
            To::Romaji => {
                return Ok(tokens
                    .iter()
                    .map(|t| {
                        let pre = if has_japanese(&t.surface) {
                            t.pronunciation
                                .clone()
                                .or_else(|| t.reading.clone())
                                .unwrap_or_default()
                        } else {
                            t.surface.clone()
                        };
                        to_raw_romaji_hepburn(&pre)
                    })
                    .collect::<Vec<_>>()
                    .join(""));
            }
            To::Hiragana => {
                let mut out = String::new();
                for t in &tokens {
                    let reading = t.reading.clone().unwrap_or_default();
                    if has_kanji(&t.surface) {
                        if !has_katakana(&t.surface) {
                            out.push_str(&to_raw_hiragana(&reading));
                        } else {
                            // katakana-kanji-mixed token
                            let surf_u = utf16(&t.surface);
                            let mut pat: Vec<Pat> = vec![];
                            for &u in &surf_u {
                                if is_kanji(u) {
                                    pat.push(Pat::Star);
                                } else if is_katakana(u) {
                                    let h = to_raw_hiragana(&from_utf16(&[u]));
                                    for hu in utf16(&h) {
                                        pat.push(Pat::Lit(hu));
                                    }
                                } else {
                                    pat.push(Pat::Lit(u));
                                }
                            }
                            let reading_u = utf16(&to_raw_hiragana(&reading));
                            if let Some(groups) = pattern_exec(&pat, &reading_u, false) {
                                let mut tmp = String::new();
                                let mut pick = 0usize;
                                for &u in &surf_u {
                                    if is_kanji(u) {
                                        let (a, b) = groups[pick];
                                        tmp.push_str(&from_utf16(&reading_u[a..b]));
                                        pick += 1;
                                    } else {
                                        tmp.push_str(&from_utf16(&[u]));
                                    }
                                }
                                out.push_str(&tmp);
                            } else {
                                out.push_str(&to_raw_hiragana(&reading));
                            }
                        }
                    } else {
                        out.push_str(&t.surface);
                    }
                }
                return Ok(out);
            }
        }
    }

    // okurigana / furigana
    let mut notations: Vec<Notation> = vec![];
    for t in &tokens {
        let surf_u = utf16(&t.surface);
        let reading = t.reading.clone().unwrap_or_default();
        match get_str_type(&surf_u) {
            0 => notations.push(Notation {
                basic: t.surface.clone(),
                ntype: 1,
                notation: to_raw_hiragana(&reading),
                pronunciation: t.pronunciation.clone().unwrap_or_else(|| reading.clone()),
            }),
            1 => {
                let mut pat: Vec<Pat> = vec![];
                let mut subs: Vec<Vec<u16>> = vec![];
                let mut last_kanji = false;
                for &u in &surf_u {
                    if is_kanji(u) {
                        if !last_kanji {
                            last_kanji = true;
                            pat.push(Pat::Star);
                            subs.push(vec![u]);
                        } else {
                            subs.last_mut().unwrap().push(u);
                        }
                    } else {
                        last_kanji = false;
                        subs.push(vec![u]);
                        if is_katakana(u) {
                            let h = to_raw_hiragana(&from_utf16(&[u]));
                            for hu in utf16(&h) {
                                pat.push(Pat::Lit(hu));
                            }
                        } else {
                            pat.push(Pat::Lit(u));
                        }
                    }
                }
                let hira_reading = to_raw_hiragana(&reading);
                let hr_u = utf16(&hira_reading);
                if let Some(groups) = pattern_exec(&pat, &hr_u, true) {
                    let mut pick = 0usize;
                    for sub in &subs {
                        if is_kanji(sub[0]) {
                            let (a, b) = groups[pick];
                            let g = from_utf16(&hr_u[a..b]);
                            notations.push(Notation {
                                basic: from_utf16(sub),
                                ntype: 1,
                                notation: g.clone(),
                                pronunciation: to_raw_katakana(&g),
                            });
                            pick += 1;
                        } else {
                            let s = from_utf16(sub);
                            notations.push(Notation {
                                notation: to_raw_hiragana(&s),
                                pronunciation: to_raw_katakana(&s),
                                basic: s,
                                ntype: 2,
                            });
                        }
                    }
                } else {
                    notations.push(Notation {
                        basic: t.surface.clone(),
                        ntype: 1,
                        notation: hira_reading,
                        pronunciation: t.pronunciation.clone().unwrap_or_else(|| reading.clone()),
                    });
                }
            }
            2 => {
                let reading_u = utf16(&reading);
                let pron_u = t.pronunciation.as_ref().map(|p| utf16(p));
                for (c2, &u) in surf_u.iter().enumerate() {
                    let r = reading_u
                        .get(c2)
                        .ok_or_else(|| "reading index out of bounds".to_string())?;
                    notations.push(Notation {
                        basic: from_utf16(&[u]),
                        ntype: 2,
                        notation: to_raw_hiragana(&from_utf16(&[*r])),
                        pronunciation: match &pron_u {
                            Some(p) if c2 < p.len() => from_utf16(&[p[c2]]),
                            _ => from_utf16(&[*r]),
                        },
                    });
                }
            }
            _ => {
                // per UTF-16 unit in JS; the halves of a surrogate pair are
                // concatenated back together, so per-char is equivalent.
                for ch in t.surface.chars() {
                    let s = ch.to_string();
                    notations.push(Notation {
                        basic: s.clone(),
                        ntype: 3,
                        notation: s.clone(),
                        pronunciation: s,
                    });
                }
            }
        }
    }

    let mut result = String::new();
    match to {
        To::Hiragana => {
            for n in &notations {
                if n.ntype != 1 {
                    result.push_str(&n.basic);
                } else if mode == ConvMode::Okurigana {
                    result.push_str(&format!("{}({})", n.basic, n.notation));
                } else {
                    result.push_str(&format!(
                        "<ruby>{}<rp>(</rp><rt>{}</rt><rp>)</rp></ruby>",
                        n.basic, n.notation
                    ));
                }
            }
        }
        // The legacy API only ever requests to=hiragana for these modes.
        _ => return Err("unsupported mode/target combination".into()),
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ipa() -> Segmenter {
        let dict = lindera::dictionary::load_dictionary("embedded://ipadic").unwrap();
        Segmenter::new(lindera::mode::Mode::Normal, dict, None).keep_whitespace(true)
    }

    #[test]
    fn okurigana_and_furigana_notation() {
        let seg = ipa();
        assert_eq!(
            convert(&seg, "食べる", To::Hiragana, ConvMode::Okurigana).unwrap(),
            "食(た)べる"
        );
        assert_eq!(
            convert(&seg, "日本語", To::Hiragana, ConvMode::Furigana).unwrap(),
            "<ruby>日本語<rp>(</rp><rt>にほんご</rt><rp>)</rp></ruby>"
        );
        // astral chars pass through whole (legacy: no U+FFFD)
        assert_eq!(
            convert(&seg, "😀", To::Hiragana, ConvMode::Okurigana).unwrap(),
            "😀"
        );
    }

    #[test]
    fn unknown_kanji_token_gets_jumandic_reading() {
        // corpus #375: IPADIC groups 試着 with no reading
        let seg = ipa();
        let f = convert(&seg, "試着した", To::Hiragana, ConvMode::Furigana).unwrap();
        assert!(f.contains("<rt>しちゃく</rt>"), "{f}");
        assert_eq!(
            convert(&seg, "試着した", To::Hiragana, ConvMode::Normal).unwrap(),
            "しちゃくした"
        );
        assert!(convert(&seg, "試着", To::Romaji, ConvMode::Normal)
            .unwrap()
            .starts_with("shichaku"));
        // unknown to both dictionaries: unchanged legacy fallback
        assert_eq!(
            convert(&seg, "娃", To::Hiragana, ConvMode::Normal).unwrap(),
            "娃"
        );
    }

    #[test]
    fn normal_mode_targets() {
        let seg = ipa();
        assert_eq!(
            convert(&seg, "学校", To::Hiragana, ConvMode::Normal).unwrap(),
            "がっこう"
        );
        assert_eq!(
            convert(&seg, "学校", To::Katakana, ConvMode::Normal).unwrap(),
            "ガッコウ"
        );
        assert_eq!(
            convert(&seg, "学校", To::Romaji, ConvMode::Normal).unwrap(),
            "gakkō" // from the pronunciation ガッコー
        );
    }

    #[test]
    fn newline_tokenized_like_kuromoji_space() {
        // kuromoji: "\n三行目" -> 三行(ミユキ) as after ' '
        let seg = ipa();
        assert_eq!(
            convert(&seg, "\n三行目", To::Hiragana, ConvMode::Normal).unwrap(),
            "\nみゆきめ"
        );
    }

    #[test]
    fn split_punct() {
        assert_eq!(
            super::split_by_punctuation("a、b。c"),
            vec!["a、", "b。", "c"]
        );
        assert_eq!(super::split_by_punctuation("。a"), vec!["。", "a"]);
        assert_eq!(super::split_by_punctuation(""), Vec::<String>::new());
    }
}
