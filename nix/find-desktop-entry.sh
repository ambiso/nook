# Print the file name of the desktop entry in DIRECTORY that starts PROGRAM:
# PROGRAM.desktop, or else the only entry whose Exec line runs PROGRAM. Fail
# if there is none, or more than one.
# Usage: find-desktop-entry.sh DIRECTORY PROGRAM
set -eu
directory=$1
program=$2

if [ -f "$directory/$program.desktop" ]; then
  printf '%s\n' "$program.desktop"
  exit
fi

matches=()
for entry in "$directory"/*.desktop; do
  [ -f "$entry" ] || continue
  # The file name of the first word of Exec, which may be quoted. Desktop
  # actions have Exec lines of their own.
  executable=$(awk '
    /^[ \t]*\[/ { main = /^[ \t]*\[Desktop Entry\]/; next }
    main && /^Exec[ \t]*=/ {
      sub(/^Exec[ \t]*=[ \t]*/, "")
      if (/^"/) { sub(/^"/, ""); sub(/".*/, "") } else sub(/[ \t].*/, "")
      sub(/.*\//, "")
      print
      exit
    }
  ' "$entry")
  if [ "$executable" = "$program" ]; then
    matches+=("${entry##*/}")
  fi
done
[ "${#matches[@]}" -eq 1 ] || exit 1
printf '%s\n' "${matches[0]}"
