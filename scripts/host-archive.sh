# Shared by the host Autoconf and X.Org builds. Run from the download directory.
fetch_host_archive() (
    set -euo pipefail
    local primary=$1 digest=$2 archive=${1##*/} partial url
    shift 2
    if [[ -e $archive || -L $archive ]]; then
        # Reject a broken cache entry without replacing it.
        [[ -f $archive && ! -L $archive ]] || exit 1
        echo "$digest  $archive" | sha256sum -c -
        exit
    fi

    partial=$(mktemp "$archive.XXXXXXXX")
    trap 'rm -f -- "$partial"' EXIT
    for url in "$primary" "$@"; do
        if curl --proto '=https' -fsSL --connect-timeout 12 --max-time 120 \
                --retry 2 "$url" -o "$partial" &&
                echo "$digest  $partial" | sha256sum -c -; then
            mv -T "$partial" "$archive"
            exit 0
        fi
        printf 'Download or checksum failed for %s\n' "$url" >&2
    done
    exit 1
)
