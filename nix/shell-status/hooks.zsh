autoload -Uz add-zsh-hook

__nook_status_ran=''

__nook_status_preexec() {
  __nook_status_ran=1
  @report@ working zsh "$1"
}

__nook_status_precmd() {
  local exit_status=$?
  [[ -n $__nook_status_ran ]] || return 0
  __nook_status_ran=''
  @report@ finished zsh "$exit_status"
}

__nook_status_exit() {
  @report@ clear zsh
}

add-zsh-hook preexec __nook_status_preexec
add-zsh-hook precmd __nook_status_precmd
add-zsh-hook zshexit __nook_status_exit
