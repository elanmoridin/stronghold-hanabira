//! Dictionary ingest for the d-api (Phase 4): JMdict (yomitan term banks zip)
//! and KANJIDIC2 (xml.gz), replacing MongoDB jmdict + the legacy
//! kanjidic2.json build step.
//!
//! Fidelity notes:
//! - JMdict insertion order must match the legacy Mongo seeding: files in
//!   lexicographic filename order, entries in file order. Verified against the
//!   live legacy service (823/823 cross-file duplicate probes).
//! - `meanings` reproduces streamline_jmdict_json.js extractMeanings exactly
//!   (strings pushed raw; structured-content glossary li.content pushed raw).
//! - The kanjidic conversion reproduces the xmltodict semantics of the legacy
//!   kanjidic2.json: attributes as "@name", text as "#text", repeated child
//!   elements as arrays, empty elements as null, everything strings.
//!   Verified byte-for-byte against the legacy kanjidic2.json artifact.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde_json::{Map, Value};

use crate::Stats;

pub fn create_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE jmdict (
            id INTEGER PRIMARY KEY,
            expression TEXT NOT NULL,
            reading TEXT,
            type TEXT,
            meanings_json TEXT NOT NULL
        );
        CREATE INDEX idx_jmdict_expression ON jmdict(expression);

        CREATE TABLE kanjidic (
            id INTEGER PRIMARY KEY,
            literal TEXT NOT NULL,
            doc TEXT NOT NULL
        );
        CREATE INDEX idx_kanjidic_literal ON kanjidic(literal);
        ",
    )?;
    Ok(())
}

// ---------- JMdict ---------------------------------------------------------

/// extractMeanings(entry[5]) from streamline_jmdict_json.js, verbatim.
fn extract_meanings(content_array: &Value) -> Vec<Value> {
    let mut meanings = vec![];
    let Some(items) = content_array.as_array() else {
        return meanings;
    };
    for content_item in items {
        if content_item.get("type").and_then(Value::as_str) == Some("structured-content")
            && content_item.get("content").is_some_and(|c| !c.is_null())
        {
            let content = &content_item["content"];
            if let Some(inner) = content.as_array() {
                for item in inner {
                    let is_glossary = item
                        .get("data")
                        .and_then(|d| d.get("content"))
                        .and_then(Value::as_str)
                        == Some("glossary");
                    if is_glossary && item.get("content").is_some_and(|c| !c.is_null()) {
                        if let Some(lis) = item["content"].as_array() {
                            for li in lis {
                                if let Some(c) = li.get("content") {
                                    meanings.push(c.clone());
                                } else {
                                    meanings.push(Value::Null);
                                }
                            }
                        }
                    }
                }
            }
        } else if let Some(s) = content_item.as_str() {
            meanings.push(Value::String(s.to_string()));
        }
    }
    meanings
}

pub fn load_jmdict(tx: &Connection, zip_path: &Path) -> Result<Stats> {
    let mut stats = Stats::default();
    let file = File::open(zip_path)
        .with_context(|| format!("opening jmdict zip {}", zip_path.display()))?;
    let mut zip = zip::ZipArchive::new(file).context("reading jmdict zip")?;

    // Lexicographic filename order == legacy readdir/insertion order.
    let mut names: Vec<String> = zip
        .file_names()
        .filter_map(|n| n.ok())
        .map(|n| n.into_owned())
        .filter(|n| n.starts_with("term_bank_") && n.ends_with(".json") && !n.contains('/'))
        .collect();
    names.sort();

    let mut stmt = tx.prepare(
        "INSERT INTO jmdict (expression, reading, type, meanings_json) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for name in names {
        let mut entry = zip
            .by_name(&name)
            .with_context(|| format!("zip entry {name}"))?;
        let mut text = String::new();
        entry.read_to_string(&mut text)?;
        let data: Value =
            serde_json::from_str(&text).with_context(|| format!("parsing zip entry {name}"))?;
        for row in data.as_array().context("term bank is not an array")? {
            let cols = row.as_array().context("term bank row is not an array")?;
            let typ = cols.get(2).and_then(Value::as_str).unwrap_or_default();
            if typ == "forms" {
                stats.skipped += 1;
                continue;
            }
            let expression = cols.first().and_then(Value::as_str).unwrap_or_default();
            let reading = cols.get(1).and_then(Value::as_str).unwrap_or_default();
            let meanings = extract_meanings(cols.get(5).unwrap_or(&Value::Null));
            stmt.execute(params![
                expression,
                reading,
                typ,
                serde_json::to_string(&meanings)?,
            ])?;
            stats.inserted += 1;
        }
    }
    Ok(stats)
}

// ---------- KANJIDIC2 ------------------------------------------------------

/// Minimal XML entity unescaping (predefined entities + numeric refs).
/// quick-xml 0.42 reports entities as separate GeneralRef events; resolve
/// them explicitly.
fn resolve_entity(entity: &str) -> String {
    match entity {
        "amp" => "&".to_string(),
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "quot" => "\"".to_string(),
        "apos" => "'".to_string(),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            u32::from_str_radix(&entity[2..], 16)
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| format!("&{entity};"))
        }
        _ if entity.starts_with('#') => entity[1..]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| format!("&{entity};")),
        _ => format!("&{entity};"),
    }
}

/// JS String.prototype.trim whitespace set (the legacy kanjidic2.json
/// converter trimmed text values, including U+3000).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            '\u{0009}'..='\u{000d}'
                | '\u{0020}'
                | '\u{00a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

#[derive(Debug, Default)]
struct XmlNode {
    attrs: Vec<(String, String)>,
    children: Vec<(String, XmlNode)>,
    text: String,
    has_text: bool,
}

fn parse_xml(xml: &str) -> Result<(String, XmlNode)> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    fn parse_element(
        reader: &mut Reader<&[u8]>,
        name: &str,
        attrs: Vec<(String, String)>,
    ) -> Result<(String, XmlNode)> {
        let mut node = XmlNode {
            attrs,
            ..Default::default()
        };
        loop {
            match reader.read_event()? {
                Event::Start(e) => {
                    let child_name = e.name().as_ref().to_string();
                    let child_attrs = read_attrs(&e)?;
                    let (n, child) = parse_element(reader, &child_name, child_attrs)?;
                    debug_assert_eq!(n, child_name);
                    node.children.push((child_name, child));
                }
                Event::Empty(e) => {
                    let child_name = e.name().as_ref().to_string();
                    let child_attrs = read_attrs(&e)?;
                    node.children.push((
                        child_name,
                        XmlNode {
                            attrs: child_attrs,
                            ..Default::default()
                        },
                    ));
                }
                Event::Text(e) => {
                    let t = e.xml_content(quick_xml::XmlVersion::Implicit1_0);
                    if !t.is_empty() {
                        node.text.push_str(&t);
                        node.has_text = true;
                    }
                }
                Event::CData(e) => {
                    let t = e
                        .xml_content(quick_xml::XmlVersion::Implicit1_0)
                        .into_owned();
                    node.text.push_str(&t);
                    node.has_text = true;
                }
                Event::GeneralRef(e) => {
                    // quick-xml 0.42 emits entities as their own events
                    node.text
                        .push_str(&resolve_entity(&String::from_utf8_lossy(e.as_bytes())));
                    node.has_text = true;
                }
                Event::End(_) => return Ok((name.to_string(), node)),
                Event::Eof => anyhow::bail!("unexpected EOF inside <{name}>"),
                _ => {}
            }
        }
    }

    fn read_attrs(e: &quick_xml::events::BytesStart) -> Result<Vec<(String, String)>> {
        let mut out = vec![];
        for a in e.attributes().with_checks(false) {
            let a = a?;
            let key = a.key.as_ref().to_string();
            let val = a
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                .into_owned();
            out.push((key, val));
        }
        Ok(out)
    }

    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event()? {
            Event::Start(e) => {
                let name = e.name().as_ref().to_string();
                let attrs = read_attrs(&e)?;
                return parse_element(&mut reader, &name, attrs);
            }
            Event::Eof => anyhow::bail!("empty xml"),
            _ => {}
        }
    }
}

/// xmltodict conversion (as used to build the legacy kanjidic2.json).
fn node_to_value(node: &XmlNode) -> Value {
    let mut obj: Map<String, Value> = Map::new();
    for (k, v) in &node.attrs {
        obj.insert(format!("@{k}"), Value::String(v.clone()));
    }

    // group children by tag name, order of first appearance
    let mut order: Vec<String> = vec![];
    let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (name, child) in &node.children {
        if !groups.contains_key(name) {
            order.push(name.clone());
        }
        groups
            .entry(name.clone())
            .or_default()
            .push(node_to_value(child));
    }

    let text = js_trim(&node.text);
    let meaningful_text = !text.is_empty();

    if node.children.is_empty() {
        if obj.is_empty() {
            return if meaningful_text {
                Value::String(text.to_string())
            } else {
                Value::Null
            };
        }
        if meaningful_text {
            obj.insert("#text".to_string(), Value::String(text.to_string()));
        }
        return Value::Object(obj);
    }

    for name in order {
        let vals = groups.remove(&name).unwrap();
        if vals.len() == 1 {
            obj.insert(name, vals.into_iter().next().unwrap());
        } else {
            obj.insert(name, Value::Array(vals));
        }
    }
    if meaningful_text {
        obj.insert("#text".to_string(), Value::String(text.to_string()));
    }
    Value::Object(obj)
}

pub fn load_kanjidic(tx: &Connection, gz_path: &Path) -> Result<Stats> {
    let mut stats = Stats::default();
    let file = File::open(gz_path)
        .with_context(|| format!("opening kanjidic gz {}", gz_path.display()))?;
    let mut xml = String::new();
    flate2::read::GzDecoder::new(file)
        .read_to_string(&mut xml)
        .context("decompressing kanjidic2.xml.gz")?;

    let (root_name, root) = parse_xml(&xml)?;
    anyhow::ensure!(root_name == "kanjidic2", "unexpected root <{root_name}>");

    let mut stmt = tx.prepare("INSERT INTO kanjidic (literal, doc) VALUES (?1, ?2)")?;
    for (name, child) in &root.children {
        if name != "character" {
            continue;
        }
        let doc = node_to_value(child);
        let literal = doc
            .get("literal")
            .and_then(Value::as_str)
            .context("character without literal")?;
        stmt.execute(params![literal, serde_json::to_string(&doc)?])?;
        stats.inserted += 1;
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn xmltodict_shapes() {
        let xml = r#"<kanjidic2><header><file_version>4</file_version></header>
<character><literal>亜</literal><codepoint><cp_value cp_type="ucs">4e9c</cp_value><cp_value cp_type="jis208">1-16-01</cp_value></codepoint><misc><grade>8</grade><stroke_count>7</stroke_count></misc><reading_meaning><rmgroup><reading r_type="ja_on">ア</reading><reading r_type="ja_kun">つ.ぐ</reading><meaning>Asia</meaning><meaning m_lang="fr">Asie</meaning></rmgroup></reading_meaning></character></kanjidic2>"#;
        let (name, root) = parse_xml(xml).unwrap();
        assert_eq!(name, "kanjidic2");
        let ch = &root.children[1].1;
        let v = node_to_value(ch);
        assert_eq!(v["literal"], json!("亜"));
        // repeated cp_value -> array of objects with @attr/#text
        let cps = v["codepoint"]["cp_value"].as_array().unwrap();
        assert_eq!(cps[0], json!({"@cp_type": "ucs", "#text": "4e9c"}));
        // single child -> scalar
        assert_eq!(v["misc"]["grade"], json!("8"));
        // reading array order preserved
        let rs = v["reading_meaning"]["rmgroup"]["reading"]
            .as_array()
            .unwrap();
        assert_eq!(rs[1]["#text"], json!("つ.ぐ"));
    }

    #[test]
    fn extract_meanings_shapes() {
        // plain string content
        let v = json!(["cat", {"type": "structured-content", "content": [
            {"tag": "ul", "data": {"content": "glossary"}, "content": [
                {"tag": "li", "content": "feline"}
            ]}
        ]}]);
        assert_eq!(extract_meanings(&v), vec![json!("cat"), json!("feline")]);
        // non-glossary structured content ignored
        let v = json!([{"type": "structured-content", "content": [
            {"tag": "ul", "data": {"content": "other"}, "content": [
                {"tag": "li", "content": "nope"}
            ]}
        ]}]);
        assert!(extract_meanings(&v).is_empty());
    }
}
