#!/usr/bin/env bash
# The README "Performance" table against osmium: one vs-osmium cell per row,
# both tools, Denmark, inputs cold, the median of three alternating rounds.
# Usage: scripts/readme-vs-osmium.sh [--dry-run]

mode="${1:-}"
failed=()

for row in cat-way sort apply-changes altw-sparse altw-external \
    tags-filter-highway tags-filter-restaurant inspect-tags inspect-tags-way getid \
    derive-changes; do
    extra=()
    if [[ "${row}" == apply-changes ]]; then
        extra=(--osc 4705)
    fi
    if [[ "${row}" == derive-changes ]]; then
        extra=(--to 20261210 --to-variant indexed)
    fi
    echo "=== ${row}"
    if ! brokkr bench ${mode} --rounds 3 --versus tool vs-osmium --dataset denmark --row "${row}" --tool pbfhogg,osmium "${extra[@]}"; then
        failed+=("${row}")
    fi
done

if ((${#failed[@]})); then
    echo "=== failed: ${failed[*]}"
    exit 1
fi
echo "=== all rows done"
