#!/usr/bin/env bash
# Smoke test: run the real haven-gateway binary against a demo workspace
# and exercise health / scan / clean / restore policy / audit / local Qwen
# search (mock embeddings endpoint) / proxy fail-closed over HTTP.
set -euo pipefail

source /home/z/my-project/scripts/haven_env.sh

DEMO=/tmp/haven-demo
rm -rf "$DEMO" && mkdir -p "$DEMO/case"

cat > "$DEMO/case/contract.md" <<'EOF'
# Retainer letter

Client Ada Example can be reached at ada@example.invalid.
Wire the retainer to IBAN GB82 WEST 1234 5698 7654 32.
Date of birth on file: 1990-12-31. Escalation phone: +44 20 7946 0958.
EOF

cat > "$DEMO/mock_embeddings.py" <<'EOF'
# Minimal OpenAI-shaped embeddings endpoint stand-in: deterministic
# bag-of-bytes vectors, enough to exercise the local search reader.
import json, http.server

def fake_vec(text):
    v = [0.0] * 8
    for b in text.encode('utf-8'):
        v[b % 8] += 1.0
    return v

class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get('Content-Length', '0') or 0)
        body = json.loads(self.rfile.read(n) or b'{}')
        texts = body.get('input', [])
        rows = [{"index": i, "embedding": fake_vec(t)} for i, t in enumerate(texts)]
        out = json.dumps({"data": rows}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    def log_message(self, *a):
        pass

http.server.HTTPServer(('127.0.0.1', 19238), H).serve_forever()
EOF

cat > "$DEMO/haven.toml" <<'EOF'
[server]
bind = "127.0.0.1"
rest_port = 18090
proxy_port = 18787
token = "demo-token"

[workspace]
root = "/tmp/haven-demo/case"

[policy]
agent_restore = "deny"
ui_restore = "full"

[search]
backend = "local"
embeddings_url = "http://127.0.0.1:19238"
EOF

cargo build -p haven-gateway 2>&1 | tail -1

python3 "$DEMO/mock_embeddings.py" >/dev/null 2>&1 &
MOCK=$!
export HAVEN_PASSPHRASE="demo-passphrase"
/tmp/haven-target/debug/haven-gateway "$DEMO/haven.toml" &
SRV=$!
trap 'kill $SRV $MOCK 2>/dev/null || true' EXIT
sleep 1.5

AUTH="authorization: Bearer demo-token"
CT="content-type: application/json"

echo "== 1. health (no auth) =="
curl -s http://127.0.0.1:18090/v1/health
echo

echo "== 2. documents without token = 401 =="
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:18090/v1/documents

echo "== 3. scan =="
curl -s -X POST -H "$AUTH" -H "$CT" -d '{}' http://127.0.0.1:18090/v1/scan
echo

DOC_ID=$(python3 -c "
import json,urllib.request
req = urllib.request.Request('http://127.0.0.1:18090/v1/documents', headers={'authorization':'Bearer demo-token'})
docs = json.load(urllib.request.urlopen(req))['documents']
print(docs[0]['doc_id'])")

echo "== 4. clean view for doc $DOC_ID =="
curl -s -H "$AUTH" "http://127.0.0.1:18090/v1/documents/$DOC_ID/clean" | python3 -m json.tool

echo "== 5. restore as agent (policy deny) =="
curl -s -X POST -H "$AUTH" -H "$CT" -H "x-haven-surface: agent" \
  -d "{\"doc_id\":\"$DOC_ID\",\"placeholders\":[\"<Email_0>\"]}" \
  http://127.0.0.1:18090/v1/restore
echo

echo "== 6. restore as UI (allowed) =="
curl -s -X POST -H "$AUTH" -H "$CT" -H "x-haven-surface: ui" \
  -d "{\"doc_id\":\"$DOC_ID\",\"placeholders\":[\"<Email_0>\"]}" \
  http://127.0.0.1:18090/v1/restore
echo

echo "== 7. audit tail =="
curl -s -H "$AUTH" "http://127.0.0.1:18090/v1/audit?limit=10" | python3 -c "
import json,sys
for r in json.load(sys.stdin)['records']:
    print(r['seq'], r['actor'], r['action'], r.get('doc','-'))"

echo "== 8. proxy without upstream configured =="
curl -s -X POST -H "$CT" -d '{"messages":[{"content":"mail ada@example.invalid"}]}' \
  http://127.0.0.1:18787/v1/chat/completions
echo

echo "== 9. encrypted manifest on disk =="
ls "$DEMO/case/.haven/manifests/default/" && head -c 8 "$DEMO/case/.haven/manifests/default/"*.manifest | od -c | head -2

echo "== 10. clean markdown on disk =="
cat "$DEMO/case/.haven/clean/$DOC_ID.md"

echo "== 11. search via local Qwen index (clean corpus only) =="
sleep 1.5   # let the worker embed the clean text and persist the index
curl -s -X POST -H "$AUTH" -H "$CT" -d '{"query":"retainer","k":5}' \
  http://127.0.0.1:18090/v1/search | python3 -m json.tool
ls "$DEMO/case/.haven/index/"
