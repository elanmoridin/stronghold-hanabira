#!/usr/bin/env python3
"""Replay every golden fixture against a running Hanabira and report drift.

Usage: HANABIRA_BASE=http://host:port python3 tests/contract/verify.py [-v]
Exit 0 = all fixtures match (status + body, Mongo _id/__v stripped).
Known, human-approved differences are listed in accepted-diffs.json; they
are reported as "accepted" and do not fail the run.
"""
import json
import re, os, pathlib, sys, urllib.error, urllib.request

HERE = pathlib.Path(__file__).parent
BASE = os.environ.get("HANABIRA_BASE", "http://localhost:8888").rstrip("/")
VERBOSE = "-v" in sys.argv

def strip_ids(o):
    if isinstance(o, dict):
        return {k: strip_ids(v) for k, v in o.items() if k not in ("_id", "__v")}
    if isinstance(o, list):
        return [strip_ids(v) for v in o]
    return o

def call(method, path, body):
    data = json.dumps(body, ensure_ascii=False).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method,
                                 headers={"Content-Type": "application/json"} if data else {})
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            status, raw = r.status, r.read()
    except urllib.error.HTTPError as e:
        status, raw = e.code, e.read()
    try:
        return status, strip_ids(json.loads(raw))
    except Exception:
        return status, raw.decode("utf-8", "replace")[:2000]

ACCEPTED = {"corpus": {}, "fixtures": {}}
# HANABIRA_CONTRACT_TARGET=legacy: checking the upstream images themselves
# (ci.yml "contract" job). The recordings ARE their output, so corrections and
# the self-reading invariant (which legacy violates, e.g. #375) don't apply.
LEGACY = os.environ.get("HANABIRA_CONTRACT_TARGET") == "legacy"
CORRECTIONS = {}
if not LEGACY and (HERE / "corpus-corrections.json").exists():
    CORRECTIONS = json.loads((HERE / "corpus-corrections.json").read_text())
# Invariant: a furigana ruby whose reading is its own kanji base (<rt>試</rt>)
# means "no reading found" leaked through. Never acceptable.
SELF_RUBY = re.compile(r"<ruby>([^<]+)<rp>\(</rp><rt>\1</rt>")
if (HERE / "accepted-diffs.json").exists():
    ACCEPTED.update(json.loads((HERE / "accepted-diffs.json").read_text()))

fail = 0
run = 0
accepted = 0
ONLY = None
if "-k" in sys.argv:
    ONLY = sys.argv[sys.argv.index("-k") + 1]
fixtures = sorted((HERE / "fixtures").glob("*.json"))
for f in fixtures:
    if ONLY and not f.name.startswith(ONLY):
        continue
    run += 1
    rec = json.loads(f.read_text())
    rq, rs = rec["request"], rec["response"]
    status, body = call(rq["method"], rq["path"], rq["body"])
    ok = status == rs["status"] and body == rs["body"]
    if not ok and rec["name"] in ACCEPTED["fixtures"]:
        accepted += 1
        print(f"ACCEPTED {rec['name']}: {ACCEPTED['fixtures'][rec['name']]}")
    elif not ok:
        fail += 1
        print(f"FAIL {rec['name']}: status {status} (want {rs['status']})"
              + ("" if body == rs["body"] else ", body differs"))
    elif VERBOSE:
        print(f"ok   {rec['name']}")

corpus = HERE / "furigana-corpus.jsonl"
cfail = ctotal = caccepted = 0
if corpus.exists() and (ONLY is None or "d_" in ONLY):
    for line in corpus.read_text().splitlines():
        rec = json.loads(line)
        ctotal += 1
        _, ca = call("POST", "/d-api/v1/convert/all", {"text": rec["text"]})
        _, ps = call("POST", "/d-api/v1/parse-split", {"text": rec["text"], "mode": "book"})
        want_ca = CORRECTIONS.get(str(rec["id"]), {}).get("convert_all", rec["convert_all"])
        if not LEGACY and isinstance(ca, dict) and SELF_RUBY.search(ca.get("furigana", "")):
            cfail += 1
            print(f"FAIL corpus #{rec['id']} unread kanji in furigana: {rec['text']}")
            continue
        if ca != want_ca or ps != rec["parse_split_book"]:
            reason = ACCEPTED["corpus"].get(str(rec["id"]))
            if reason:
                caccepted += 1
                print(f"ACCEPTED corpus #{rec['id']}: {reason}")
                continue
            cfail += 1
            if cfail <= 10:
                print(f"FAIL corpus #{rec['id']} {rec['text']}")

print(f"fixtures: {run - fail - accepted}/{run} match"
      + (f" + {accepted} accepted" if accepted else "")
      + f"; corpus: {ctotal - cfail - caccepted}/{ctotal} match"
      + (f" + {caccepted} accepted" if caccepted else ""))
sys.exit(1 if (fail or cfail) else 0)
