#!/usr/bin/env python3
"""Differential test: same d-api requests against ours and the live legacy service.

Usage:
  HANABIRA_BASE=http://127.0.0.1:8955 LEGACY_BASE=http://10.10.10.7:8888 \
  REFERENCE_DB=/tmp/reference.db python3 tests/contract/diff_live.py [--sample N] [--out FILE]

Inputs: (a) a deterministic sample of reference.db sentences (default 1500),
(b) a hand-written edge list, (c) words/kanji for simple-vocabulary, kanji,
radical-info, extract-kanji. Requests are strictly sequential. Legacy
responses are cached (LEGACY_CACHE, default .diff_live_cache.json next to the
--out file) so reruns do not hit the legacy service again.
Exit 1 if any mismatch (accepted-diffs.json corpus entries are NOT applied
here: every mismatch is printed for a human to judge).
"""
import argparse, json, os, pathlib, random, sqlite3, sys, time, urllib.error, urllib.parse, urllib.request
from collections import Counter

OURS = os.environ.get("HANABIRA_BASE", "http://127.0.0.1:8080").rstrip("/")
LEGACY = os.environ.get("LEGACY_BASE", "http://10.10.10.7:8888").rstrip("/")
REFDB = os.environ.get("REFERENCE_DB", "reference.db")

EDGE = [
    "and", "Hello world", "123", "１２３", "ＡＢＣ", "abc123def", "a" * 30, "a" * 60, "1" * 40,
    "ｱｲｳｴｵ", "ﾃﾞｰﾀﾍﾞｰｽ", "😀", "日本語😀テスト", "𠮷野家", "3ヶ月", "一ヶ所", "行こう", "食べよう",
    "待って", "言っ", "買っちゃった", "東京\n大阪", "一行目。\n二行目！\n三行目？", "  前後に空白  ",
    "全角　スペース", "", " ", "\n", "、", "。。。", "「こんにちは」と言った。", "カタカナ漢字混合テスト",
    "ｶﾀｶﾅ半角とひらがな", "Ｗｉｆｉがない", "２０２４年５月１２日", "午後3時半", "ＮＨＫのニュース",
    "あいうえおかきくけこ" * 3, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa日本", "コーヒー☕を飲む",
    "e-mail", "C++とRust", "100%", "#タグ", "ほげほげ", "ｗｗｗ", "ーー", "ゝゞヽヾ", "〆切",
    "吾輩は猫である。名前はまだ無い。" * 150,  # ~4800 chars
]
WORDS_EXTRA = ["zzzz", "", "ありがとう", "食べる", "学校", "寿司屋", "同じだ", "猫", "日本語", "勉強する",
               "𠮷", "ヶ", "娃", "a", "%E7%8C%AB", "々", "〇", "込"]


def call(base, method, path, body=None):
    data = json.dumps(body, ensure_ascii=False).encode() if body is not None else None
    req = urllib.request.Request(base + path, data=data, method=method,
                                 headers={"Content-Type": "application/json"} if data else {})
    status, raw = 0, b""
    for attempt in range(3):
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                status, raw = r.status, r.read()
            break
        except urllib.error.HTTPError as e:
            status, raw = e.code, e.read()
            break
        except Exception as e:  # network hiccup
            if attempt == 2:
                return (0, f"EXC {e}")
            time.sleep(2)
    try:
        return (status, json.loads(raw))
    except ValueError:
        return (status, raw.decode("utf-8", "replace")[:2000])


def requests_for(sentences, words, kanji_chars):
    for s in sentences:
        yield ("convert/all", "POST", "/d-api/v1/convert/all", {"text": s})
        yield ("parse-split/book", "POST", "/d-api/v1/parse-split", {"text": s, "mode": "book"})
        yield ("parse-split/lyrics", "POST", "/d-api/v1/parse-split", {"text": s, "mode": "lyrics"})
        yield ("parse-json", "POST", "/d-api/v1/parse-json", {"text": s})
        yield ("extract-kanji", "GET", "/d-api/v1/extract-kanji?" + urllib.parse.urlencode({"word": s}), None)
    for w in words:
        yield ("simple-vocabulary", "GET", "/d-api/v1/simple-vocabulary/" + urllib.parse.quote(w, safe=""), None)
    for k in kanji_chars:
        yield ("kanji", "GET", "/d-api/v1/kanji/" + urllib.parse.quote(k, safe=""), None)
    for i in range(0, len(kanji_chars), 7):
        chunk = kanji_chars[i:i + 7]
        yield ("radical-info", "POST", "/d-api/v1/radical-info", {"kanjiList": chunk})
        yield ("radical-info", "POST", "/d-api/v1/radical-info", {"kanjiList": "".join(chunk)})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--sample", type=int, default=1500)
    ap.add_argument("--out", default="d_api_diff_report.txt")
    a = ap.parse_args()
    out = pathlib.Path(a.out)
    cache_path = pathlib.Path(os.environ.get("LEGACY_CACHE", out.with_name(".diff_live_cache.json")))
    cache = json.loads(cache_path.read_text()) if cache_path.exists() else {}

    db = sqlite3.connect(f"file:{REFDB}?mode=ro", uri=True)
    sents = [r[0] for r in db.execute("SELECT sentence_original FROM sentences ORDER BY id")]
    rng = random.Random(20240512)
    sample = sorted(set(sents))
    rng.shuffle(sample)
    sample = sample[:a.sample] + EDGE
    vocab = [r[0] for r in db.execute("SELECT vocabulary_original FROM words ORDER BY id")]
    rng.shuffle(vocab)
    words = vocab[:250] + WORDS_EXTRA
    kj = [r[0] for r in db.execute("SELECT kanji FROM kanji ORDER BY id") if r[0]]
    kanji_chars = list(dict.fromkeys(kj[:200] + ["娃", "𠮷", "a", "々", "猫", "%E7%8C%AB"]))

    counts, mism = Counter(), Counter()
    lines = []
    n = 0
    for name, method, path, body in requests_for(sample, words, kanji_chars):
        key = f"{method} {path} {json.dumps(body, ensure_ascii=False, sort_keys=True)}"
        if key not in cache:
            cache[key] = call(LEGACY, method, path, body)
            n += 1
            if n % 200 == 0:
                cache_path.write_text(json.dumps(cache))
        want = tuple(cache[key])
        got = call(OURS, method, path, body)
        counts[name] += 1
        if list(want) != list(got):
            mism[name] += 1
            lines.append(f"MISMATCH {name} {method} {path}\n  body:   {json.dumps(body, ensure_ascii=False)[:300]}\n"
                         f"  legacy: {json.dumps(want, ensure_ascii=False)[:1500]}\n"
                         f"  ours:   {json.dumps(got, ensure_ascii=False)[:1500]}")
    cache_path.write_text(json.dumps(cache))
    summary = [f"{k}: {counts[k] - mism[k]}/{counts[k]} match" for k in sorted(counts)]
    report = "\n".join(lines + ["", "SUMMARY"] + summary + [f"total mismatches: {sum(mism.values())}"])
    out.write_text(report + "\n", errors="backslashreplace")
    print("\n".join(summary))
    print(f"total mismatches: {sum(mism.values())} (full report: {out})")
    return 1 if mism else 0


if __name__ == "__main__":
    sys.exit(main())
