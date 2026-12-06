# Regina shell integration for fish (before 4.0; fish 4 sends these marks
# itself): OSC 133 command marks, so `rgn wait --command` and `rgn run --in`
# know when a command typed in this shell ends, and with which exit code.
# Load it from ~/.config/fish/config.fish:
#
#   rgn shell-integration fish | source
#
# or source this file. C when a command starts, D;<exit> when it ended, A at
# each prompt.
if status is-interactive; and not set -q __regina_si; and test (string split -f1 . $version) -lt 4
    set -g __regina_si 1
    function __regina_preexec --on-event fish_preexec
        printf '\e]133;C\a'
    end
    function __regina_postexec --on-event fish_postexec
        printf '\e]133;D;%s\a' $status
    end
    function __regina_prompt --on-event fish_prompt
        printf '\e]133;A\a'
    end
end
