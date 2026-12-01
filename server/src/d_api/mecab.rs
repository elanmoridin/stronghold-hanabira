//! Emulation of the legacy MeCab pipeline used by /d-api/v1/parse*,
//! i.e. mecab-async 0.1.2 (`echo <shell-quoted> | mecab`, dash as /bin/sh)
//! on top of lindera's embedded jumandic.
//!
//! Shell-quote (1.12.0) quoting is lossless, so the text reaching dash's
//! `echo` builtin is always the raw text; the observable transformations are:
//!   - text == "-n"  -> echo prints nothing (no newline)
//!   - dash echo always processes backslash escapes (\n \t \0ooo \c ...)
//!   - output gets a trailing newline (unless \c cut it)
//! MeCab then tokenizes per line, appending an "EOS" record after each line,
//! and mecab-async drops the final EOS (`.slice(0, -2)` on the output lines).
//!
//! Lindera drift: lindera's jumandic occasionally picks a different lattice
//! path than MeCab (same dictionary content, slightly different cost model).
//! The 88 observed full-row differences are corrected through
//! `jumandic_patch::JUMANDIC_PATCH`, measured over 2000 sentences.

use super::jumandic_patch::JUMANDIC_PATCH;
use lindera::segmenter::Segmenter;

/// One output row: [surface, f1..f7], or ["EOS"].
pub type Row = Vec<String>;

/// dash echo builtin escape processing. Returns the bytes echo writes,
/// WITHOUT the trailing newline; `false` means the trailing newline is
/// suppressed ("\c" encountered or arg == "-n" with nothing else).
fn dash_echo(text: &str) -> Vec<u8> {
    if text == "-n" {
        return vec![];
    }
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len() + 1);
    let mut i = 0;
    let mut newline = true;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if b != b'\\' {
            out.push(b);
            continue;
        }
        if i >= bytes.len() {
            // trailing backslash: dash keeps it
            out.push(b'\\');
            break;
        }
        let c = bytes[i];
        i += 1;
        match c {
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'c' => {
                newline = false;
                break;
            }
            b'f' => out.push(0x0c),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(0x0b),
            b'\\' => out.push(b'\\'),
            b'0'..=b'7' => {
                let mut val: u32 = (c - b'0') as u32;
                let mut count = 2;
                while count > 0 && i < bytes.len() && (b'0'..=b'7').contains(&bytes[i]) {
                    val = (val << 3) + (bytes[i] - b'0') as u32;
                    i += 1;
                    count -= 1;
                }
                out.push((val & 0xff) as u8);
            }
            _ => {
                out.push(b'\\');
                out.push(c);
            }
        }
    }
    if newline {
        out.push(b'\n');
    }
    out
}

/// mecab-async: echo output lines -> mecab -> rows, final EOS dropped.
/// MeCab reads the input as a C string (first NUL truncates) and processes
/// line by line.
pub fn mecab_rows(seg: &Segmenter, text: &str) -> Vec<Row> {
    let input = dash_echo(text);
    mecab_rows_raw(seg, &input)
}

fn mecab_rows_raw(seg: &Segmenter, input: &[u8]) -> Vec<Row> {
    // C-string semantics: truncate at the first NUL.
    let input = match input.iter().position(|&b| b == 0) {
        Some(p) => &input[..p],
        None => input,
    };

    // Split into lines; a trailing newline terminates the last line.
    let mut lines: Vec<&[u8]> = input.split(|&b| b == b'\n').collect();
    if input.last() == Some(&b'\n') {
        lines.pop();
    }
    if input.is_empty() {
        lines.clear();
    }

    let mut rows: Vec<Row> = vec![];
    for line in lines {
        // MeCab processes long input lines in ~8191-byte chunks; each chunk
        // gets its own EOS record. Snap chunk boundaries to char boundaries
        // (documented divergence: MeCab splits mid-UTF-8 and tokenizes the
        // broken byte fragments as unknown chars).
        let mut start = 0usize;
        loop {
            let end = if line.len() - start > 8191 {
                let mut e = start + 8191;
                // snap back to a UTF-8 char boundary (not a continuation byte)
                while e > start && (line[e] & 0xc0) == 0x80 {
                    e -= 1;
                }
                e
            } else {
                line.len()
            };
            let chunk = String::from_utf8_lossy(&line[start..end]).into_owned();
            let mut worker = seg.new_worker();
            worker.set_max_grouping_len(Some(24));
            if let Ok(toks) = worker.segment(&chunk) {
                for mut t in toks {
                    let mut row: Row = vec![t.surface.to_string()];
                    row.extend(t.details().iter().map(|d| d.to_string()));
                    apply_patch(&mut row);
                    rows.push(row);
                }
            }
            rows.push(vec!["EOS".to_string()]);
            if end == line.len() {
                break;
            }
            start = end;
        }
    }
    // mecab-async: result.slice(0, -2) drops the final EOS record.
    if rows.last().map(|r| r.as_slice()) == Some(&["EOS".to_string()][..]) {
        rows.pop();
    }
    rows
}

/// Replace a lindera row by the row MeCab emits (drift patch table).
fn apply_patch(row: &mut Row) {
    if row.len() != 8 {
        return;
    }
    let key: [&str; 8] = [
        &row[0], &row[1], &row[2], &row[3], &row[4], &row[5], &row[6], &row[7],
    ];
    if let Ok(idx) = JUMANDIC_PATCH.binary_search_by(|(from, _)| from.cmp(&key)) {
        let (_, to) = &JUMANDIC_PATCH[idx];
        for (i, v) in to.iter().enumerate() {
            row[i] = v.to_string();
        }
    }
}

/// JS String(value) for the JSON body values the legacy endpoint can receive
/// without crashing (objects/arrays crash inside mecab-async -> 500).
pub fn js_stringify(v: &serde_json::Value) -> Option<String> {
    use serde_json::Value::*;
    Some(match v {
        String(s) => s.clone(),
        Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                let f = n.as_f64().unwrap_or(0.0);
                if f == f.trunc() && f.abs() < 1e15 {
                    format!("{f:.0}")
                } else {
                    n.to_string()
                }
            }
        }
        Bool(b) => b.to_string(),
        Null => "null".to_string(),
        _ => return None,
    })
}

/// Missing `text` -> String(undefined) = "undefined".
pub fn body_text(body: &serde_json::Value) -> Option<String> {
    match body.get("text") {
        None => Some("undefined".to_string()),
        Some(v) => js_stringify(v),
    }
}

// ---- endpoint payloads ----------------------------------------------------

/// /d-api/v1/parse: result.map(entry => entry[7]) — EOS rows yield null.
pub fn parse_payload(rows: &[Row]) -> serde_json::Value {
    serde_json::Value::Array(
        rows.iter()
            .map(|r| match r.get(7) {
                Some(s) => serde_json::Value::String(s.clone()),
                None => serde_json::Value::Null,
            })
            .collect(),
    )
}

/// /d-api/v1/parse-json: raw rows.
pub fn parse_json_payload(rows: &[Row]) -> serde_json::Value {
    serde_json::json!(rows)
}

/// /d-api/v1/parse-simple: {original, dictionary, furigana}; undefined fields
/// are omitted by JSON.stringify (EOS rows keep only "original").
pub fn parse_simple_payload(rows: &[Row]) -> serde_json::Value {
    serde_json::Value::Array(
        rows.iter()
            .map(|r| {
                let mut o = serde_json::Map::new();
                o.insert(
                    "dictionary".into(),
                    r.get(5)
                        .map(|s| serde_json::Value::String(s.clone()))
                        .unwrap_or(serde_json::Value::Null),
                );
                o.insert(
                    "furigana".into(),
                    r.get(6)
                        .map(|s| serde_json::Value::String(s.clone()))
                        .unwrap_or(serde_json::Value::Null),
                );
                o.insert(
                    "original".into(),
                    r.first()
                        .map(|s| serde_json::Value::String(s.clone()))
                        .unwrap_or(serde_json::Value::Null),
                );
                // strip nulls (JSON.stringify omits undefined)
                o.retain(|_, v| !v.is_null());
                serde_json::Value::Object(o)
            })
            .collect(),
    )
}

/// JS "s".split(/([。．！？\n])/) etc: pieces alternate text/separator,
/// empty pieces included, then .filter(Boolean) drops empties.
fn js_split_capture(text: &str, seps: &[char]) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    for ch in text.chars() {
        if seps.contains(&ch) {
            out.push(std::mem::take(&mut cur));
            out.push(ch.to_string());
        } else {
            cur.push(ch);
        }
    }
    out.push(cur);
    out.retain(|s| !s.is_empty());
    out
}

pub fn js_trim_str(s: &str) -> &str {
    super::kuroshiro::js_trim(s)
}

/// parse-split book mode: lines trimmed, joined with " ", split on 。．！？.
/// Returns Err(()) when the legacy handler would throw (500).
pub fn parse_split_book(seg: &Segmenter, text: &str) -> Result<serde_json::Value, ()> {
    // JS text.length (UTF-16 units) > 5000 -> throw
    if text.encode_utf16().count() > 5000 {
        return Err(());
    }
    let trimmed: Vec<&str> = text.split('\n').map(js_trim_str).collect();
    let combined = trimmed.join(" ");
    let sentences = js_split_capture(&combined, &['。', '．', '！', '？']);
    Ok(split_impl(seg, &sentences))
}

/// parse-split lyrics mode: lines trimmed, rejoined with \n, split also on \n.
pub fn parse_split_lyrics(seg: &Segmenter, text: &str) -> Result<serde_json::Value, ()> {
    if text.encode_utf16().count() > 5000 {
        return Err(());
    }
    let trimmed: Vec<&str> = text.split('\n').map(js_trim_str).collect();
    let combined = trimmed.join("\n");
    let sentences = js_split_capture(&combined, &['。', '．', '！', '？', '\n']);
    Ok(split_impl(seg, &sentences))
}

fn split_impl(seg: &Segmenter, sentences: &[String]) -> serde_json::Value {
    let mut results = vec![];
    let mut i = 0;
    while i < sentences.len() {
        let sentence = format!(
            "{}{}",
            sentences[i],
            sentences.get(i + 1).cloned().unwrap_or_default()
        );
        let rows = mecab_rows(seg, &sentence);
        let parsed: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| {
                let original = r.first().cloned().unwrap_or_default();
                let dictionary = r.get(5).cloned().unwrap_or_default();
                let reading = r.get(6).cloned().unwrap_or_default();
                let furigana = if original == reading {
                    String::new()
                } else {
                    reading
                };
                serde_json::json!({
                    "dictionary": dictionary,
                    "furigana": furigana,
                    "original": original,
                })
            })
            .filter(|o| o["original"] != "EOS")
            .collect();
        results.push(serde_json::Value::Array(parsed));
        i += 2;
    }
    serde_json::Value::Array(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_of(seg: &Segmenter, text: &str) -> Vec<Row> {
        mecab_rows(seg, text)
    }

    fn jumandic() -> Segmenter {
        let dict = lindera::dictionary::load_dictionary("embedded://jumandic").unwrap();
        Segmenter::new(lindera::mode::Mode::Normal, dict, None)
    }

    #[test]
    fn echo_edge_cases_match_oracle() {
        let seg = jumandic();
        assert!(rows_of(&seg, "").is_empty());
        assert!(rows_of(&seg, "-n").is_empty());
        assert!(rows_of(&seg, "123")[0][0] == "123");
        assert_eq!(rows_of(&seg, "undefined")[0][0], "undefined");
        // \c cuts output
        let r = rows_of(&seg, "a\\cb");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0][0], "a");
        // octal escape
        let r = rows_of(&seg, "\\141bc");
        assert_eq!(r[0][0], "abc");
        // multi-line keeps intermediate EOS rows
        let r = rows_of(&seg, "a\\nb");
        assert!(r
            .iter()
            .any(|row| row.as_slice() == ["EOS".to_string()][..].as_ref()));
    }

    #[test]
    fn parse_fixture_sentence() {
        let seg = jumandic();
        let rows = rows_of(&seg, "今日は学校に行きます。");
        assert_eq!(rows[0][7], "代表表記:今日/きょう カテゴリ:時間");
        assert_eq!(rows.last().unwrap()[7], "*"); // 。 patched
    }

    #[test]
    fn split_book_basic() {
        let seg = jumandic();
        let v = parse_split_book(&seg, "今日は学校に行きます。昨日、寿司を食べました。").unwrap();
        let arr = v.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0][0]["original"], "今日");
        assert_eq!(arr[0][0]["furigana"], "きょう");
        assert_eq!(arr[0][1]["furigana"], "");
        // trailing sentence gets the 。 appended
        assert_eq!(arr[0].as_array().unwrap().last().unwrap()["original"], "。");
    }

    #[test]
    fn split_too_long() {
        let seg = jumandic();
        assert!(parse_split_book(&seg, &"あ".repeat(5001)).is_err());
        assert!(parse_split_book(&seg, &"あ".repeat(5000)).is_ok());
    }
}
