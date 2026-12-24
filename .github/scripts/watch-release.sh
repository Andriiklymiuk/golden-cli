#!/usr/bin/env bash
# A hosted mac build machine often never picks up a queued job, which is then cancelled after 15 minutes; a fresh request usually gets one in seconds.
set -euo pipefail

next_step() {
  jq -r --argjson cancelled_by_watcher "$1" '
    [.jobs[].conclusion] as $ends
    | [.jobs[].status] as $states
    | if .status == "completed" then
        if .conclusion == "success" then "finished"
        elif ($ends | (index("failure") or index("timed_out"))) then "failed"
        elif .conclusion == "cancelled" and ($cancelled_by_watcher | not) then "stopped"
        elif ($ends | index("cancelled")) then "rerun"
        else "failed" end
      elif ($states | index("in_progress")) then "wait"
      elif ($states | index("queued")) then "stuck"
      else "wait" end'
}

watch_release() {
  local run_id=$1
  local stuck_limit_seconds=${STUCK_LIMIT_SECONDS:-90}
  local max_requests=${MAX_REQUESTS:-12}
  local deadline=$(($(date +%s) + ${WATCH_LIMIT_SECONDS:-4500}))
  local requests=0 stuck_since=0 cancelled_by_watcher=false step now

  while [ "$(date +%s)" -lt "$deadline" ]; do
    step=$(gh run view "$run_id" --json status,conclusion,jobs | next_step "$cancelled_by_watcher")
    now=$(date +%s)
    case "$step" in
      finished)
        echo "Release run $run_id finished."
        return 0
        ;;
      failed)
        echo "::error title=Release failed::Run $run_id has a job that failed. Read its log."
        return 1
        ;;
      stopped)
        echo "::notice title=Release cancelled::Run $run_id was cancelled by a person. Left as it is."
        return 0
        ;;
      rerun)
        if [ "$requests" -ge "$max_requests" ]; then
          echo "::error title=No build machine::Run $run_id got no build machine after $requests new requests."
          return 1
        fi
        requests=$((requests + 1))
        echo "No build machine took a job. New request $requests of $max_requests."
        gh run rerun "$run_id" --failed || echo "The rerun was refused; trying again on the next check."
        cancelled_by_watcher=false
        stuck_since=0
        ;;
      stuck)
        if [ "$stuck_since" -eq 0 ]; then
          stuck_since=$now
        elif [ $((now - stuck_since)) -ge "$stuck_limit_seconds" ]; then
          echo "A job waited $((now - stuck_since)) s for a build machine. Cancelling to ask again."
          gh run cancel "$run_id" || echo "The cancel was refused; trying again on the next check."
          cancelled_by_watcher=true
          stuck_since=0
        fi
        ;;
      *)
        stuck_since=0
        ;;
    esac
    sleep "${CHECK_EVERY_SECONDS:-15}"
  done

  echo "::error title=Release not finished::Run $run_id did not finish while it was watched."
  return 1
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  watch_release "$@"
fi
