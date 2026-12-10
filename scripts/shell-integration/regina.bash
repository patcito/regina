# Regina shell integration for bash (4.4 or newer): OSC 133 command marks,
# so `rgn wait --command` and `rgn run --in` know when a command typed in
# this shell ends, and with which exit code. Load it from ~/.bashrc:
#
#   eval "$(rgn shell-integration bash)"
#
# or source this file. Other terminals ignore the marks or read them the same
# way. It prints C when a command starts (PS0), and D;<exit> then A when the
# prompt comes back (first in PROMPT_COMMAND, keeping $? for what follows).
if [[ $- == *i* && -z ${__regina_si-} ]] && ((BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4))); then
  __regina_si=1
  __regina_prompt() {
    local ret=$?
    printf '\e]133;D;%s\a\e]133;A\a' "$ret"
    return "$ret"
  }
  PS0=$'\e]133;C\a'"${PS0-}"
  if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == "declare -a"* ]]; then
    PROMPT_COMMAND=(__regina_prompt "${PROMPT_COMMAND[@]}")
  else
    PROMPT_COMMAND="__regina_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
  fi
fi
