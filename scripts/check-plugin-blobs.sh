#!/usr/bin/env bash
# Fail when an embedded plugin component is not the one its provenance
# file records, or is older than its source.
#
# Plugins such as session-control live in their own repos (checked out
# under peck-plugins/<id>/, git-ignored here) but ship as a prebuilt
# component in peck-plugins-components/<id>.wasm with its version in
# <id>.version (read by the server at compile time). A fix landed in the
# plugin repo does nothing until the component is rebuilt (its build.sh)
# and re-committed here — 0.1.45 shipped a stale session-control blob that
# auto-paused orchestrators.
#
# Always (CI and fresh clones included): <id>.provenance must exist, name
# the same version as <id>.version, and record the SHA-256 of <id>.wasm;
# any mismatch fails. Its `source_commit` names the plugin-repo commit the
# blob was built from.
#
# With a source checkout at peck-plugins/<id>/: the version in its
# manifest.json (or, when there is none, its Cargo.toml) must equal
# <id>.version (fails otherwise), and a source change since the recorded
# commit is reported as a warning (a fix without a version bump).
#
# After rebuilding: copy dist/<id>.wasm to peck-plugins-components/, bump
# <id>.version, and write <id>.provenance:
#   version=<version>
#   source_commit=<full commit SHA of peck-plugins/<id>>
#   sha256=<sha256 of the .wasm>
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
COMPONENTS="${PECKBOARD_PLUGIN_COMPONENTS_DIR:-$ROOT/peck-plugins-components}"
status=0

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- "$1" | awk '{print $1}'
  else
    shasum -a 256 -- "$1" | awk '{print $1}'
  fi
}

# Value of `key=` in a provenance file ('' when absent).
field() {
  awk -F= -v k="$2" '$1 == k {sub(/^[^=]*=/, ""); gsub(/[[:space:]]/, ""); print; exit}' "$1"
}

for vfile in "$COMPONENTS"/*.version; do
  [[ -e "$vfile" ]] || continue
  id="$(basename "$vfile" .version)"
  blob="$(tr -d '[:space:]' <"$vfile")"
  wasm="$COMPONENTS/$id.wasm"
  prov="$COMPONENTS/$id.provenance"

  if [[ ! -f "$wasm" ]]; then
    echo "MISSING $id: no $id.wasm next to $id.version"
    status=1
    continue
  fi
  if [[ ! -f "$prov" ]]; then
    echo "NO PROVENANCE $id: $id.provenance is missing (version, source_commit, sha256)"
    status=1
    continue
  fi
  p_version="$(field "$prov" version)"
  p_commit="$(field "$prov" source_commit)"
  p_sha="$(field "$prov" sha256)"
  actual_sha="$(sha256_of "$wasm")"
  if ! [[ "$p_sha" =~ ^[0-9a-f]{64}$ && "$p_commit" =~ ^[0-9a-f]{40}$ ]]; then
    echo "BAD PROVENANCE $id: $id.provenance needs sha256=<64 hex> and source_commit=<40 hex>"
    status=1
    continue
  fi
  if [[ "$actual_sha" != "$p_sha" ]]; then
    echo "SHA-256 MISMATCH $id: $id.wasm is $actual_sha but $id.provenance records $p_sha"
    echo "  the blob changed without its provenance (or the reverse): rebuild from source_commit and update both"
    status=1
    continue
  fi
  if [[ "$p_version" != "$blob" ]]; then
    echo "VERSION MISMATCH $id: $id.version is $blob but $id.provenance records $p_version"
    status=1
    continue
  fi

  dir="$ROOT/peck-plugins/$id"
  if [[ -f "$dir/manifest.json" ]]; then
    src="$(node -e 'process.stdout.write(String(JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version ?? ""))' "$dir/manifest.json")"
  elif [[ -f "$dir/Cargo.toml" ]]; then
    src="$(awk -F'"' '/^version[[:space:]]*=/ {print $2; exit}' "$dir/Cargo.toml")"
  else
    echo "ok $id $blob sha256 $actual_sha (no source checkout at peck-plugins/$id: version not compared)"
    continue
  fi
  if [[ "$blob" != "$src" ]]; then
    echo "STALE $id: peck-plugins-components/$id.version is $blob but source is $src"
    echo "  rebuild: peck-plugins/$id/build.sh, copy dist/$id.wasm to peck-plugins-components/$id.wasm, bump $id.version, update $id.provenance"
    status=1
    continue
  fi
  if git -C "$dir" rev-parse --git-dir >/dev/null 2>&1; then
    if ! git -C "$dir" cat-file -e "$p_commit^{commit}" 2>/dev/null; then
      echo "warn $id: recorded source_commit $p_commit is not in the peck-plugins/$id checkout"
    elif ! git -C "$dir" diff --quiet "$p_commit" -- src Cargo.toml Cargo.lock manifest.json build.sh package.json package-lock.json 2>/dev/null; then
      echo "warn $id: source changed since $p_commit without a version bump; rebuild if the change matters"
    fi
  fi
  echo "ok $id $blob sha256 $actual_sha"
done
exit $status
