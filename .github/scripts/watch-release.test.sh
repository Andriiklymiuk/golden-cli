#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "$0")/watch-release.sh"

failures=0

expect() {
  local name=$1 wanted=$2 cancelled_by_watcher=$3 snapshot=$4 got
  got=$(printf '%s' "$snapshot" | next_step "$cancelled_by_watcher")
  if [ "$got" = "$wanted" ]; then
    echo "ok   $name"
  else
    echo "FAIL $name: wanted $wanted, got $got"
    failures=$((failures + 1))
  fi
}

expect "a finished release ends the watch" finished false \
  '{"status":"completed","conclusion":"success","jobs":[{"status":"completed","conclusion":"success"}]}'

expect "a job cancelled in the queue is asked for again" rerun false \
  '{"status":"completed","conclusion":"failure","jobs":[{"status":"completed","conclusion":"success"},{"status":"completed","conclusion":"cancelled"},{"status":"completed","conclusion":"skipped"}]}'

expect "a job that failed is left red" failed false \
  '{"status":"completed","conclusion":"failure","jobs":[{"status":"completed","conclusion":"failure"},{"status":"completed","conclusion":"cancelled"}]}'

expect "a job that timed out is left red" failed false \
  '{"status":"completed","conclusion":"failure","jobs":[{"status":"completed","conclusion":"timed_out"}]}'

expect "a run that a person cancelled stays cancelled" stopped false \
  '{"status":"completed","conclusion":"cancelled","jobs":[{"status":"completed","conclusion":"cancelled"}]}'

expect "a run the watcher cancelled is asked for again" rerun true \
  '{"status":"completed","conclusion":"cancelled","jobs":[{"status":"completed","conclusion":"success"},{"status":"completed","conclusion":"cancelled"}]}'

expect "a queued job with nothing building is stuck" stuck false \
  '{"status":"queued","conclusion":"","jobs":[{"status":"completed","conclusion":"success"},{"status":"queued","conclusion":""}]}'

expect "a queued job next to a building job waits" wait false \
  '{"status":"in_progress","conclusion":"","jobs":[{"status":"in_progress","conclusion":""},{"status":"queued","conclusion":""}]}'

expect "a building job waits" wait false \
  '{"status":"in_progress","conclusion":"","jobs":[{"status":"in_progress","conclusion":""}]}'

[ "$failures" -eq 0 ]
