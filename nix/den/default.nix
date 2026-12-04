# Optional den integration: sandboxes as den entities.
#
# A flake-parts module, imported next to den's own flakeModule:
#
#   imports = [ inputs.den.flakeModule inputs.nook.flakeModules.den ];
#
# The nook flake has no den input. This module reads den through the `den`
# module argument that den's flakeModule provides, so flakes without den never
# evaluate it. See docs/den.md.
{ self }:
{
  imports = [
    ./schema.nix
    (import ./sandboxes.nix { inherit self; })
  ];
}
