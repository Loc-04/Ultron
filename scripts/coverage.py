#!/usr/bin/env python3
"""Show how many query terms each corpus chunk actually contains.

The reverse search joins query terms with OR, so a chunk that mentions one
term is a candidate. This script shows the coverage distribution, which is
what the ranking gate depends on.
"""
import sqlite3
import sys
from collections import Counter

DB = sys.argv[1] if len(sys.argv) > 1 else "/build/data/ultron.db"
QUERY = sys.argv[2] if len(sys.argv) > 2 else "inflation measurement methodology"

conn = sqlite3.connect(DB)
cur = conn.cursor()

terms = [t for t in QUERY.lower().split() if len(t) > 2]
print(f"query: {QUERY}")
print(f"terms: {terms}\n")

print("=== chunk coverage histogram ===")
hist = Counter()
for (body, title) in cur.execute("SELECT body, title FROM unit"):
    low = (title + " " + body).lower()
    n = sum(1 for t in terms if t in low)
    hist[n] += 1
for n in sorted(hist):
    print(f"  {n} term(s): {hist[n]:>5} chunks")

print("\n=== chunks covering the most terms ===")
rows = []
for (body, title, url) in cur.execute("SELECT body, title, url FROM unit"):
    low = (title + " " + body).lower()
    n = sum(1 for t in terms if t in low)
    if n >= max(1, len(terms) - 1):
        rows.append((n, len(body), title[:50], url[:60]))
rows.sort(reverse=True)
for r in rows[:10]:
    print(f"  {r[0]} terms  len={r[1]:<6} {r[2]}")

print("\n=== does any chunk contain ALL terms? ===")
allmatch = [r for r in rows if r[0] == len(terms)]
print(f"  {len(allmatch)} chunks cover every term")
for r in allmatch[:5]:
    print(f"    {r[2]}  ({r[3]})")

print("\n=== chunk body length distribution ===")
lens = [r[0] for r in cur.execute("SELECT LENGTH(body) FROM unit")]
lens.sort()
if lens:
    print(f"  min={lens[0]}  p50={lens[len(lens)//2]}  p90={lens[int(len(lens)*0.9)]}  max={lens[-1]}")

conn.close()
