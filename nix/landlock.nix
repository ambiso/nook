# The Landlock ABI a NixOS host's kernel enforces, for the default of
# `programs.nook.landlock.minimumAbi`.
{ lib }:
rec {
  # Each ABI with the Linux release that introduced it, newest first. The
  # newest must match ABI_REVIEWED in src/landlock.rs: a helper rejects a
  # minimum it does not know.
  abis = [
    {
      linux = "7.2";
      abi = 10;
    }
    {
      linux = "7.1";
      abi = 9;
    }
    {
      linux = "7.0";
      abi = 8;
    }
    {
      linux = "6.15";
      abi = 7;
    }
    {
      linux = "6.12";
      abi = 6;
    }
    {
      linux = "6.10";
      abi = 5;
    }
    {
      linux = "6.7";
      abi = 4;
    }
    {
      linux = "6.2";
      abi = 3;
    }
    {
      linux = "5.19";
      abi = 2;
    }
    {
      linux = "5.13";
      abi = 1;
    }
  ];

  maximumAbi = (lib.head abis).abi;

  # The ABI of a kernel `version`, or null before Landlock. A release
  # candidate counts as its release: a new ABI is merged before rc1.
  abiOfKernel =
    version:
    let
      found = lib.findFirst (entry: lib.versionAtLeast version entry.linux) null abis;
    in
    if found == null then null else found.abi;

  # The ABI the booted kernel of `osConfig` enforces, or null when that is
  # unknown: outside NixOS, in a container (which runs the host's kernel),
  # or when `security.lsm` does not start Landlock.
  hostMinimumAbi =
    osConfig:
    if
      osConfig == null
      || (osConfig.boot.isContainer or false)
      || !(lib.elem "landlock" (osConfig.security.lsm or [ ]))
    then
      null
    else
      abiOfKernel osConfig.boot.kernelPackages.kernel.version;
}
