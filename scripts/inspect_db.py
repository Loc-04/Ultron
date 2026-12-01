#!/usr/bin/env python3
"""Summarise the corpus: hosts, provenance, and suspicious entries.

The corpus is built from scraped web pages, so it is worth checking that the
relevance gate kept the junk out. This script is read-only.
"""
import sqlite3
import sys
from collections import Counter

DB = sys.argv[1] if len(sys.argv) > 1 else "/build/data4/ultron.db"
conn = sqlite3.connect(DB)
cur = conn.cursor()

print("=== totals ===")
for table in ("unit", "unit_query", "event"):
    try:
        n = cur.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
        print(f"{table:<12} {n}")
    except sqlite3.Error as e:
        print(f"{table:<12} — {e}")

print("\n=== units by kind ===")
for row in cur.execute(
    "SELECT kind, COUNT(*) FROM unit GROUP BY kind ORDER BY 2 DESC"
):
    print(f"  {row[0]:<12} {row[1]}")

print("\n=== top hosts ===")
hosts = Counter()
for (url,) in cur.execute("SELECT url FROM unit"):
    host = url.split("/")[2] if "//" in url else url[:40]
    hosts[host] += 1
for host, n in hosts.most_common(20):
    print(f"  {n:>4}  {host}")

print("\n=== distinct hosts ===")
print(f"  {len(hosts)}")

print("\n=== provenance (found-by queries) ===")
for row in cur.execute(
    "SELECT q.text, COUNT(*) FROM unit_query uq "
    "JOIN query_log q ON q.id = uq.query_id "
    "GROUP BY q.text ORDER BY 2 DESC LIMIT 12"
):
    print(f"  {row[1]:>4}  {row[0][:70]}")

print("\n=== longest units (possible page dumps) ===")
for row in cur.execute(
    "SELECT title, LENGTH(body) FROM unit ORDER BY LENGTH(body) DESC LIMIT 5"
):
    print(f"  {row[1]:>7}  {row[0][:60]}")

conn.close()
