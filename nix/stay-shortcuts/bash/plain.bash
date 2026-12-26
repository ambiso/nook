# The exit request of a Bash opened by `nk --stay`. Ctrl+C stays Bash's own:
# no script learns whether the line it cancelled was empty.

# Whether the shell ended at its prompt, so through Ctrl+D.
__nook_stay_at_prompt() {
  if [[ -z ${__nook_stay[prompt]+set} ]]; then
    # A command that ends the shell without `exit` fails under `set -e`. TMOUT
    # cannot be told from Ctrl+D.
    [[ $- != *e* || $exit_status == 0 ]]
  elif [[ -n ${__nook_stay[prompt]} ]]; then
    [[ ${TMOUT-} != [1-9]* ]] || ((EPOCHSECONDS - __nook_stay[prompt] < TMOUT))
  else
    return 1
  fi
}

# Runs first in the EXIT trap, and returns $? for the user's own commands.
__nook_stay_exit() {
  local exit_status=$? request=
  # BASH_COMMAND is the command that ended the shell, or the last one before
  # Ctrl+D. An `exit` in a script or a function has that on the stack.
  case ${#FUNCNAME[@]}:$BASH_COMMAND in
    1:exit | 1:logout) request=return ;;
    # The report accepts it for status 0.
    1:exit\ * | 1:logout\ *) request=exit ;;
    1:builtin\ *exit\ * | 1:command\ *exit\ * | 1:eval\ *exit\ *) request=exit ;;
    1:*) ! __nook_stay_at_prompt || request=return ;;
  esac
  if [[ -n $request ]]; then
    { printf %s "$request" >|"${__nook_stay[file]}"; } 2>/dev/null
  fi
  return "$exit_status"
}

__nook_stay_trap() {
  local -a user
  eval "user=($(trap -p EXIT))"
  if [[ -z ${user[2]-} ]]; then
    trap '__nook_stay_exit || :' EXIT
  else
    # Both branches start with that $?, and as a condition it neither ends the
    # trap under `set -e` nor runs an ERR trap.
    trap -- "if __nook_stay_exit; then"$'\n'"${user[2]}"$'\n'"else"$'\n'"${user[2]}"$'\n'"fi" EXIT
  fi
}

export -nf __nook_stay_at_prompt __nook_stay_exit
__nook_stay_trap
unset -f __nook_stay_trap
