#!/bin/sh
# A fake MCP stdio server. $1 picks the mode: ok (default) answers initialize and
# tools/list with two tools, hang never answers, exit dies at once with code 3,
# flood writes 3000 stderr lines and one 100 kB line first, then answers as ok.
# Every mode echoes $API_KEY to stderr, so tests can check that logs hide it.
case "$1" in
exit) echo "fatal: bad key $API_KEY" >&2; exit 3 ;;
flood) i=0; while [ $i -lt 3000 ]; do echo "noise $i" >&2; i=$((i+1)); done
  head -c 100000 /dev/zero | tr '\0' x >&2; echo >&2 ;;
hang) echo "starting with $API_KEY" >&2; sleep 60; exit 0 ;;
esac
echo "env API_KEY=$API_KEY" >&2
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
  *'"initialize"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1.0"}}}\n' "$id" ;;
  *'"tools/list"'*)
    printf '{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info"}}\n'
    printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echoes"},{"name":"add","description":"Adds two numbers"}]}}\n' "$id" ;;
  esac
done
