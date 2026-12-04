# Optional den integration: sandboxes as den entities.
#
# A flake-parts module, imported next to den's own flakeModule:
#
#   imports = [ inputs.den.flakeModule inputs.nook.flakeModules.den ];
#
# It reads den through the `den` module argument that den's flakeModule
# provides, not through nook's own `den` input (which only the checks use),
# so it follows the den of the flake that imports it, and flakes without den
# never evaluate it. See docs/den.md.
{ self }:
{
  imports = [
    ./schema.nix
    (import ./sandboxes.nix { inherit self; })
  ];
}
