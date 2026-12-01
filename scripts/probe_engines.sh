#!/usr/bin/env bash
# Check which search backends still answer from this host.
set -u
Q=${1:-terraform+drift+detection}
UA='Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 Ultron/0.1 (personal assistant)'

echo "=== wikipedia api ==="
curl -s -A "$UA" "https://en.wikipedia.org/w/api.php?action=query&format=json&list=search&srsearch=$Q&srlimit=5" \
  | python3 -c "import sys,json; d=json.load(sys.stdin); print([x['title'] for x in d.get('query',{}).get('search',[])])" 2>&1 | head -3

echo "=== mojeek ==="
curl -s -A "$UA" "https://www.mojeek.com/search?q=$Q" -o /build/mojeek.html
echo "bytes: $(wc -c < /build/mojeek.html)"
grep -o 'class="title"><a href="[^"]*"' /build/mojeek.html | head -5 | sed 's/.*href="//;s/"//'

echo "=== duckduckgo html ==="
curl -s -A "$UA" "https://html.duckduckgo.com/html/?q=$Q" -o /build/ddg.html
echo "bytes: $(wc -c < /build/ddg.html)  result__a: $(grep -c 'result__a' /build/ddg.html || true)"

echo "=== duckduckgo lite ==="
curl -s -A "$UA" -d "q=$Q" "https://lite.duckduckgo.com/lite/" -o /build/ddglite.html
echo "bytes: $(wc -c < /build/ddglite.html)"
grep -o 'class="result-link"[^>]*>[^<]*' /build/ddglite.html | sed 's/.*>//' | head -5

echo "=== startpage ==="
curl -s -A "$UA" "https://www.startpage.com/sp/search?query=$Q" -o /build/sp.html
echo "bytes: $(wc -c < /build/sp.html)"
grep -o 'class="w-gl__result-title[^>]*>[^<]*' /build/sp.html | sed 's/.*>//' | head -5

echo "=== searx (public instance) ==="
curl -s -A "$UA" "https://searx.be/search?q=$Q&format=json" -o /build/searx.json
echo "bytes: $(wc -c < /build/searx.json)"
head -c 200 /build/searx.json; echo
