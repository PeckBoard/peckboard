#!/usr/bin/env bash
# Fail when an embedded plugin component is older than its source.
#
# Plugins such as session-control live in their own repos (checked out
# under peck-plugins/<id>/, git-ignored here) but ship as a prebuilt
# component in peck-plugins-components/<id>.wasm with its version in
# <id>.version. A fix landed in the plugin repo does nothing until the
# component is rebuilt (its build.sh) and re-committed here — 0.1.45 shipped
# a stale session-control blob that auto-paused orchestrators. This compares
# each <id>.version with the version in the plugin's manifest.json (or, when
# there is none, its Cargo.toml) when that checkout is present.
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
status=0
for vfile in "$ROOT"/peck-plugins-components/*.version; do
  [[ -e "$vfile" ]] || continue
  id="$(basename "$vfile" .version)"
  dir="$ROOT/peck-plugins/$id"
  if [[ -f "$dir/manifest.json" ]]; then
    src="$(node -e 'process.stdout.write(String(JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version ?? ""))' "$dir/manifest.json")"
  elif [[ -f "$dir/Cargo.toml" ]]; then
    src="$(awk -F'"' '/^version[[:space:]]*=/ {print $2; exit}' "$dir/Cargo.toml")"
  else
    echo "skip $id: no source checkout at peck-plugins/$id"
    continue
  fi
  blob="$(tr -d '[:space:]' <"$vfile")"
  if [[ "$blob" != "$src" ]]; then
    echo "STALE $id: peck-plugins-components/$id.version is $blob but source is $src"
    echo "  rebuild: peck-plugins/$id/build.sh, copy dist/$id.wasm to peck-plugins-components/$id.wasm, bump $id.version"
    status=1
  else
    echo "ok $id $blob"
  fi
done
exit $status
