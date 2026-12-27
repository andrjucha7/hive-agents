#!/bin/sh
# Plays a captured claude stream-json run ($FAKE_STREAM). It records its argv to
# $FAKE_REC.args and every stdin line to $FAKE_REC. After a control_request it reads
# the answer before the next "user" or "result" line, as claude does, and after the
# stream ends it waits for stdin to close, then records EOF. A line {"type":"exit"}
# ends it at once, as a CLI that dies while it waits for an answer. A
# control_cancel_request gives up the last ask: no answer is read for it.
rec=$FAKE_REC
printf '%s\n' "$@" > "$rec.args"
IFS= read -r first
printf '%s\n' "$first" > "$rec"
pending=0
answer() {
  while [ "$pending" -gt 0 ]; do
    IFS= read -r ans || break
    printf '%s\n' "$ans" >> "$rec"
    pending=$((pending - 1))
  done
}
while IFS= read -r line <&3; do
  case "$line" in
    '{"type":"exit"'*) exit 0 ;;
    '{"type":"user"'*|'{"type":"result"'*) answer ;;
  esac
  printf '%s\n' "$line"
  case "$line" in
    '{"type":"control_request"'*) pending=$((pending + 1)) ;;
    '{"type":"control_cancel_request"'*) pending=$((pending - 1)) ;;
  esac
done 3< "$FAKE_STREAM"
answer
cat > /dev/null
echo EOF >> "$rec"
