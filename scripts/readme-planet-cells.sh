#!/usr/bin/env bash
# The README "Planet scale" table, one stored cell per row, in the order the
# 53360af4 table was measured so each cell keeps its predecessor workload.
# Usage: scripts/readme-planet-cells.sh [--dry-run]
# Each cell runs on its own; a failed cell is reported and the rest go on.

mode="${1:-}"
failed=()

cell() {
    local name="$1"
    shift
    echo "=== ${name}"
    if ! brokkr bench ${mode} --iterations 1 "$@"; then
        failed+=("${name}")
    fi
}

P=(--dataset planet)

cell "inspect (cold header walk)"   file-info "${P[@]}" --cache cold
cell "getid"                        id-select "${P[@]}"
cell "check --refs"                 ref-integrity "${P[@]}"
cell "check --ids"                  id-order "${P[@]}"
cell "check --ids --full"           id-order "${P[@]}" --full yes
cell "inspect --extended"           file-info "${P[@]}" --mode extended
cell "inspect --nodes"              file-info "${P[@]}" --mode nodes
cell "inspect tags"                 file-info "${P[@]}" --mode tags
cell "getparents"                   parent-select "${P[@]}"
cell "getid --invert"               id-select "${P[@]}" --invert yes
cell "merge-changes 1-OSC"          merge-diffs "${P[@]}" --osc 4913
cell "merge-changes 7-OSC"          merge-diffs "${P[@]}" --osc 4914..4920
cell "tags-filter -R"               tag-select "${P[@]}" --omit-referenced yes --filter highway=primary
cell "tags-filter"                  tag-select "${P[@]}"
cell "extract --simple"             region-extract "${P[@]}" --strategy simple --bbox=-25,34,45,72
cell "extract --complete"           region-extract "${P[@]}" --strategy complete --bbox=-25,34,45,72
cell "extract --smart"              region-extract "${P[@]}" --strategy smart --bbox=-25,34,45,72
cell "multi-extract --simple"       region-extract "${P[@]}" --mode multi --regions 5 --strategy simple --bbox=-10,35,32,72
cell "multi-extract --smart"        region-extract "${P[@]}" --mode multi --regions 5 --strategy smart --bbox=-10,35,32,72
cell "build-geocode-index"          geocode-build "${P[@]}"
cell "diff text"                    diff-pair "${P[@]}" --from base --to 20260411 --jobs 16
cell "diff osc"                     diff-pair "${P[@]}" --from base --to 20260411 --jobs 16 --format osc --output-name diff.osc.gz
cell "cat"                          copy-pbf "${P[@]}"
cell "cat --type way"               copy-pbf "${P[@]}" --type way
cell "sort"                         sort-pbf "${P[@]}"
cell "cat --clean version"          copy-pbf "${P[@]}" --clean yes
cell "time-filter"                  time-snapshot "${P[@]}"
cell "renumber"                     id-remap "${P[@]}"
cell "tags-filter -i"               tag-select "${P[@]}" --invert-match yes
cell "cat --dedupe"                 copy-pbf "${P[@]}" --dedupe yes
cell "apply-changes"                apply-diff "${P[@]}" --osc 4913 --compression zstd:1
cell "apply-changes -l"             apply-diff "${P[@]}" --osc 4913 --variant altw-keep-untagged --locations-on-ways yes
cell "add-locations-to-ways ext 1"  embed-locations "${P[@]}" --index-type external --fstrim yes
cell "add-locations-to-ways ext 2"  embed-locations "${P[@]}" --index-type external --fstrim yes

if ((${#failed[@]})); then
    echo "=== failed: ${failed[*]}"
    exit 1
fi
echo "=== all cells done"
