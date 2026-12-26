# The interactive shell that `nk --stay` opens from the selector: the
# sandbox's own shell, with Ctrl+C at an empty prompt offering to quit Nook and
# the exit saying what comes next. Every other entry runs without this file.
# What each shell can do is in the README's table.
#
# The helper runs the script as the entry unit's main process, with a pipe as
# stdout, and again with `report` as its ExecStopPost. The shell leaves its
# request in the guest's runtime directory, under the unit's invocation ID, and
# only the report writes to the pipe: no process of the user's inherits it, and
# the environment carries nothing.
#
# null for a shell without shortcuts; its entries stay as they are.
{
  lib,
  pkgs,
  name,
  shellPackage,
  entry,
}:
let
  shell = lib.getExe shellPackage;
  kind = builtins.unsafeDiscardStringContext (baseNameOf shell);
  hint = "(To quit Nook, press Ctrl+C again. Ctrl+D returns to the selector.)";
  file =
    file: replacements:
    pkgs.writeText "nook-stay-${baseNameOf file}" (
      lib.replaceStrings (lib.attrNames replacements) (lib.attrValues replacements) (
        builtins.readFile (./stay-shortcuts + "/${file}")
      )
    );

  # The one file that picks among the others when the shell starts.
  bashrc = file "bash/bashrc" {
    "@plain@" = "${file "bash/plain.bash" { }}";
    "@bash-preexec@" = "${file "bash/bash-preexec.bash" { }}";
    "@blesh@" = "${file "bash/blesh.bash" { "@hint@" = hint; }}";
  };
  zshDirectory = pkgs.linkFarm "nook-stay-zsh" {
    ".zshenv" = file "zshenv" { "@hooks@" = "${file "hooks.zsh" { "@hint@" = hint; }}"; };
  };

  commands =
    # Only for Bash itself: a wrapper may have an --rcfile of its own.
    lib.optionalAttrs (shellPackage ? shellPath) {
      bash = "${shell} --rcfile ${bashrc}";
    }
    // {
      # After the entry script, whose environment may set ZDOTDIR.
      zsh = pkgs.writeShellScript "nook-stay-zsh-${name}" ''
        if [[ -v ZDOTDIR ]]; then
          set -- -s -- "$ZDOTDIR"
        fi
        ZDOTDIR=${zshDirectory} exec ${shell} "$@"
      '';
      fish = "${shell} --init-command 'source ${file "hooks.fish" { "@hint@" = hint; }}'";
    };
in
if !(commands ? ${kind}) then
  null
else
  pkgs.writeShellScript "nook-stay-${name}" ''
    if [[ ''${1-} != report ]]; then
      # The terminal is stdin, and stdout the pipe.
      exec >&0
      exec ${entry} ${commands.${kind}}
    fi
    request=$XDG_RUNTIME_DIR/nook-stay-$INVOCATION_ID
    [[ -f $request ]] || exit 0
    read -r -N 16 next < "$request"
    ${pkgs.coreutils}/bin/rm -f -- "$request"
    # `exit` with a status returns only for 0. A shell that a signal ended did
    # not leave on request.
    case $next:$EXIT_CODE:$EXIT_STATUS in
      return:exited:* | exit:exited:0) printf return ;;
      quit:exited:*) printf quit ;;
    esac
  ''
