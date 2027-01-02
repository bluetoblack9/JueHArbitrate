#!/bin/bash
set -euo pipefail

LABEL=com.bluetoblack9.arbitrate-serve
rendered=
staged=

die() {
    printf 'install-serve: %s\n' "$*" >&2
    exit 1
}

usage() {
    die 'usage: install-serve.sh [install [--dry-run] | uninstall [--dry-run] | status]'
}

cleanup() {
    local status=$?
    if [[ -n "$rendered" ]]; then rm -f "$rendered" || :; fi
    if [[ -n "$staged" ]]; then rm -f "$staged" || :; fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

render_template() {
    # Read values through ENVIRON so awk never interprets backslashes in paths.
    # Substitute only matches in the template, including when a path contains a marker.
    RENDER_BIN="$SEEK_BIN" RENDER_LOG="$SEEK_LOG" LC_ALL=C awk '
        function escape_xml(value,    result, i, c) {
            for (i = 1; i <= length(value); ++i) {
                c = substr(value, i, 1)
                if (c == "&") c = "&amp;"
                else if (c == "<") c = "&lt;"
                else if (c == ">") c = "&gt;"
                else if (c == "\"") c = "&quot;"
                else if (c == "\047") c = "&apos;"
                else if (c == "\t") c = "&#9;"
                else if (c == "\n") c = "&#10;"
                else if (c == "\r") c = "&#13;"
                else if (c ~ /[[:cntrl:]]/) exit 1
                result = result c
            }
            return result
        }
        BEGIN {
            bin = escape_xml(ENVIRON["RENDER_BIN"])
            log_path = escape_xml(ENVIRON["RENDER_LOG"])
        }
        {
            rest = $0
            while ((start = index(rest, "{{SEEK_")) != 0) {
                printf "%s", substr(rest, 1, start - 1)
                rest = substr(rest, start)
                if (!match(rest, /^[{][{]SEEK_[A-Z_]+[}][}]/)) exit 1
                marker = substr(rest, 1, RLENGTH)
                rest = substr(rest, RLENGTH + 1)
                if (marker == "{{SEEK_BIN}}") {
                    printf "%s", bin
                    ++bins
                } else if (marker == "{{SEEK_LOG}}") {
                    printf "%s", log_path
                    ++logs
                } else {
                    exit 1
                }
            }
            print rest
        }
        END { if (bins != 1 || logs != 2) exit 1 }
    ' "$TEMPLATE"
}

check_log() {
    [[ ! -L "$SEEK_LOG" ]] || die "log is a symbolic link: $SEEK_LOG"
    if [[ -e "$SEEK_LOG" ]]; then
        [[ -f "$SEEK_LOG" && -O "$SEEK_LOG" ]] ||
            die "log must be a regular file owned by the current user: $SEEK_LOG"
        [[ "$(stat -f %l "$SEEK_LOG")" == 1 ]] ||
            die "log must have a single link: $SEEK_LOG"
        [[ ! "$SEEK_LOG" -ef "$SEEK_BIN" && ! "$SEEK_LOG" -ef "$PLIST_DST" ]] ||
            die "log must differ from the executable and service unit: $SEEK_LOG"
    fi
}

prepare_log() {
    check_log
    if [[ ! -e "$SEEK_LOG" ]]; then
        (umask 077; set -C; : > "$SEEK_LOG")
    fi
    check_log
    # BSD chmod -h does not follow a symlink swapped in after validation.
    chmod -h 600 "$SEEK_LOG"
    check_log
}

unload_agent() {
    # Legacy load/unload can return success without changing the job.
    if [[ -f "$PLIST_DST" && ! -L "$PLIST_DST" ]]; then
        launchctl unload "$PLIST_DST" || :
    fi
    if launchctl list "$LABEL" >/dev/null 2>&1; then
        launchctl remove "$LABEL"
        if launchctl list "$LABEL" >/dev/null 2>&1; then
            die "service is still loaded: $LABEL"
        fi
    fi
}

do_install() {
    local version status log_dir log_parent agent_dir
    [[ "$SEEK_BIN" == /* && -f "$SEEK_BIN" && -x "$SEEK_BIN" ]] ||
        die "SEEK_BIN must be an absolute path to an executable file: $SEEK_BIN"
    [[ "$SEEK_LOG" == /* && "$SEEK_LOG" != */ && "$SEEK_LOG" != "$PLIST_DST" ]] ||
        die "SEEK_LOG must be an absolute path to a separate log file: $SEEK_LOG"
    [[ -f "$TEMPLATE" ]] || die "template missing: $TEMPLATE"
    [[ ! -L "$PLIST_DST" && ! -d "$PLIST_DST" ]] ||
        die "service unit path is a directory or symbolic link: $PLIST_DST"
    check_log
    if version=$("$SEEK_BIN" -version); then
        printf 'Executable: %s (%s)\n' "$SEEK_BIN" "$version"
    else
        status=$?
        printf 'install-serve: version probe failed for %s\n' "$SEEK_BIN" >&2
        return "$status"
    fi

    rendered=$(mktemp "${TMPDIR:-/tmp}/arbitrate-serve.plist.XXXXXX")
    render_template > "$rendered" || die "could not substitute template paths: $TEMPLATE"
    plutil -lint -- "$rendered" >/dev/null || die "rendered service unit is not a valid plist"
    if [[ "$DRY_RUN" == 1 ]]; then
        printf '[dry-run] Prepare private log %s and reload %s at %s\n' "$SEEK_LOG" "$LABEL" "$PLIST_DST"
        cat "$rendered"
        return
    fi

    log_dir=$(dirname "$SEEK_LOG")
    mkdir -p "$LAUNCHAGENTS_DIR" "$log_dir"
    log_parent=$(cd "$log_dir" && pwd -P)
    agent_dir=$(cd "$LAUNCHAGENTS_DIR" && pwd -P)
    [[ "$log_parent/${SEEK_LOG##*/}" != "$agent_dir/$LABEL.plist" ]] ||
        die "log must differ from the service unit: $SEEK_LOG"
    prepare_log

    staged=$(mktemp "$LAUNCHAGENTS_DIR/.arbitrate-serve.XXXXXX")
    cp "$rendered" "$staged"
    chmod 644 "$staged"
    unload_agent
    mv -f "$staged" "$PLIST_DST"
    staged=
    launchctl load "$PLIST_DST"
    launchctl list "$LABEL" >/dev/null 2>&1 || die "service failed to load: $LABEL"
    printf 'Loaded %s. Startup log: %s\n' "$LABEL" "$SEEK_LOG"
}

do_uninstall() {
    if [[ "$DRY_RUN" == 1 ]]; then
        printf '[dry-run] Unload %s and remove %s. Keep the log.\n' "$LABEL" "$PLIST_DST"
        return
    fi
    unload_agent
    rm -f "$PLIST_DST"
    printf 'Unloaded %s. Log retained.\n' "$LABEL"
}

do_status() {
    if launchctl list "$LABEL" 2>/dev/null; then
        return
    fi
    printf 'Not loaded: %s\n' "$LABEL"
    return 1
}

case "$#" in
    0) ACTION=install; DRY_RUN=0 ;;
    1) ACTION=$1; DRY_RUN=0 ;;
    2)
        [[ "$2" == --dry-run && ( "$1" == install || "$1" == uninstall ) ]] || usage
        ACTION=$1
        DRY_RUN=1
        ;;
    *) usage ;;
esac

[[ "${HOME:-}" == /* ]] || die 'HOME must be an absolute path'
LAUNCHAGENTS_DIR="$HOME/Library/LaunchAgents"
PLIST_DST="$LAUNCHAGENTS_DIR/$LABEL.plist"
SEEK_BIN="${SEEK_BIN:-$HOME/.local/bin/arbitrate}"
SEEK_LOG="${SEEK_LOG:-$HOME/Library/Logs/arbitrate-serve.log}"

case "$ACTION" in
    install)
        REPO_ROOT=$(CDPATH= cd "$(dirname "$0")/.." && pwd)
        TEMPLATE="$REPO_ROOT/deploy/arbitrate-serve.plist"
        do_install
        ;;
    uninstall) do_uninstall ;;
    status) do_status ;;
    *) usage ;;
esac
