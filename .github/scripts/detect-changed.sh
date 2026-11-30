#!/usr/bin/env bash
# detect-changed.sh — classify the files changed on this branch into areas.
#
# Mirrors the "Detect changed areas" pattern (as used by e.g. nightly-labs/
# openbot): instead of always running every CI job, the changed areas tell
# downstream workflows which jobs are relevant for a given pull request.
#
# Usage:
#   .github/scripts/detect-changed.sh [base-ref]
#
# base-ref defaults to $BASE_REF, then to origin/main, so the script works
# both in GitHub Actions (actions/checkout with fetch-depth: 0 provides
# origin/<base branch>) and locally after `git fetch origin`.
#
# Output:
#   - JSON on stdout: base, merge_base, changed_files, changed_areas and
#     per-area { changed, count, files }
#   - GitHub Actions step outputs written to $GITHUB_OUTPUT when set:
#     base, merge-base, changed-areas, <area>, <area>-count,
#     <area>-files (multiline) for each of rust-src, ui-static, workflows,
#     docs, e2e-tests
#
# Areas (a file may belong to more than one area):
#   rust-src    src/**, Cargo.toml, Cargo.lock
#   ui-static   static/**, src/ui.rs
#   workflows   .github/**
#   docs        **.md, docs/**
#   e2e-tests   tests/e2e/**, .github/workflows/e2e-*

set -euo pipefail

BASE="${1:-${BASE_REF:-origin/main}}"

if ! git rev-parse --verify --quiet "${BASE}^{commit}" >/dev/null 2>&1; then
  echo "detect-changed: base ref '${BASE}' not found (run 'git fetch origin'?)" >&2
  exit 1
fi

MERGE_BASE="$(git merge-base HEAD "${BASE}")"

# Files changed on this branch relative to the merge-base with the base ref.
mapfile -t CHANGED_FILES < <(git diff --name-only "${MERGE_BASE}" HEAD)

rust_src=()
ui_static=()
workflows_area=()
docs_area=()
e2e_tests=()

for file in ${CHANGED_FILES[@]+"${CHANGED_FILES[@]}"}; do
  case "${file}" in
    src/*|Cargo.toml|Cargo.lock) rust_src+=("${file}") ;;
  esac
  case "${file}" in
    static/*|src/ui.rs) ui_static+=("${file}") ;;
  esac
  case "${file}" in
    .github/*) workflows_area+=("${file}") ;;
  esac
  case "${file}" in
    *.md|docs/*) docs_area+=("${file}") ;;
  esac
  case "${file}" in
    tests/e2e/*|.github/workflows/e2e-*) e2e_tests+=("${file}") ;;
  esac
done

changed_areas=()
if (( ${#rust_src[@]} > 0 )); then changed_areas+=(rust-src); fi
if (( ${#ui_static[@]} > 0 )); then changed_areas+=(ui-static); fi
if (( ${#workflows_area[@]} > 0 )); then changed_areas+=(workflows); fi
if (( ${#docs_area[@]} > 0 )); then changed_areas+=(docs); fi
if (( ${#e2e_tests[@]} > 0 )); then changed_areas+=(e2e-tests); fi

json_escape() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  s="${s//$'\n'/\\n}"
  s="${s//$'\r'/\\r}"
  s="${s//$'\t'/\\t}"
  printf '%s' "${s}"
}

json_string_array() {
  printf '['
  local first=1 elem
  for elem in ${@+"$@"}; do
    if (( first )); then first=0; else printf ','; fi
    printf '"%s"' "$(json_escape "${elem}")"
  done
  printf ']'
}

area_json() {
  local name="$1"
  shift
  local changed="false"
  if (( $# > 0 )); then changed="true"; fi
  printf '    "%s": {\n' "$(json_escape "${name}")"
  printf '      "changed": %s,\n' "${changed}"
  printf '      "count": %d,\n' "$#"
  printf '      "files": %s\n' "$(json_string_array "$@")"
  printf '    }'
}

printf '{\n'
printf '  "base": "%s",\n' "$(json_escape "${BASE}")"
printf '  "merge_base": "%s",\n' "$(json_escape "${MERGE_BASE}")"
printf '  "changed_files": %s,\n' "$(json_string_array ${CHANGED_FILES[@]+"${CHANGED_FILES[@]}"})"
printf '  "changed_areas": %s,\n' "$(json_string_array ${changed_areas[@]+"${changed_areas[@]}"})"
printf '  "areas": {\n'
area_json "rust-src" ${rust_src[@]+"${rust_src[@]}"}
printf ',\n'
area_json "ui-static" ${ui_static[@]+"${ui_static[@]}"}
printf ',\n'
area_json "workflows" ${workflows_area[@]+"${workflows_area[@]}"}
printf ',\n'
area_json "docs" ${docs_area[@]+"${docs_area[@]}"}
printf ',\n'
area_json "e2e-tests" ${e2e_tests[@]+"${e2e_tests[@]}"}
printf '\n  }\n'
printf '}\n'

# GitHub Actions outputs (also usable for local testing by exporting
# GITHUB_OUTPUT=/tmp/some-file).
area_bool() {
  if (( $1 > 0 )); then printf 'true'; else printf 'false'; fi
}

if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
  {
    echo "base=${BASE}"
    echo "merge-base=${MERGE_BASE}"
    echo "rust-src=$(area_bool ${#rust_src[@]})"
    echo "ui-static=$(area_bool ${#ui_static[@]})"
    echo "workflows=$(area_bool ${#workflows_area[@]})"
    echo "docs=$(area_bool ${#docs_area[@]})"
    echo "e2e-tests=$(area_bool ${#e2e_tests[@]})"
    echo "rust-src-count=${#rust_src[@]}"
    echo "ui-static-count=${#ui_static[@]}"
    echo "workflows-count=${#workflows_area[@]}"
    echo "docs-count=${#docs_area[@]}"
    echo "e2e-tests-count=${#e2e_tests[@]}"
    echo "changed-areas=$(IFS=,; printf '%s' "${changed_areas[@]+"${changed_areas[*]}"}")"
    echo "changed-files-count=${#CHANGED_FILES[@]}"
  } >> "${GITHUB_OUTPUT}"

  write_files() {
    local name="$1"
    shift
    if (( $# > 0 )); then
      printf '%s-files<<DETECT_CHANGED_EOF\n' "${name}"
      printf '%s\n' "$@"
      printf 'DETECT_CHANGED_EOF\n'
    else
      printf '%s-files=\n' "${name}"
    fi
  }

  write_files "rust-src" ${rust_src[@]+"${rust_src[@]}"} >> "${GITHUB_OUTPUT}"
  write_files "ui-static" ${ui_static[@]+"${ui_static[@]}"} >> "${GITHUB_OUTPUT}"
  write_files "workflows" ${workflows_area[@]+"${workflows_area[@]}"} >> "${GITHUB_OUTPUT}"
  write_files "docs" ${docs_area[@]+"${docs_area[@]}"} >> "${GITHUB_OUTPUT}"
  write_files "e2e-tests" ${e2e_tests[@]+"${e2e_tests[@]}"} >> "${GITHUB_OUTPUT}"
  write_files "changed-files" ${CHANGED_FILES[@]+"${CHANGED_FILES[@]}"} >> "${GITHUB_OUTPUT}"
fi
