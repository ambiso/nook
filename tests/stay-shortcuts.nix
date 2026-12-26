# The shell that `nk --stay` opens, for each supported shell, in a
# pseudo-terminal. The build stands in for the entry unit: it gives the shell
# a pipe as stdout and runs the report after it, as systemd does.
{ pkgs }:
let
  inherit (pkgs) lib;
  stayEntry =
    shellPackage:
    import ../nix/stay-shortcuts.nix {
      inherit lib pkgs shellPackage;
      name = "test";
      entry = pkgs.writeShellScript "test-entry" ''exec "$@"'';
    };
in
# Any other shell is entered without shortcuts, and so is a wrapper around Bash,
# which may pass an --rcfile of its own.
assert stayEntry pkgs.dash == null;
assert stayEntry (pkgs.writeShellScriptBin "bash" "") == null;
pkgs.runCommand "nook-stay-shortcuts"
  {
    nativeBuildInputs = [
      pkgs.python3
      pkgs.procps
    ];
    BLESH = "${pkgs.blesh}/share/blesh/ble.sh";
    BASH_PREEXEC = "${pkgs.bash-preexec}/share/bash/bash-preexec.sh";
  }
  ''
    python3 ${./stay-shortcuts.py} \
      ${
        lib.concatMapStringsSep " "
          (kind: "${kind} ${lib.getExe pkgs.bashInteractive} ${stayEntry pkgs.bashInteractive}")
          [
            "bash"
            "bash-blesh"
            "bash-preexec"
          ]
      } \
      zsh ${lib.getExe pkgs.zsh} ${stayEntry pkgs.zsh} \
      fish ${lib.getExe pkgs.fish} ${stayEntry pkgs.fish}
    touch "$out"
  ''
