//! Port of kuroshiro 1.1.2 util.js conversion helpers
//! (toRawHiragana / toRawKatakana / toRawRomaji) with the hepburn table.
//!
//! JS strings are UTF-16; all table keys are BMP so we operate on `Vec<u16>`
//! wherever kuroshiro indexes with `str[i]`/`substring`, which keeps surrogate
//! handling byte-identical.

use crate::d_api::romaji_table::{HEPBURN, HEPBURN_MAX_KEY};

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn from_utf16(v: &[u16]) -> String {
    String::from_utf16_lossy(v)
}

fn table_lookup(key: &[u16]) -> Option<&'static str> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let map = MAP.get_or_init(|| HEPBURN.iter().copied().collect());
    map.get(from_utf16(key).as_str()).copied()
}

/// kuroshiro toRawHiragana: [...str].map over code points.
pub fn to_raw_hiragana(s: &str) -> String {
    s.chars()
        .map(|ch| {
            let c = ch as u32;
            if c > 0x30a0 && c < 0x30f7 {
                char::from_u32(c - 0x60).unwrap()
            } else {
                ch
            }
        })
        .collect()
}

/// kuroshiro toRawKatakana.
pub fn to_raw_katakana(s: &str) -> String {
    s.chars()
        .map(|ch| {
            let c = ch as u32;
            if c > 0x3040 && c < 0x3097 {
                char::from_u32(c + 0x60).unwrap()
            } else {
                ch
            }
        })
        .collect()
}

fn is_hatu_follow(u: u16) -> bool {
    // あいうえおアイウエオぁぃぅぇぉァィゥェォやゆよヤユヨゃゅょャュョ
    matches!(
        u,
        0x3042
            | 0x3044
            | 0x3046
            | 0x3048
            | 0x304a
            | 0x30a2
            | 0x30a4
            | 0x30a6
            | 0x30a8
            | 0x30aa
            | 0x3041
            | 0x3043
            | 0x3045
            | 0x3047
            | 0x3049
            | 0x30a1
            | 0x30a3
            | 0x30a5
            | 0x30a7
            | 0x30a9
            | 0x3084
            | 0x3086
            | 0x3088
            | 0x30e4
            | 0x30e6
            | 0x30e8
            | 0x3083
            | 0x3085
            | 0x3087
            | 0x30e3
            | 0x30e5
            | 0x30e7
    )
}

/// kuroshiro toRawRomaji, hepburn only (the only system the API uses).
pub fn to_raw_romaji_hepburn(s: &str) -> String {
    let mut units = utf16(s);

    // [NIPPON|HEPBURN] 撥音の特殊表記: insert "'" after ん/ン before vowels/ya-yu-yo
    let mut indices: Vec<usize> = vec![];
    for i in 0..units.len() {
        if (units[i] == 0x3093 || units[i] == 0x30f3)
            && i + 1 < units.len()
            && is_hatu_follow(units[i + 1])
        {
            indices.push(i + 1);
        }
    }
    if !indices.is_empty() {
        let mut out: Vec<u16> = Vec::with_capacity(units.len() + indices.len());
        let mut prev = 0;
        for &idx in &indices {
            out.extend_from_slice(&units[prev..idx]);
            out.push(b'\'' as u16);
            prev = idx;
        }
        out.extend_from_slice(&units[prev..]);
        units = out;
    }

    // [ALL] kana to roman chars
    let mut result: Vec<u16> = Vec::new();
    let mut pnt = 0usize;
    while pnt < units.len() {
        if pnt + HEPBURN_MAX_KEY <= units.len() {
            if let Some(r) = table_lookup(&units[pnt..pnt + HEPBURN_MAX_KEY]) {
                result.extend(utf16(r));
                pnt += HEPBURN_MAX_KEY;
                continue;
            }
        }
        if let Some(r) = table_lookup(&units[pnt..pnt + 1]) {
            result.extend(utf16(r));
        } else {
            result.push(units[pnt]);
        }
        pnt += 1;
    }
    let mut result = from_utf16(&result);

    // reg_tsu: /(っ|ッ)([bcdfghijklmnopqrstuvwyz])/gm -> "$2$2"
    {
        let re = regex::Regex::new(r"(っ|ッ)([bcdfghijklmnopqrstuvwyz])").unwrap();
        result = re.replace_all(&result, "$2$2").into_owned();
    }
    // [PASSPORT|HEPBURN] cc -> tc
    result = result.replace("cc", "tc");
    // reg_xtsu: /っ|ッ/gm -> "tsu"
    result = result.replace(['っ', 'ッ'], "tsu");
    // [PASSPORT|HEPBURN] 撥音 b, m, p
    result = result.replace("nm", "mm");
    result = result.replace("nb", "mb");
    result = result.replace("np", "mp");
    // [HEPBURN] 長音変換
    result = result.replace("aー", "ā");
    result = result.replace("iー", "ī");
    result = result.replace("uー", "ū");
    result = result.replace("eー", "ē");
    result = result.replace("oー", "ō");

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hepburn_basics() {
        assert_eq!(to_raw_romaji_hepburn("キョウハ"), "kyouha");
        assert_eq!(to_raw_romaji_hepburn("ジェリー"), "jerī");
        assert_eq!(to_raw_romaji_hepburn("ルイージ"), "ruīji");
        assert_eq!(to_raw_romaji_hepburn("っ"), "tsu");
        assert_eq!(to_raw_romaji_hepburn("ガッコウ"), "gakkou");
        assert_eq!(to_raw_romaji_hepburn("ンッン"), "nnn");
        assert_eq!(to_raw_romaji_hepburn("。、"), ".,");
        assert_eq!(to_raw_romaji_hepburn("１２３"), "123");
        assert_eq!(to_raw_romaji_hepburn("シンヨウ"), "shin'you");
        assert_eq!(to_raw_romaji_hepburn("チェ"), "che");
        assert_eq!(to_raw_romaji_hepburn("トゥ"), "tu");
        assert_eq!(to_raw_romaji_hepburn("マッチ"), "matchi");
    }

    #[test]
    fn hiragana_katakana_roundtrip() {
        assert_eq!(to_raw_hiragana("キョウ"), "きょう");
        assert_eq!(to_raw_katakana("きょう"), "キョウ");
        assert_eq!(to_raw_hiragana("a1。"), "a1。");
        // expectations verified against kuroshiro lib/util.js under node
        assert_eq!(to_raw_hiragana("ヶ"), "ゖ");
        assert_eq!(to_raw_hiragana("ー"), "ー");
    }
}
