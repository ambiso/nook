# Ctrl+C and the exit request for a zsh opened by `nk --stay`. An array, as
# those never reach the environment, whatever the user's options are.
typeset -gA __nook_stay
__nook_stay[file]=$XDG_RUNTIME_DIR/nook-stay-$INVOCATION_ID

# After Ctrl+C, zsh leaves the first of these functions at once if the user's
# TRAPINT returned a status, as the manual has it do.
__nook_stay_skipped() { : }

# The first prompt comes after the user's startup files, which may define
# line editor widgets of their own; the hooks run in addition to those.
__nook_stay_precmd() {
  __nook_stay[status]=$?
  emulate -L zsh
  if [[ -z ${__nook_stay[ready]} ]]; then
    __nook_stay[ready]=1
    # Without it, widgets of the first prompt are lost if zsh has not loaded
    # its line editor yet.
    zmodload zsh/zle
    autoload -Uz add-zle-hook-widget
    add-zle-hook-widget line-init __nook_stay_line_init
    add-zle-hook-widget line-pre-redraw __nook_stay_line_changed
  fi
  local pressed=
  # Ctrl+C leaves the line it cancelled here. An empty one is of no use to
  # anyone else, and would look like another Ctrl+C at the next prompt.
  if (( ${+ZLE_LINE_ABORTED} )) && [[ -z $ZLE_LINE_ABORTED ]]; then
    unset ZLE_LINE_ABORTED
    [[ ${__nook_stay[context]} == start ]] && pressed=1
  fi
  if [[ -z $pressed ]]; then
    __nook_stay[offered]=
  elif [[ -n ${__nook_stay[offered]} && -z ${__nook_stay[touched]} ]]; then
    __nook_stay[offered]=
    __nook_stay[request]=quit
    builtin exit
  else
    __nook_stay[offered]=1
    print -r -- '@hint@'
  fi
  __nook_stay[request]=
  __nook_stay[context]=
  __nook_stay[touched]=
  __nook_stay[ran]=
}

__nook_stay_line_init() {
  __nook_stay[context]=$CONTEXT
}

# Runs after each key, not when the prompt is redrawn for another reason.
__nook_stay_line_changed() {
  __nook_stay[touched]=1
}

__nook_stay_preexec() {
  __nook_stay[ran]=1
  __nook_stay[line]=$3
}

__nook_stay_zshexit() {
  local exit_status=$?
  emulate -L zsh
  local request=${__nook_stay[request]:-return}
  if [[ -n ${__nook_stay[ran]} ]]; then
    # Only a line that ends in `exit` was meant to leave the shell.
    local -a last=(${=${__nook_stay[line]##*[;&|$'\n']}})
    [[ $last[1] == (exit|logout|bye) ]] || return
    (( $#last == 1 )) || request=exit
  elif [[ $request == return ]]; then
    # Ctrl+D leaves with the last status, a signal or TMOUT with another.
    [[ $exit_status == ${__nook_stay[status]} ]] || return
  fi
  print -rn -- $request >| ${__nook_stay[file]}
}

typeset -ga precmd_functions preexec_functions zshexit_functions
precmd_functions+=(__nook_stay_skipped __nook_stay_precmd)
preexec_functions+=(__nook_stay_preexec)
zshexit_functions+=(__nook_stay_zshexit)
