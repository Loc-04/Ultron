#!/usr/bin/env python3
"""Show the *page* level coverage of a query — the signal the rank gate uses."""
import sqlite3
import sys
from collections import defaultdict

DB = sys.argv[1] if len(sys.argv) > 1 else "/build/data/ultron.db"
QUERY = sys.argv[2] if len(sys.argv) > 2 else "inflation measurement methodology"

conn = sqlite3.connect(DB)
cur = conn.cursor()

terms = [t for t in QUERY.lower().split() if len(t) > 2]
print(f"query: {QUERY}")
print(f"terms: {terms}\n")

pages = defaultdict(set)
titles = {}
for (url, body, title) in cur.execute("SELECT url, body, title FROM unit"):
    low = (title + " " + body).lower()
    hit = {t for t in terms if t in low}
    if hit:
        pages[url].update(hit)
        titles[url] = title

print("=== pages, by coverage ===")
ranked = sorted(pages.items(), key=lambda kv: -len(kv[1]))
for url, hit in ranked[:15]:
    mark = "ALL" if len(hit) == len(terms) else f"{len(hit)}/{len(terms)}"
    missing = [t for t in terms if t not in hit]
    print(f"  {mark:<7} {titles.get(url, '')[:45]:<45} missing={missing}")

print(f"\n=== {len(pages)} pages mention at least one term ===")
full = [u for u, h in ranked if len(h) == len(terms)]
print(f"=== {len(full)} pages cover every term ===")

conn.close()
