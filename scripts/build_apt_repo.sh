#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 从已构建的 .deb 目录生成 Debian APT 仓库（本地/离线，不发布、不上传）。
#
# 产物布局（默认输入 dist/，默认输出 dist/apt-repo/）：
#   pool/main/<首字母>/<包名>/<file>.deb
#   dists/<suite>/main/binary-<arch>/Packages
#   dists/<suite>/main/binary-<arch>/Packages.gz
#   dists/<suite>/Release
#   dists/<suite>/Release.gpg  （仅设置 GPG key/fingerprint）
#   dists/<suite>/InRelease    （仅设置 GPG key/fingerprint）
#
# 用法:
#   ./scripts/build_apt_repo.sh                        # dist/ → dist/apt-repo/
#   ./scripts/build_apt_repo.sh dist --out /tmp/apt-repo
#   XTERVO_APT_GPG_KEY=<指纹/邮箱> ./scripts/build_apt_repo.sh dist --out dist/apt-repo
#
# 环境变量:
#   XTERVO_APT_IN              输入目录（默认 dist；位置参数/--in 优先）
#   XTERVO_APT_REPO_OUT        输出目录（默认 <输入目录>/apt-repo；--out 优先）
#   XTERVO_APT_SUITE           发行套件名（默认 stable）
#   XTERVO_APT_COMPONENT       组件名（默认 main）
#   XTERVO_APT_ARCH            架构名（默认 amd64；只接受匹配该架构的 .deb）
#   XTERVO_APT_ORIGIN          默认 xtervo
#   XTERVO_APT_LABEL           默认 xtervo
#   XTERVO_APT_DESCRIPTION     默认 "xtervo APT repository"
#   SOURCE_DATE_EPOCH          固定 Release Date（默认 git HEAD 提交时间；
#                              不在 git 仓库时取最新 .deb 的 mtime）
#   XTERVO_APT_GPG_KEY         可选，GPG key id / 指纹 / 邮箱；设置后签名 Release
#   XTERVO_APT_GPG_FINGERPRINT 可选，40 位十六进制指纹；单独设置也可签名，
#                              同时设置时会校验证书签名指纹必须匹配
#   XTERVO_GPG_HOMEDIR         可选，签名用 GNUPGHOME
#   XTERVO_GPG_PASSPHRASE      可选，签名口令（经 stdin 传给 gpg，不进 argv）
#
# 输入校验（fail closed）：
#   - 输入目录必须存在且至少有一个 .deb；
#   - 每个 .deb 必须是普通文件、有效 dpkg 包、架构匹配、Package/Version 合法、
#     无重复的 Package+Version+Architecture 坐标；
#   - 非 .deb 文件（例如 dist/ 里的 tar.gz、SHA256SUMS、二进制）会被忽略，
#     但符号链接/目录/空文件/伪造 .deb 会导致失败；
#   - 输出目录不能是 /、仓库根或其祖先、输入目录或其祖先，也不能与输入目录相同。
#
# 发布状态：只生成本地目录，不执行网络请求、上传或 snap/apt 发布。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD

umask 022
export LC_ALL=C
export TZ=UTC

die() { echo "!! $*" >&2; exit 1; }
info() { printf '== %s ==\n' "$*"; }

usage() {
    cat <<'EOF'
用法: ./scripts/build_apt_repo.sh [输入目录] [选项]

  --in DIR               输入 .deb 目录（默认 dist/）
  -o, --out DIR          输出目录（默认 <输入目录>/apt-repo，即 dist/apt-repo）
  --suite NAME           发行套件名（默认 stable；也可用 XTERVO_APT_SUITE）
  --component NAME       组件名（默认 main；也可用 XTERVO_APT_COMPONENT）
  --arch NAME            架构名（默认 amd64；也可用 XTERVO_APT_ARCH）
  --origin NAME          Release Origin（默认 xtervo）
  --label NAME           Release Label（默认 xtervo）
  --description TEXT     Release Description（默认 "xtervo APT repository"）
  --gpg-key KEY          用该 key/fingerprint/邮箱签名 Release
  --gpg-fingerprint FPR  40 位十六进制指纹；设置后启用签名并固定签名指纹
  -h, --help             显示本帮助

环境变量:
  XTERVO_APT_IN / XTERVO_APT_REPO_OUT / XTERVO_APT_SUITE /
  XTERVO_APT_COMPONENT / XTERVO_APT_ARCH / XTERVO_APT_ORIGIN /
  XTERVO_APT_LABEL / XTERVO_APT_DESCRIPTION /
  XTERVO_APT_GPG_KEY / XTERVO_APT_GPG_FINGERPRINT /
  XTERVO_GPG_HOMEDIR / XTERVO_GPG_PASSPHRASE / SOURCE_DATE_EPOCH
EOF
}

IN=""
OUT=""
SUITE="${XTERVO_APT_SUITE:-stable}"
COMPONENT="${XTERVO_APT_COMPONENT:-main}"
ARCH="${XTERVO_APT_ARCH:-amd64}"
ORIGIN="${XTERVO_APT_ORIGIN:-xtervo}"
LABEL="${XTERVO_APT_LABEL:-xtervo}"
DESCRIPTION="${XTERVO_APT_DESCRIPTION:-xtervo APT repository}"
GPG_KEY="${XTERVO_APT_GPG_KEY:-}"
GPG_FINGERPRINT="${XTERVO_APT_GPG_FINGERPRINT:-}"
GPG_HOMEDIR="${XTERVO_GPG_HOMEDIR:-}"
GPG_PASSPHRASE="${XTERVO_GPG_PASSPHRASE:-}"
IN_SET=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        --in)
            [[ $# -ge 2 ]] || die "--in 需要目录参数"
            IN=$2
            IN_SET=1
            shift 2
            ;;
        --in=*)
            IN=${1#*=}
            IN_SET=1
            shift
            ;;
        -o | --out)
            [[ $# -ge 2 ]] || die "$1 需要目录参数"
            OUT=$2
            shift 2
            ;;
        --out=*)
            OUT=${1#*=}
            shift
            ;;
        --suite)
            [[ $# -ge 2 ]] || die "--suite 需要参数"
            SUITE=$2
            shift 2
            ;;
        --suite=*)
            SUITE=${1#*=}
            shift
            ;;
        --component)
            [[ $# -ge 2 ]] || die "--component 需要参数"
            COMPONENT=$2
            shift 2
            ;;
        --component=*)
            COMPONENT=${1#*=}
            shift
            ;;
        --arch)
            [[ $# -ge 2 ]] || die "--arch 需要参数"
            ARCH=$2
            shift 2
            ;;
        --arch=*)
            ARCH=${1#*=}
            shift
            ;;
        --origin)
            [[ $# -ge 2 ]] || die "--origin 需要参数"
            ORIGIN=$2
            shift 2
            ;;
        --origin=*)
            ORIGIN=${1#*=}
            shift
            ;;
        --label)
            [[ $# -ge 2 ]] || die "--label 需要参数"
            LABEL=$2
            shift 2
            ;;
        --label=*)
            LABEL=${1#*=}
            shift
            ;;
        --description)
            [[ $# -ge 2 ]] || die "--description 需要参数"
            DESCRIPTION=$2
            shift 2
            ;;
        --description=*)
            DESCRIPTION=${1#*=}
            shift
            ;;
        --gpg-key)
            [[ $# -ge 2 ]] || die "--gpg-key 需要参数"
            GPG_KEY=$2
            shift 2
            ;;
        --gpg-key=*)
            GPG_KEY=${1#*=}
            shift
            ;;
        --gpg-fingerprint)
            [[ $# -ge 2 ]] || die "--gpg-fingerprint 需要参数"
            GPG_FINGERPRINT=$2
            shift 2
            ;;
        --gpg-fingerprint=*)
            GPG_FINGERPRINT=${1#*=}
            shift
            ;;
        --)
            shift
            [[ $# -eq 0 ]] || die "多余参数：$*"
            break
            ;;
        -*)
            die "未知选项：$1（-h 查看用法）"
            ;;
        *)
            if [[ "$IN_SET" -eq 1 ]]; then
                die "多余位置参数：$1（只能指定一个输入目录）"
            fi
            IN=$1
            IN_SET=1
            shift
            ;;
    esac
done

if [[ "$IN_SET" -eq 0 ]]; then
    IN="${XTERVO_APT_IN:-dist}"
fi
IN_ABS="$(readlink -m -- "$IN")"
[[ -d "$IN_ABS" ]] || die "输入目录不存在或不是目录：$IN_ABS"

if [[ -z "$OUT" ]]; then
    OUT="${XTERVO_APT_REPO_OUT:-$IN_ABS/apt-repo}"
fi
OUT_ABS="$(readlink -m -- "$OUT")"

if [[ -n "$GPG_FINGERPRINT" ]]; then
    GPG_FINGERPRINT="$(printf '%s' "$GPG_FINGERPRINT" | tr -d '[:space:]' | tr 'a-f' 'A-F')"
    printf '%s\n' "$GPG_FINGERPRINT" | grep -Eq '^[0-9A-F]{40}$' ||
        die "XTERVO_APT_GPG_FINGERPRINT 必须是 40 位十六进制指纹：$GPG_FINGERPRINT"
    if [[ -z "$GPG_KEY" ]]; then
        GPG_KEY=$GPG_FINGERPRINT
    fi
fi
if [[ -n "$GPG_KEY" ]]; then
    command -v gpg >/dev/null 2>&1 ||
        die "已设置 APT GPG key/fingerprint，但找不到 gpg"
    if [[ -n "$GPG_HOMEDIR" && ! -d "$GPG_HOMEDIR" ]]; then
        die "XTERVO_GPG_HOMEDIR 不是目录：$GPG_HOMEDIR"
    fi
fi

for tool in dpkg-deb apt-ftparchive gzip find sort awk tr grep; do
    command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
done

# ---- 参数校验 -------------------------------------------------------------
name_re='^[A-Za-z0-9][A-Za-z0-9._-]*$'
[[ "$SUITE" =~ $name_re ]] || die "suite 名称不合法：$SUITE"
[[ "$COMPONENT" =~ $name_re ]] || die "component 名称不合法：$COMPONENT"
[[ "$ARCH" =~ $name_re ]] || die "arch 名称不合法：$ARCH"
for value_name in ORIGIN LABEL DESCRIPTION; do
    value=${!value_name}
    [[ -n "$value" ]] || die "$value_name 不能为空"
    if [[ "$value" == *$'\n'* || "$value" == *$'\r'* ]]; then
        die "$value_name 不能包含换行"
    fi
done
if [[ "$GPG_KEY" == *$'\n'* || "$GPG_KEY" == *$'\r'* ]]; then
    die "GPG key 不能包含换行"
fi

# ---- 输出路径保护 ---------------------------------------------------------
[[ "$OUT_ABS" != "/" ]] || die "输出目录不能是 /"
[[ "$OUT_ABS" != "$IN_ABS" ]] || die "输出目录不能等于输入目录：$OUT_ABS"
[[ "$OUT_ABS" != "$ROOT" ]] || die "输出目录不能是仓库根：$OUT_ABS"
[[ "$ROOT" != "$OUT_ABS/"* ]] || die "输出目录不能是仓库根的祖先：$OUT_ABS"
[[ "$IN_ABS" != "$OUT_ABS/"* ]] || die "输出目录不能是输入目录的祖先：$OUT_ABS"
[[ ! -e "$OUT_ABS" || -d "$OUT_ABS" ]] ||
    die "输出路径已存在且不是目录：$OUT_ABS"

# ---- 输入 .deb 校验（先全部校验，再触碰输出目录） -------------------------
shopt -s nullglob
DEBS=("$IN_ABS"/*.deb)
(( ${#DEBS[@]} > 0 )) || die "输入目录没有 .deb 文件：$IN_ABS"

declare -A SEEN_COORD=()
declare -A SEEN_NAME=()
PKGS=()
VERS=()
ARCHS=()
BASES=()
for deb in "${DEBS[@]}"; do
    [[ -f "$deb" && ! -L "$deb" ]] ||
        die "意外输入（不是普通文件）：$deb"
    [[ -s "$deb" ]] || die "空的 .deb 文件：$deb"
    base="$(basename -- "$deb")"
    printf '%s\n' "$base" |
        grep -Eq '^[A-Za-z0-9][A-Za-z0-9._+~:%=-]*\.deb$' ||
        die "意外的 .deb 文件名：$base"
    dpkg-deb --info "$deb" >/dev/null 2>&1 ||
        die "不是有效的 .deb 包：$deb"
    pkg="$(dpkg-deb -f "$deb" Package 2>/dev/null || true)"
    ver="$(dpkg-deb -f "$deb" Version 2>/dev/null || true)"
    arch="$(dpkg-deb -f "$deb" Architecture 2>/dev/null || true)"
    printf '%s\n' "$pkg" | grep -Eq '^[a-z0-9][a-z0-9+.-]+$' ||
        die "无效的 Package 字段（$base）：$pkg"
    printf '%s\n' "$ver" | grep -Eq '^[A-Za-z0-9.+:~_-]+$' ||
        die "无效的 Version 字段（$base）：$ver"
    [[ "$arch" == "$ARCH" ]] ||
        die "架构不匹配：$base 的 Architecture=$arch，期望 $ARCH"
    coord="$pkg|$ver|$arch"
    [[ -z "${SEEN_COORD[$coord]:-}" ]] ||
        die "重复的包坐标 Package=$pkg Version=$ver Architecture=$arch：$base 与 ${SEEN_COORD[$coord]}"
    SEEN_COORD[$coord]=$base
    if [[ -n "${SEEN_NAME[$base]:-}" ]]; then
        die "重复的文件名：$base"
    fi
    SEEN_NAME[$base]=1
    PKGS+=("$pkg")
    VERS+=("$ver")
    ARCHS+=("$arch")
    BASES+=("$base")
done

# ---- 时间戳（Release Date / 可复现） --------------------------------------
if [[ -n "${SOURCE_DATE_EPOCH:-}" ]]; then
    EPOCH=$SOURCE_DATE_EPOCH
elif git -C "$ROOT" rev-parse --git-dir >/dev/null 2>&1; then
    EPOCH="$(git -C "$ROOT" show -s --format=%ct HEAD)"
else
    EPOCH=0
    for deb in "${DEBS[@]}"; do
        mtime="$(stat -c %Y -- "$deb")"
        (( mtime > EPOCH )) && EPOCH=$mtime
    done
fi
printf '%s\n' "$EPOCH" | grep -Eq '^[0-9]+$' ||
    die "SOURCE_DATE_EPOCH 必须是非负 Unix 秒：$EPOCH"
RELEASE_DATE="$(date -u -d "@$EPOCH" -R)" ||
    die "无法根据 SOURCE_DATE_EPOCH 生成 Release Date：$EPOCH"

# ---- 在输出目录同文件系统的临时目录构建，成功后再原子替换 ----------------
OUT_PARENT="$(dirname -- "$OUT_ABS")"
mkdir -p -- "$OUT_PARENT"
WORK="$(mktemp -d "$OUT_PARENT/.apt-repo-build.XXXXXX")"
cleanup() {
    if [[ -n "${WORK:-}" && -d "$WORK" ]]; then
        rm -rf -- "$WORK"
    fi
}
trap cleanup EXIT

REPO="$WORK/repo"
mkdir -p "$REPO/pool/main" "$REPO/dists/$SUITE/main/binary-$ARCH"
for i in "${!DEBS[@]}"; do
    pkg=${PKGS[$i]}
    base=${BASES[$i]}
    dir="pool/main/${pkg:0:1}/$pkg"
    mkdir -p -- "$REPO/$dir"
    install -m 644 -- "${DEBS[$i]}" "$REPO/$dir/$base"
done

info "生成 Packages（$ARCH）"
BIN_DIR="$REPO/dists/$SUITE/main/binary-$ARCH"
PACKAGES="$BIN_DIR/Packages"
(cd "$REPO" && apt-ftparchive packages pool >"$PACKAGES")
[[ -s "$PACKAGES" ]] || die "apt-ftparchive 没有生成 Packages 内容"
gzip -n -9 -c -- "$PACKAGES" >"$PACKAGES.gz"

info "生成 Release（suite=$SUITE component=$COMPONENT arch=$ARCH）"
RELEASE_DIR="$REPO/dists/$SUITE"
RELEASE="$RELEASE_DIR/Release"
(
    cd "$RELEASE_DIR"
    apt-ftparchive \
        -o "APT::FTPArchive::Release::Origin=$ORIGIN" \
        -o "APT::FTPArchive::Release::Label=$LABEL" \
        -o "APT::FTPArchive::Release::Suite=$SUITE" \
        -o "APT::FTPArchive::Release::Codename=$SUITE" \
        -o "APT::FTPArchive::Release::Date=$RELEASE_DATE" \
        -o "APT::FTPArchive::Release::Architectures=$ARCH" \
        -o "APT::FTPArchive::Release::Components=$COMPONENT" \
        -o "APT::FTPArchive::Release::Description=$DESCRIPTION" \
        release . >"$WORK/Release.tmp"
)
mv -f -- "$WORK/Release.tmp" "$RELEASE"
for rel in "main/binary-$ARCH/Packages" "main/binary-$ARCH/Packages.gz"; do
    grep -qF -- " $rel" "$RELEASE" ||
        die "Release 缺少校验和条目：$rel"
done

# ---- 可选 GPG 签名（Release.gpg + InRelease） -----------------------------
SIGNED=0
if [[ -n "$GPG_KEY" ]]; then
    info "GPG 签名 Release（key: $GPG_KEY）"
    GPG_COMMON=(gpg --batch --yes --no-tty)
    [[ -z "$GPG_HOMEDIR" ]] || GPG_COMMON+=(--homedir "$GPG_HOMEDIR")
    GPG_SIGN_BASE=(--local-user "$GPG_KEY")
    if [[ -n "$GPG_PASSPHRASE" ]]; then
        GPG_SIGN_BASE+=(--pinentry-mode loopback --passphrase-fd 0)
    fi

    run_gpg_sign() { # <输出文件> <签名参数...>
        local out=$1
        shift
        local args=("${GPG_COMMON[@]}" "${GPG_SIGN_BASE[@]}" "$@")
        if [[ -n "$GPG_PASSPHRASE" ]]; then
            # 口令只经 stdin 传给 gpg，不进 argv / 日志。
            printf '%s' "$GPG_PASSPHRASE" |
                "${args[@]}" --output "$out" "$RELEASE" ||
                { rm -f -- "$out"; die "GPG 签名失败（检查 XTERVO_APT_GPG_KEY / XTERVO_GPG_PASSPHRASE）"; }
        else
            "${args[@]}" --output "$out" "$RELEASE" ||
                { rm -f -- "$out"; die "GPG 签名失败（检查 XTERVO_APT_GPG_KEY）"; }
        fi
    }

    RELEASE_GPG="$RELEASE_DIR/Release.gpg"
    INRELEASE="$RELEASE_DIR/InRelease"
    run_gpg_sign "$RELEASE_GPG" --armor --detach-sign
    run_gpg_sign "$INRELEASE" --clearsign
    [[ -s "$RELEASE_GPG" && -s "$INRELEASE" ]] ||
        die "GPG 签名输出为空（Release.gpg/InRelease）"

    GPG_VERIFY=(gpg --batch --no-tty)
    [[ -z "$GPG_HOMEDIR" ]] || GPG_VERIFY+=(--homedir "$GPG_HOMEDIR")
    "${GPG_VERIFY[@]}" --verify "$RELEASE_GPG" "$RELEASE" >/dev/null 2>&1 ||
        die "签名自检失败：Release.gpg"
    "${GPG_VERIFY[@]}" --verify "$INRELEASE" >/dev/null 2>&1 ||
        die "签名自检失败：InRelease"

    if [[ -n "$GPG_FINGERPRINT" ]]; then
        STATUS="$("${GPG_VERIFY[@]}" --status-fd 1 --verify "$INRELEASE" 2>/dev/null)" ||
            die "签名指纹校验时 gpg --verify 失败"
        FOUND=0
        while IFS= read -r fpr; do
            [[ -n "$fpr" ]] || continue
            if [[ "$fpr" == "$GPG_FINGERPRINT" ]]; then
                FOUND=1
            fi
        done < <(printf '%s\n' "$STATUS" |
            awk '$1 == "[GNUPG:]" && $2 == "VALIDSIG" {
                print toupper($3);
                if (NF >= 12) print toupper($NF);
            }')
        (( FOUND == 1 )) ||
            die "签名指纹不匹配：期望 $GPG_FINGERPRINT（检查 XTERVO_APT_GPG_KEY 与 XTERVO_APT_GPG_FINGERPRINT）"
    fi
    SIGNED=1
fi

# ---- 替换输出目录 ---------------------------------------------------------
if [[ -e "$OUT_ABS" ]]; then
    rm -rf -- "$OUT_ABS"
fi
mv -- "$REPO" "$OUT_ABS"

echo
info "产物（本地目录，未上传/未发布）"
printf '  仓库        %s\n' "$OUT_ABS"
printf '  输入        %d 个 .deb\n' "${#DEBS[@]}"
printf '  套件/组件   %s / %s（%s）\n' "$SUITE" "$COMPONENT" "$ARCH"
printf '  索引        %s\n' "$OUT_ABS/dists/$SUITE/main/binary-$ARCH/Packages"
printf '  索引压缩    %s.gz\n' "$OUT_ABS/dists/$SUITE/main/binary-$ARCH/Packages"
printf '  Release     %s\n' "$OUT_ABS/dists/$SUITE/Release"
if [[ "$SIGNED" -eq 1 ]]; then
    printf '  签名        Release.gpg + InRelease（公钥需由维护者发布）\n'
else
    printf '  签名        未启用（XTERVO_APT_GPG_KEY / XTERVO_APT_GPG_FINGERPRINT 未设置）\n'
fi
echo
echo "下一步（需要外部基础设施）：由维护者用真实 key 签名，上传目录到 HTTPS 静态托管并公布公钥；本脚本不联网、不上传。"
