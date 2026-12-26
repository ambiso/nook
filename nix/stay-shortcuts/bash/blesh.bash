# Ctrl+C and the exit request of a Bash with ble.sh. Attached, ble.sh knows its
# line, its keys and how the shell ends. Loaded but not attached, it leaves the
# line to Bash, and only the exit request works, as in plain.bash.

# Bound to Ctrl+C around the widget that was bound to it, which is $1.
ble/widget/nook-stay/interrupt() {
  local offered=${__nook_stay[offered]-}
  __nook_stay[offered]=
  if [[ -n $_ble_edit_str ]]; then
    "ble/widget/$1" "${@:2}"
  # Every other key has a widget of its own.
  elif [[ -n $offered && $LASTWIDGET == ble/widget/nook-stay/interrupt* ]]; then
    __nook_stay[request]=quit
    local _ble_edit_IGNOREEOF_adjusted= IGNOREEOF=0
    ble/widget/exit
    # Stopped jobs kept the shell open.
    __nook_stay[request]=
  else
    "ble/widget/$1" "${@:2}"
    ble/widget/print '@hint@'
    __nook_stay[offered]=1
  fi
}

# Wrap the widget that Ctrl+C has in the keymap, ble.sh's or the user's. A
# binding of another type stays without the shortcut.
__nook_stay_bind() {
  local line
  local -a widget
  while IFS= read -r line; do
    if [[ $line == "ble-bind -m '$1' -f C-c "* ]]; then
      eval "widget=(${line#* -f C-c })"
      ble-bind -m "$1" -f C-c "nook-stay/interrupt ${widget[0]}"
    fi
  done < <(ble-bind -m "$1" -P)
}

# The command line that is running, or nothing at the prompt. POSTEXEC rather
# than PRECMD: with any PRECMD hook, ble.sh asks about stopped jobs without
# showing the question.
__nook_stay_preexec() {
  __nook_stay[line]=$1
}
__nook_stay_postexec() {
  __nook_stay[line]=
}

__nook_stay_exit() {
  local request= stack=" ${FUNCNAME[*]} "
  if [[ $stack == *' exit ' ]]; then
    # Typed at the prompt, not in a script or a function. ble.sh ends with 0
    # for a bare `exit`; the line says so if it ever keeps the last status.
    request=exit
    [[ ! ${__nook_stay[line]-} =~ (^|[;&|])[[:space:]]*(exit|logout)[[:space:]]*$ ]] ||
      request=return
  elif [[ $stack == *' ble/widget/exit '* ]]; then
    # Ctrl+D and the second Ctrl+C.
    request=${__nook_stay[request]:-return}
  elif [[ $stack != *' exit '* && $stack != *' ble/builtin/exit '* &&
    -z ${__nook_stay[line]-} ]]; then
    # Bash's own Ctrl+D while ble.sh is not attached, or not entirely yet. Once
    # it is, Bash's own end is TMOUT, before the first command. ble.sh hides
    # `set -e` from its hooks, so without attaching, a failure under it counts
    # as Ctrl+D.
    [[ -n ${BLE_ATTACHED-} && ${TMOUT-} == [1-9]* ]] || request=return
  fi
  if [[ -n $request ]]; then
    { printf %s "$request" >|"${__nook_stay[file]}"; } 2>/dev/null
  fi
}

export -nf ble/widget/nook-stay/interrupt __nook_stay_bind __nook_stay_preexec \
  __nook_stay_postexec __nook_stay_exit
blehook EXIT+=__nook_stay_exit PREEXEC+=__nook_stay_preexec \
  POSTEXEC+=__nook_stay_postexec DETACH+=__nook_stay_postexec
# Now, or when ble.sh loads the keymap: at the first prompt, or for `set -o vi`.
blehook/eval-after-load keymap_emacs '__nook_stay_bind emacs'
blehook/eval-after-load keymap_vi '__nook_stay_bind vi_imap; __nook_stay_bind vi_nmap'
