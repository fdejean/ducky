#!/bin/sh
# Static executable: fresh executable files can race parallel forks on Linux.
# Each isolated test supplies one response per request in its own directory.
exec 3<cursor-responses.jsonl
while IFS= read -r response <&3; do
    IFS= read -r request || exit 0
    printf '%s\n' "$request" >> cursor-requests.jsonl
    printf '%s\n' "$response"
done
if IFS= read -r request; then
    printf '%s\n' "$request" >> cursor-requests.jsonl
fi
