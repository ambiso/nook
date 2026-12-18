# Report the interactive shell's state to the terminal: program status
# (OSC 7501), record `shell`. All three shells use the same exit mapping.
if [[ $1 == finished ]]; then
  case $3 in
    0) set -- done "$2" ;;
    130) set -- idle "$2" ;;
    *) set -- error "$2" "exit status $3" ;;
  esac
fi
state=$1
app=$2
body="state=$state:id=shell"
if [[ $state != clear ]]; then
  body+=":app=$app"
fi
if (($# > 2)); then
  # One line without control characters, which make the terminal reject the
  # whole report; 512 characters stay well inside its 2048-byte limit.
  LC_ALL=C.UTF-8
  message=${3%%$'\n'*}
  message=${message//[[:cntrl:]]/ }
  body+=":msg=$(printf %s "${message:0:512}" | @base64@ -w0)"
fi
printf '\e]7501;%s\e\\' "$body"
