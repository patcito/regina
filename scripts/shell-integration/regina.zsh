# Regina shell integration for zsh: OSC 133 command marks, so
# `rgn wait --command` and `rgn run --in` know when a command typed in this
# shell ends, and with which exit code. Load it from ~/.zshrc:
#
#   eval "$(rgn shell-integration zsh)"
#
# or source this file. Other terminals ignore the marks or read them the same
# way. C when a command starts (preexec), D;<exit> then A when the prompt
# comes back (the first precmd, so $? is still the command's).
if [[ -o interactive && -z ${__regina_si-} ]]; then
  typeset -g __regina_si=1
  __regina_precmd() {
    local ret=$?
    print -n "\e]133;D;${ret}\a\e]133;A\a"
    return $ret
  }
  __regina_preexec() {
    print -n "\e]133;C\a"
  }
  typeset -ga precmd_functions preexec_functions
  precmd_functions=(__regina_precmd $precmd_functions)
  preexec_functions+=(__regina_preexec)
fi
