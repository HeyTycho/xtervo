#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 生成/校验 0 元成本的作品证据包：源码快照 + 完整 git 历史 + 哈希清单
# (+ 可选 GPG detached 签名 + OpenTimestamps 免费比特币时间戳)。
set -euo pipefail
ROOT="$(git -C "$(dirname "$0")/.." rev-parse --show-toplevel)"
cd "$ROOT"

die() { echo "evidence_bundle: $*" >&2; exit 1; }
usage() {
    cat <<'USAGE'
用法:
  scripts/evidence_bundle.sh create [选项]
  scripts/evidence_bundle.sh verify <证据包目录>

create 选项:
  --out DIR             输出目录（默认 dist/evidence/<label>-<UTC时间>）
  --label NAME          证据包标签（默认 xtervo-<version>-<短commit>）
  --extra PATH          额外加入文件或目录（可重复；如发布包/壁纸/设计稿）
  --release-assets      自动加入 dist/ 下已有的 tar.gz/.deb/SHA256SUMS*
  --sign                用当前 GPG 私钥对 SHA256SUMS 做 detached 签名
  --stamp               用 OpenTimestamps（ots）为 SHA256SUMS 生成免费时间戳
  --upgrade             与 --stamp 同用：生成后立即尝试 ots upgrade
  --allow-dirty         允许已跟踪文件有未提交修改（默认拒绝，避免污染证据）
  -h, --help            显示本帮助

verify 检查: 文件哈希、GPG 签名（若存在）、OTS 时间戳（若存在）、git bundle 完整性。

依赖:
  git、sha256sum 基础必装；签名需 gpg；免费时间戳需:
    pipx install opentimestamps-client   # 或 pip install opentimestamps-client
    # 生成 .ots 后等待比特币确认，再执行:
    ots upgrade <目录>/SHA256SUMS.ots
USAGE
}

need_cmd() { command -v "$1" >/dev/null 2>&1 || die "缺少命令: $1"; }

create_bundle() {
    local out="" label="" sign=0 stamp=0 upgrade=0 allow_dirty=0 release_assets=0
    local extras=()
    while (($#)); do
        case "$1" in
            --out) out=${2:?--out 需要目录}; shift 2 ;;
            --label) label=${2:?--label 需要名称}; shift 2 ;;
            --extra) extras+=("${2:?--extra 需要路径}"); shift 2 ;;
            --release-assets) release_assets=1; shift ;;
            --sign) sign=1; shift ;;
            --stamp) stamp=1; shift ;;
            --upgrade) upgrade=1; shift ;;
            --allow-dirty) allow_dirty=1; shift ;;
            -h|--help) usage; exit 0 ;;
            *) die "未知参数: $1" ;;
        esac
    done
    need_cmd git; need_cmd sha256sum

    local sha short version ts tracked_dirty
    sha="$(git rev-parse HEAD)"
    short="${sha:0:12}"
    version="$(awk -F'"' '/^version = /{print $2; exit}' Cargo.toml 2>/dev/null || true)"
    tracked_dirty="$(git status --porcelain --untracked-files=no)"
    if [[ -n "$tracked_dirty" && "$allow_dirty" -eq 0 ]]; then
        die "工作区有未提交修改；先 commit，或显式加 --allow-dirty（不建议用于正式取证）"
    fi
    label="${label:-xtervo-${version:-0}-$short}"
    ts="$(date -u +%Y%m%dT%H%M%SZ)"
    out="${out:-$ROOT/dist/evidence/$label-$ts}"
    [[ ! -e "$out" ]] || die "输出目录已存在: $out"
    mkdir -p "$out/extras"

    # 1) 当前分支完整历史 + 全部 tags（可离线 git clone/fetch；不打包 worktree 临时分支）
    local -a bundle_args=(HEAD)
    local cur_branch
    cur_branch="$(git symbolic-ref -q HEAD || true)"
    [[ -n "$cur_branch" ]] && bundle_args+=("$cur_branch")
    bundle_args+=(--tags)
    git bundle create "$out/source.bundle" "${bundle_args[@]}" >/dev/null
    git archive --format=tar.gz --prefix="$label/" HEAD -o "$out/source.tar.gz"

    # 2) 顶层权利声明/版本文件（源码快照内也有一份）
    local f
    for f in LICENSE COPYRIGHT NOTICE README.md CHANGELOG.md Cargo.toml Cargo.lock \
             THIRD_PARTY_NOTICES.md "docs/release-notes/v${version}.md" \
             "docs/PROTECTING_WORKS.md"; do
        [[ -f "$f" ]] && cp -a -- "$f" "$out/"
    done

    # 3) 可选附带文件/发布产物
    local p
    for p in "${extras[@]}"; do
        [[ -e "$p" ]] || die "额外文件不存在: $p"
        cp -a -- "$p" "$out/extras/"
    done
    if [[ "$release_assets" -eq 1 ]]; then
        shopt -s nullglob
        for p in dist/*.tar.gz dist/*.deb dist/SHA256SUMS dist/SHA256SUMS.asc dist/SHA256SUMS.ots; do
            [[ -f "$p" ]] && cp -a -- "$p" "$out/extras/"
        done
        shopt -u nullglob
    fi

    # 4) 人类可读清单（记录时间、commit、版本、工作区状态）
    local tags_at_head ref_name track_note
    tags_at_head="$(git tag --points-at HEAD | tr '\n' ' ' | sed 's/ $//')"
    ref_name="$(git symbolic-ref -q --short HEAD || echo detached)"
    if [[ -n "$tracked_dirty" ]]; then track_note="dirty (see --allow-dirty)"; else track_note="clean"; fi
    {
        echo "xtervo evidence bundle"
        echo "Created (UTC): $ts"
        echo "Repository: $(git remote get-url origin 2>/dev/null || echo '(no origin)')"
        echo "HEAD: $sha"
        echo "Ref: $ref_name"
        echo "Tags at HEAD: ${tags_at_head:-"(none)"}"
        echo "Project version: ${version:-unknown}"
        echo "Tracked working tree: $track_note"
        echo "Commit author: $(git log -1 --format='%an <%ae>')"
        echo "Commit date: $(git log -1 --format='%cI')"
        echo "Commit subject: $(git log -1 --format='%s')"
        echo
        echo "Included files:"
        (cd "$out" && find . -type f ! -name SHA256SUMS ! -name 'SHA256SUMS.asc' ! -name '*.ots' -print | LC_ALL=C sort | sed 's#^\./#  #')
        echo
        echo "Verification (free):"
        echo "  cd <this-directory>"
        echo "  sha256sum -c SHA256SUMS"
        echo "  [ -f SHA256SUMS.asc ] && gpg --verify SHA256SUMS.asc SHA256SUMS"
        echo "  [ -f SHA256SUMS.ots ] && ots verify SHA256SUMS.ots"
        echo "  git bundle verify source.bundle"
        echo
        echo "Keep the original directory untouched and copy it to offline media and"
        echo "at least one independent cloud/remote location. See docs/PROTECTING_WORKS.md."
    } > "$out/MANIFEST.txt"

    # 5) 哈希清单（不包含签名/时间戳自身，避免循环依赖）
    (cd "$out" && LC_ALL=C find . -type f ! -name SHA256SUMS ! -name 'SHA256SUMS.asc' ! -name '*.ots' -print0 \
        | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS)

    # 6) 可选 GPG 签名（与 docs/RELEASING.md 发布签名约定一致）
    if [[ "$sign" -eq 1 ]]; then
        need_cmd gpg
        [[ -n "$(git config user.signingkey || true)" || -n "$(gpg --list-secret-keys --with-colons 2>/dev/null | awk -F: '$1=="sec"{print $5; exit}')" ]] \
            || die "--sign 需要已配置的 GPG 私钥（git config user.signingkey 或默认 keyring）"
        gpg --batch --yes --armor --detach-sign --output "$out/SHA256SUMS.asc" "$out/SHA256SUMS"
        gpg --verify "$out/SHA256SUMS.asc" "$out/SHA256SUMS" >/dev/null 2>&1 \
            || die "GPG 签名自检失败"
    fi

    # 7) 可选免费 OpenTimestamps（比特币区块链锚定）
    if [[ "$stamp" -eq 1 ]]; then
        command -v ots >/dev/null 2>&1 || die "--stamp 需要 ots；安装: pipx install opentimestamps-client（或 pip install opentimestamps-client）"
        (cd "$out" && ots stamp SHA256SUMS)
        if [[ "$upgrade" -eq 1 ]]; then
            (cd "$out" && ots upgrade SHA256SUMS.ots) || \
                echo "NOTE: 比特币尚未确认，稍后在同一目录再运行: ots upgrade SHA256SUMS.ots" >&2
        fi
    fi

    echo "证据包已生成: $out"
    echo "  files: $(find "$out" -type f | wc -l | tr -d ' ')"
    echo "  HEAD:  $sha ($label)"
    [[ "$sign" -eq 1 ]] && echo "  GPG:   SHA256SUMS.asc"
    [[ "$stamp" -eq 1 ]] && echo "  OTS:   SHA256SUMS.ots（等待升级确认后运行 ots upgrade）"
    echo "校验: scripts/evidence_bundle.sh verify \"$out\""
    echo "提示: 请把整个目录原样复制到离线盘/云盘；不要把时间戳当成公证，重要纠纷再咨询律师/公证处。"
}

verify_bundle() {
    local dir="${1:-}"
    [[ -n "$dir" && -d "$dir" ]] || die "用法: scripts/evidence_bundle.sh verify <证据包目录>"
    dir="$(cd "$dir" && pwd)"
    local rc=0
    for f in MANIFEST.txt SHA256SUMS source.bundle source.tar.gz; do
        [[ -f "$dir/$f" ]] || { echo "FAIL: 缺少 $f" >&2; rc=1; }
    done
    (($rc == 0)) || exit 1

    echo "== 1) SHA256SUMS =="
    (cd "$dir" && sha256sum -c SHA256SUMS) || rc=1

    echo "== 2) git bundle =="
    git bundle verify "$dir/source.bundle" >/dev/null || rc=1
    git bundle list-heads "$dir/source.bundle" | grep -E '(HEAD|refs/heads/|refs/tags/v[0-9])' | head -20 | sed 's/^/  /'

    echo "== 3) GPG signature (optional) =="
    if [[ -f "$dir/SHA256SUMS.asc" ]]; then
        if command -v gpg >/dev/null 2>&1; then
            gpg --verify "$dir/SHA256SUMS.asc" "$dir/SHA256SUMS" || rc=1
        else
            echo "SKIP: 未安装 gpg" >&2; rc=1
        fi
    else
        echo "  (not signed)"
    fi

    echo "== 4) OpenTimestamps proof (optional) =="
    if [[ -f "$dir/SHA256SUMS.ots" ]]; then
        if command -v ots >/dev/null 2>&1; then
            (cd "$dir" && ots verify SHA256SUMS.ots) || { echo "FAIL/NOTE: OTS 尚未升级或验证失败；运行 ots upgrade SHA256SUMS.ots 后再验证" >&2; rc=1; }
        else
            echo "SKIP: 未安装 ots（安装 pipx install opentimestamps-client 后可验证）" >&2; rc=1
        fi
    else
        echo "  (no timestamp; free stamp: install ots then re-create with --stamp)"
    fi

    if [[ "$rc" -eq 0 ]]; then
        echo "PASS: 证据包校验通过 ($dir)"
    else
        echo "FAIL: 证据包至少一项校验失败" >&2
        exit 1
    fi
}

cmd="${1:-}"
[[ -n "$cmd" ]] || { usage; exit 2; }
shift
case "$cmd" in
    create) create_bundle "$@" ;;
    verify) verify_bundle "$@" ;;
    -h|--help|help) usage ;;
    *) die "未知子命令: $cmd（用 --help 查看）" ;;
esac
