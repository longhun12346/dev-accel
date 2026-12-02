#!/usr/bin/env bash
set -euo pipefail

# Use the official API and gh's pagination/JSON support. Fail closed if the
# exact commit has not been analyzed, not just if the upload job failed.
repo="${1:?repository required}"
ref="${2:?ref required}"
sha="${3:?commit required}"
[[ "$sha" =~ ^[0-9a-f]{40,64}$ ]]
analysis_count=$(gh api --method GET --paginate \
  "repos/$repo/code-scanning/analyses" -f ref="$ref" \
  --jq "[.[] | select(.tool.name == \"CodeQL\" and .commit_sha == \"$sha\" and .error == \"\")] | length" \
  | awk '{total += $1} END {print total + 0}')
if [[ "$analysis_count" -eq 0 ]]; then
  echo "No completed CodeQL analysis for the requested commit; refusing to proceed." >&2
  exit 1
fi
alerts=$(gh api --method GET --paginate \
  "repos/$repo/code-scanning/alerts" -f ref="$ref" -f state=open \
  --jq '.[] | select((.rule.security_severity_level == "high" or .rule.security_severity_level == "critical") and .most_recent_instance.state == "open") | {number, rule: .rule.id}')
if [[ -n "$alerts" ]]; then
  printf '%s\n' "$alerts"
  echo "High/critical code-scanning alerts block this commit." >&2
  exit 1
fi
echo "CodeQL analysis verified; no open high/critical alerts on this ref."
