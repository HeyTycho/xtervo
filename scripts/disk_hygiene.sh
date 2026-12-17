#!/usr/bin/env bash
# Disk hygiene workflow for the xtervo repo.
# Usage:
#   scripts/disk_hygiene.sh status [--check]
#   scripts/disk_hygiene.sh begin <experiment-name>
#   scripts/disk_hygiene.sh finish [<experiment-name>] [--keep]
#   scripts/disk_hygiene.sh gc [--days N] [--all] [--release] [--worktrees]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
LOGS="$ROOT/.logs"
KEEP="$LOGS/keep"
ACTIVE_FILE="$LOGS/.active-experiment"
DIST="$ROOT/dist"
DIST_PREVIEW="$ROOT/dist-preview"

# Budgets (MB) for ignored/generated data. .cargo (offline vendor/cache) and
# .perf (test runtime tools) are intentionally excluded.
LOGS_CAP_MB=200
TMP_CAP_MB=512
DIST_CAP_MB=512
DIST_PREVIEW_CAP_MB=64
TARGET_DEBUG_CAP_MB=1024
TARGET_RELEASE_WARN_MB=20480
FREE_DISK_MIN_GB=50

usage() { sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; }

size_mb() {
    local p="$1"
    if [[ -e "$p" ]]; then
        local kb
        kb="$(du -sk -- "$p" 2>/dev/null | awk '{print $1}')"
        echo $(( kb / 1024 ))
    else
        echo 0
    fi
}

human_size() {
    local p="$1"
    if [[ -e "$p" ]]; then du -sh -- "$p" 2>/dev/null | awk '{print $1}'; else echo "-"; fi
}

free_gb() {
    df -Pk "$ROOT" | awk 'NR==2 { print int($4 / 1024 / 1024) }'
}

active_name() {
    [[ -f "$ACTIVE_FILE" ]] && cat "$ACTIVE_FILE" || true
}

safe_rm() {
    local p="$1"
    [[ -z "$p" || "$p" == "/" || "$p" == "$ROOT" ]] && return 0
    case "$p" in
        "$ROOT"/*) rm -rf -- "$p" 2>/dev/null || warn "cannot remove $p (permissions?)" ;;
        *) echo "refuse to remove outside repo: $p" >&2 ;;
    esac
}

warn() { echo "WARN: $*" >&2; }

print_status() {
    local check=0
    [[ "${1:-}" == "--check" ]] && check=1
    local fail=0
    local logs_mb tmp_mb dist_mb prev_mb dbg_mb rel_mb free
    logs_mb=$(size_mb "$LOGS")
    tmp_mb=$(size_mb "$ROOT/.tmp")
    dist_mb=$(size_mb "$DIST")
    prev_mb=$(size_mb "$DIST_PREVIEW")
    dbg_mb=$(size_mb "$ROOT/target/debug")
    rel_mb=$(size_mb "$ROOT/target/release")
    free=$(free_gb)

    echo "Workspace: $ROOT"
    printf '  .logs=%s (%sMB)  .tmp=%s (%sMB)  dist=%s (%sMB)  dist-preview=%s (%sMB)\n' \
        "$(human_size "$LOGS")" "$logs_mb" "$(human_size "$ROOT/.tmp")" "$tmp_mb" \
        "$(human_size "$DIST")" "$dist_mb" "$(human_size "$DIST_PREVIEW")" "$prev_mb"
    printf '  target/debug=%s (%sMB)  target/release=%s (%sMB)  free-disk=%sGB\n' \
        "$(human_size "$ROOT/target/debug")" "$dbg_mb" "$(human_size "$ROOT/target/release")" "$rel_mb" "$free"
    echo "  excluded offline/tool caches: .cargo=$(human_size "$ROOT/.cargo") .perf=$(human_size "$ROOT/.perf")"
    local active; active=$(active_name)
    [[ -n "$active" ]] && echo "  active experiment: $active (.logs/exp-$active)"

    check_cap() {
        local name="$1" val="$2" cap="$3" strict="$4"
        if [[ "$val" -gt "$cap" ]]; then
            local msg="$name is ${val}MB (budget ${cap}MB)"
            if [[ "$strict" == "fail" ]]; then
                echo "BUDGET FAIL: $msg" >&2
                fail=1
            else
                echo "WARN: $msg" >&2
            fi
        fi
    }
    check_cap ".logs" "$logs_mb" "$LOGS_CAP_MB" fail
    check_cap ".tmp" "$tmp_mb" "$TMP_CAP_MB" fail
    check_cap "dist" "$dist_mb" "$DIST_CAP_MB" fail
    check_cap "dist-preview" "$prev_mb" "$DIST_PREVIEW_CAP_MB" fail
    check_cap "target/debug" "$dbg_mb" "$TARGET_DEBUG_CAP_MB" fail
    check_cap "target/release" "$rel_mb" "$TARGET_RELEASE_WARN_MB" warn
    if [[ "$free" -lt "$FREE_DISK_MIN_GB" ]]; then
        echo "BUDGET FAIL: free disk ${free}GB < ${FREE_DISK_MIN_GB}GB" >&2
        fail=1
    fi
    if [[ "$check" -eq 1 && "$fail" -ne 0 ]]; then
        return 1
    fi
    return 0
}

cleanup_common() {
    # Cargo debug artifacts and local e2e output are always ephemeral.
    safe_rm "$ROOT/target/debug"
    safe_rm "$ROOT/target/gpu-native-e2e"
    # Scratch captures/profiles created by experiments.
    find "$LOGS" -maxdepth 1 -type f \( -name '*.xwd' -o -name '*.png' \) -delete 2>/dev/null || true
    find "$LOGS" -maxdepth 1 -type d \( -name '*-profile' -o -name '*profile*' -o -name 'tmp' \) -exec rm -rf -- {} + 2>/dev/null || true
    find "$ROOT/.tmp" -maxdepth 1 -type d -name 'chrome-*' -exec rm -rf -- {} + 2>/dev/null || true
}

cmd_begin() {
    local name="${1:-}"
    [[ -z "$name" ]] && { echo "usage: $0 begin <name>" >&2; return 2; }
    [[ "$name" =~ ^[A-Za-z0-9._-]+$ && "$name" != "." && "$name" != ".." ]] || { echo "invalid experiment name: $name" >&2; return 2; }
    mkdir -p "$LOGS" "$KEEP"
    # Delete previous experiment scratch (keep .logs/keep durable small notes).
    find "$LOGS" -mindepth 1 -maxdepth 1 ! -name keep ! -name ".active-experiment" -exec rm -rf -- {} + 2>/dev/null || true
    cleanup_common
    rm -f "$ACTIVE_FILE"
    mkdir -p "$LOGS/exp-$name"
    printf '%s\n' "$name" > "$ACTIVE_FILE"
    echo "Experiment '$name' started: $LOGS/exp-$name"
    print_status || true
}

cmd_finish() {
    local name="${1:-}" keep=0
    if [[ "${2:-}" == "--keep" || "$name" == "--keep" ]]; then
        if [[ "$name" == "--keep" ]]; then name=""; fi
        if [[ "${2:-}" == "--keep" ]]; then keep=1; fi
    fi
    if [[ -z "$name" ]]; then name="$(active_name)"; fi
    if [[ -n "$name" ]]; then
        [[ "$name" =~ ^[A-Za-z0-9._-]+$ ]] || { echo "invalid experiment name: $name" >&2; return 2; }
        if [[ "$keep" -eq 1 ]]; then
            echo "Keeping $LOGS/exp-$name (--keep); remove it after comparison."
        else
            safe_rm "$LOGS/exp-$name"
        fi
        if [[ "$(active_name)" == "$name" ]]; then rm -f "$ACTIVE_FILE"; fi
    fi
    cleanup_common
    echo "Experiment '${name:-<none>}' finished; debug/scratch cleaned."
    print_status || true
}

cmd_gc() {
    local days=3 all=0 release=0 worktrees=0
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --days) days="${2:?--days needs a number}"; shift 2 ;;
            --all) all=1; shift ;;
            --release) release=1; shift ;;
            --worktrees) worktrees=1; shift ;;
            *) echo "unknown gc option: $1" >&2; return 2 ;;
        esac
    done
    mkdir -p "$LOGS" "$KEEP"
    local active; active=$(active_name)
    if [[ "$all" -eq 1 ]]; then
        find "$LOGS" -mindepth 1 -maxdepth 1 ! -name keep -exec rm -rf -- {} + 2>/dev/null || true
        if [[ -d "$ROOT/.tmp" ]]; then
            find "$ROOT/.tmp" -mindepth 1 -maxdepth 1 ! -name worktrees -exec rm -rf -- {} + 2>/dev/null || true
        fi
        if [[ -d "$DIST" ]]; then find "$DIST" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} + 2>/dev/null || true; fi
        if [[ -d "$DIST_PREVIEW" ]]; then find "$DIST_PREVIEW" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} + 2>/dev/null || true; fi
    else
        find "$LOGS" -mindepth 1 -maxdepth 1 -mtime +"$days" \
            ! -name keep ! -name ".active-experiment" -exec rm -rf -- {} + 2>/dev/null || true
        if [[ -d "$ROOT/.tmp" ]]; then
            find "$ROOT/.tmp" -mindepth 1 -maxdepth 1 -mtime +"$days" ! -name worktrees -exec rm -rf -- {} + 2>/dev/null || true
        fi
        if [[ -d "$DIST" ]]; then
            find "$DIST" -mindepth 1 -maxdepth 1 -mtime +"$days" -exec rm -rf -- {} + 2>/dev/null || true
        fi
        if [[ -d "$DIST_PREVIEW" ]]; then
            find "$DIST_PREVIEW" -mindepth 1 -maxdepth 1 -mtime +"$days" -exec rm -rf -- {} + 2>/dev/null || true
        fi
    fi
    cleanup_common
    if [[ "$release" -eq 1 || "$all" -eq 1 ]]; then
        safe_rm "$ROOT/target/release"
    fi
    if [[ -d "$ROOT/.tmp/worktrees" ]]; then
        # Build outputs inside worktrees are disposable; keep worktree sources.
        for wt in "$ROOT/.tmp/worktrees"/*; do
            [[ -d "$wt" ]] || continue
            rm -rf -- "$wt/target" "$wt"/.target-* "$wt/dist" "$wt/.logs" "$wt/dist-preview" 2>/dev/null || true
        done
        if [[ "$worktrees" -eq 1 || "$all" -eq 1 ]]; then
            while IFS= read -r wtdir; do
                [[ -d "$wtdir" ]] || continue
                local b st merged
                b=$(git -C "$wtdir" branch --show-current 2>/dev/null || true)
                st=$(git -C "$wtdir" status --porcelain 2>/dev/null | wc -l)
                merged=$(git branch --merged main --format='%(refname:short)' 2>/dev/null || true)
                if [[ -n "$b" && "$st" -eq 0 && $'\n'"$merged"$'\n' == *$'\n'"$b"$'\n'* ]]; then
                    git worktree remove --force "$wtdir" 2>/dev/null || warn "could not remove worktree $wtdir"
                fi
            done < <(find "$ROOT/.tmp/worktrees" -mindepth 1 -maxdepth 1 -type d)
            git worktree prune 2>/dev/null || true
        fi
    fi
    echo "GC done (active experiment: ${active:-none})."
    print_status || true
}

cmd="${1:-status}"; shift || true
case "$cmd" in
    status) print_status "$@" ;;
    begin) cmd_begin "$@" ;;
    finish) cmd_finish "$@" ;;
    gc) cmd_gc "$@" ;;
    -h|--help|help) usage ;;
    *) usage >&2; exit 2 ;;
esac
