# Entry-directory completion for the selector (programs.nook.sandboxes.<name>.directoryCompletion).
# The host bind-mounts a directory of the instance's runtime directory at
# /run/host/directory-completion. Nothing runs until the selector connects on
# the first Tab: each connection starts nk as the guest user, with the
# connection as its stdin and stdout, so it lists what the guest user sees.
{ launcher, ... }:
{
  systemd.user.sockets.sandbox-directory-completion = {
    description = "Entry-directory completion for the Nook selector";
    wantedBy = [ "sockets.target" ];
    unitConfig.ConditionPathIsDirectory = "/run/host/directory-completion";
    socketConfig = {
      ListenStream = "/run/host/directory-completion/socket";
      Accept = true;
      SocketMode = "0600";
      # One selector prompt holds one connection; a few are plenty.
      MaxConnections = 8;
    };
  };
  systemd.user.services."sandbox-directory-completion@" = {
    description = "Entry-directory completion session for the Nook selector";
    serviceConfig = {
      ExecStart = "${launcher}/bin/nk --directory-completion-bridge";
      StandardInput = "socket";
      StandardOutput = "socket";
      StandardError = "journal";
    };
  };
}
