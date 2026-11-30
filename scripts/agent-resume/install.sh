#!/bin/sh
# Install (or remove) agent-resume-hook as a SessionStart hook for Claude Code
# and/or Codex. Idempotent: running it twice leaves one hook entry. Every file
# it changes is backed up first as <file>.bak-agent-resume-<time>.
#
#   scripts/agent-resume/install.sh [claude|codex|all]   (default: all)
#   scripts/agent-resume/install.sh --uninstall [claude|codex|all]
#
# Needs jq. Paths can be moved with AGENT_RESUME_DEST, CLAUDE_CONFIG_DIR and CODEX_HOME.
set -eu

uninstall=0
if [ "${1:-}" = --uninstall ]; then
    uninstall=1
    shift
fi
which=${1:-all}
case $which in claude | codex | all) ;; *)
    echo "usage: $0 [--uninstall] [claude|codex|all]" >&2
    exit 2
    ;;
esac
command -v jq >/dev/null || {
    echo "agent-resume: jq is required (or add the hook by hand, see scripts/agent-resume/README.md)" >&2
    exit 1
}

here=$(cd "$(dirname "$0")" && pwd)
dest=${AGENT_RESUME_DEST:-${XDG_DATA_HOME:-$HOME/.local/share}/regina/agent-resume-hook}
stamp=$(date +%Y%m%d%H%M%S)-$$
case $dest in *\'*)
    echo "agent-resume: the install path cannot contain a single quote: $dest" >&2
    exit 1
    ;;
esac

if [ "$uninstall" = 0 ]; then
    mkdir -p "$(dirname "$dest")"
    cp "$here/agent-resume-hook" "$dest.tmp.$$"
    chmod 0755 "$dest.tmp.$$"
    mv -f "$dest.tmp.$$" "$dest"
    echo "agent-resume: hook script at $dest"
fi

# edit <settings file> <agent>: add or remove our SessionStart and UserPromptSubmit
# entries, leave everything else alone.
edit() {
    file=$1
    agent=$2
    command="'$dest' $agent"
    if [ -f "$file" ]; then
        jq -e 'type == "object"' "$file" >/dev/null 2>&1 || {
            echo "agent-resume: $file is not a JSON object, not touching it" >&2
            return 1
        }
        current=$(cat "$file")
    else
        [ "$uninstall" = 0 ] || return 0
        mkdir -p "$(dirname "$file")"
        current='{}'
    fi
    # Drop every earlier copy of our entries, then add them back unless uninstalling.
    updated=$(printf '%s' "$current" | jq --arg cmd "$command" --argjson add "$((1 - uninstall))" '
        def ours: (.command? // "") | test("agent-resume-hook");
        .hooks = (.hooks // {})
        | reduce ("SessionStart", "UserPromptSubmit") as $event (.;
            .hooks[$event] = [
                (.hooks[$event] // [])[]
                | .hooks = [(.hooks // [])[] | select(ours | not)]
                | select((.hooks | length) > 0)
              ]
            | if $add == 1 then
                .hooks[$event] += [{hooks: [{type: "command", command: $cmd, timeout: 10}]}]
              else . end
            | if (.hooks[$event] | length) == 0 then del(.hooks[$event]) else . end)
        | if (.hooks | length) == 0 then del(.hooks) else . end')
    if [ "$updated" = "$(printf '%s' "$current" | jq .)" ]; then
        echo "agent-resume: $file already up to date"
        return 0
    fi
    if [ -f "$file" ]; then
        cp -p "$file" "$file.bak-agent-resume-$stamp"
        echo "agent-resume: backup $file.bak-agent-resume-$stamp"
    fi
    printf '%s\n' "$updated" >"$file.tmp.$$"
    if [ -f "$file" ]; then chmod "$(stat -c %a "$file" 2>/dev/null || stat -f %Lp "$file")" "$file.tmp.$$"; fi
    mv -f "$file.tmp.$$" "$file"
    if [ "$uninstall" = 1 ]; then echo "agent-resume: removed from $file"; else echo "agent-resume: added to $file"; fi
}

if [ "$which" = claude ] || [ "$which" = all ]; then
    edit "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json" claude
fi
if [ "$which" = codex ] || [ "$which" = all ]; then
    codex_home=${CODEX_HOME:-$HOME/.codex}
    edit "$codex_home/hooks.json" codex
    if [ "$uninstall" = 0 ]; then
        if ! grep -Eq '^[[:space:]]*hooks[[:space:]]*=[[:space:]]*true' "$codex_home/config.toml" 2>/dev/null; then
            echo "agent-resume: Codex runs hooks only with this in $codex_home/config.toml:" >&2
            printf '    [features]\n    hooks = true\n' >&2
        fi
        echo "agent-resume: Codex runs a new or changed hook only once it is trusted: open codex and review it with /hooks"
    fi
fi
if [ "$uninstall" = 1 ]; then
    rm -f "$dest"
    echo "agent-resume: removed $dest"
fi
