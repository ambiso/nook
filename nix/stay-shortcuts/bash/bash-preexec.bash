# Loaded after plain.bash if the user's files loaded bash-preexec. Its hooks
# tell whether a command has run since the prompt, so Ctrl+D is never confused
# with a failure under `set -e` or with TMOUT. They do not tell anything about
# a line that Ctrl+C cancelled, so Ctrl+C stays Bash's own here too.

__nook_stay_precmd() {
  __nook_stay[prompt]=$EPOCHSECONDS
}

__nook_stay_preexec() {
  __nook_stay[prompt]=
}

export -nf __nook_stay_precmd __nook_stay_preexec
precmd_functions+=(__nook_stay_precmd)
preexec_functions+=(__nook_stay_preexec)
