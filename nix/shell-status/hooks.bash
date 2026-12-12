# Nook's program status integration for bash (OSC 7501). bash reads this
# with --rcfile in place of ~/.bashrc, so that comes first.
if [[ -r ~/.bashrc ]]; then
  . ~/.bashrc
fi

__nook_status_preexec() {
  local command
  command=$(HISTTIMEFORMAT='' builtin history 1)
  if [[ $command =~ ^\ *[0-9]+\*?\ +(.*)$ ]]; then
    command=${BASH_REMATCH[1]}
  else
    command=''
  fi
  @report@ working bash "$command"
}

__nook_status_precmd() {
  local exit_status=$?
  if [[ -n ${__nook_status_ran-} ]]; then
    __nook_status_ran=''
    case $exit_status in
      0) @report@ done bash ;;
      130) @report@ idle bash ;;
      *) @report@ error bash "exit status $exit_status" ;;
    esac
  fi
  return "$exit_status"
}

__nook_status_exit() {
  @report@ clear bash
}

# bash expands PS0 in this shell right before it runs a command line: the
# arithmetic records that one ran (an empty line runs none) and expands to
# nothing; the command substitution reports it.
PS0='${PS0:0:$((__nook_status_ran=1,0))}$(__nook_status_preexec)'"${PS0-}"
if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == "declare -a"* ]]; then
  PROMPT_COMMAND=(__nook_status_precmd "${PROMPT_COMMAND[@]}")
else
  PROMPT_COMMAND="__nook_status_precmd${PROMPT_COMMAND:+; $PROMPT_COMMAND}"
fi
__nook_status_previous_exit=$(trap -p EXIT)
__nook_status_previous_exit=${__nook_status_previous_exit#trap -- }
__nook_status_previous_exit=${__nook_status_previous_exit% EXIT}
eval "__nook_status_previous_exit=${__nook_status_previous_exit:-''}"
trap "__nook_status_exit${__nook_status_previous_exit:+; $__nook_status_previous_exit}" EXIT
unset __nook_status_previous_exit
