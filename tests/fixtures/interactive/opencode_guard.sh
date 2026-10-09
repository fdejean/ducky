#!/bin/sh
# Consume one request per offline response, then record any unexpected request.
# Keep this executable checked in: launching freshly written executables can
# race another test's fork on Linux and fail with ETXTBSY.
exec 3<guard-responses.jsonl
while IFS= read -r response <&3; do
    IFS= read -r request || exit 0
    printf '%s\n' "$response"
done
if IFS= read -r request; then
    touch request-after-responses
fi
