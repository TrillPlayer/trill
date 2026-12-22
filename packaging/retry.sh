#!/bin/bash
# Run a network command up to four times, so one blip doesn't fail a release.
#   packaging/retry.sh docker push ...
for wait in 5 15 45 0; do
    "$@" && exit
    code=$?
    (( wait )) || break
    echo "Failed ($code). Trying again in $wait seconds." >&2
    sleep "$wait"
done
exit "$code"
