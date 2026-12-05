# Sandboxes as den entities: builds each sandbox's guest host from its owner,
# hands the guest system to nook, and adds nook only where sandboxes exist.
{ self }:
{
  den,
  lib,
  options,
  ...
}:
let
  # den's own host type, applied to a declaration we build here. The guests
  # can't be written into `den.hosts` itself: their system and user come from
  # the hosts in `den.hosts`, so that would be a definition of `den.hosts` that
  # reads `den.hosts`. (Nor should they be: a sandbox doesn't add a host.)
  #
  # Maintenance: den doesn't export the host type, so it is read from the
  # `den.hosts` option's `apply`. A den update that changes that option breaks
  # here first.
  hostsApply = (options.den.type.getSubOptions [ ]).hosts.apply;

  sandboxType = den.lib.schema.mkInstanceType { } den.schema.sandbox;

  # den's aspect lookup, under the `nook:` prefix: every candidate that exists,
  # composed through `includes` (den.lib's own helper isn't exported).
  lookupAspects =
    label: candidates:
    let
      present = builtins.filter (n: den.aspects ? ${n}) (lib.unique candidates);
    in
    if builtins.length present == 1 then
      den.aspects.${builtins.head present}
    else
      {
        name = "<${label}>";
        includes = map (n: den.aspects.${n}) present;
      };

  # The guest of sandbox `name` owned by `ownerUser` on `system`: a den host
  # whose only user is the owner. Aspects follow den's rules for hosts and
  # users, with a `nook:` prefix, so they never mix with the real ones:
  #   guest system  den.aspects."nook:<sandbox>"
  #   guest user    den.aspects."nook:<owner>@<sandbox>", den.aspects."nook:<owner>",
  #                 and den.aspects."nook:<sandbox>".<owner>
  mkGuest =
    {
      system,
      ownerUser,
      ownerHost,
      name,
      declaration,
    }:
    let
      inherit (ownerUser) userName;
      sandbox =
        sandboxType.merge
          [ "sandboxes" name ]
          [
            {
              file = "<nook sandbox ${name}>";
              value = { inherit ownerUser ownerHost; };
            }
          ];
      declared = removeAttrs declaration [
        "aspect"
        "userClasses"
      ];
      guestAspect =
        if declaration.aspect != null then
          declaration.aspect
        else if den.aspects ? "nook:${name}" then
          den.aspects."nook:${name}"
        else
          lib.warn "nook: den.aspects.\"nook:${name}\" not defined, sandbox `${name}` gets an empty aspect" {
            name = "<nook:${name}>";
            includes = [ ];
          };
      # As den does for `den.aspects.<host>.<user>`: a key of the sandbox's
      # aspect named after the owner, unless it is forwarded from `provides`.
      forwarded = lib.genAttrs (guestAspect.__providesForwarded or [ ]) (_: true);
      nested = lib.optional (
        builtins.isAttrs guestAspect && guestAspect ? ${userName} && !(forwarded ? ${userName})
      ) guestAspect.${userName};
      userAspect =
        let
          base = lookupAspects "nook:${userName}@${name}" [
            "nook:${userName}@${name}"
            "nook:${userName}"
          ];
        in
        if nested == [ ] then
          base
        else
          {
            name = "<nook:${userName}+nook:${name}.${userName}>";
            includes = [ base ] ++ nested;
          };
    in
    if builtins.match "[a-z0-9][a-z0-9-]{0,23}" name == null then
      throw "nook: sandbox name `${name}` must be 1-24 lowercase letters, digits or hyphens, starting with a letter or digit"
    else
      (hostsApply {
        ${system}.${name} = declared // {
          # The sandbox's aspect is the guest host's own aspect, so its
          # excludes reach all of the guest, its user included, as a host
          # aspect's do. (Wrapped in another aspect, they would reach only its
          # own subtree.)
          aspect = guestAspect;
          # Every sandbox's aspects: the guest host's own includes, which den
          # resolves like schema includes, so their own includes, batteries
          # and fan-out work as on any host.
          includes = (declared.includes or [ ]) ++ den.schema.sandbox.includes;
          # nspawn names the guest `<sandbox>-<instance>` when it starts.
          hostName = "";
          intoAttr = [ ];
          inherit sandbox;
          # The owner, with the sandbox's `userClasses` and den's lookup of
          # its aspects.
          users.${userName} = {
            classes = declaration.userClasses;
            aspect = userAspect;
          };
        };
      }).${system}.${name};

  # The owner's side: nook itself and one programs.nook.sandboxes entry per
  # sandbox, with the guest system and the guest's `nook` class content.
  ownerAspect =
    {
      system,
      ownerUser,
      ownerHost,
      sandboxes,
      standalone,
    }:
    {
      name = "<nook:owner:${ownerUser.userName}>";
      homeManager =
        {
          config,
          osConfig ? null,
          ...
        }:
        {
          # On a NixOS host, nook's NixOS module adds the Home Manager module.
          imports = lib.optional standalone self.homeManagerModules.default;
          # The `warnings` of den's sandboxes (below), with the owner's. With
          # nook off, its sandboxes aren't evaluated, so neither are these.
          warnings = lib.mkIf config.programs.nook.enable (
            lib.concatLists (
              lib.mapAttrsToList (
                name: sandbox: map (warning: "programs.nook.sandboxes.${name}: ${warning}") sandbox.warnings
              ) (lib.intersectAttrs sandboxes config.programs.nook.sandboxes)
            )
          );
          programs.nook = {
            enable = true;
            hostIntegration.enable = lib.mkIf standalone (lib.mkDefault (osConfig == null));
            sandboxes = lib.mapAttrs (
              name: declaration:
              let
                guest = mkGuest {
                  inherit
                    system
                    ownerUser
                    ownerHost
                    name
                    declaration
                    ;
                };
              in
              {
                imports = [
                  (den.lib.aspects.resolve "nook" (den.lib.resolveEntity "host" { host = guest; }))
                  # den pairs a `nook` module that takes den arguments and
                  # module arguments (`{ sandbox, lib, ... }:`) with a
                  # collision validator, which defines `warnings`. Declared
                  # here, for den's sandboxes only: in plain nook the name is
                  # the configuration's own (`defaults` can declare it).
                  #
                  # Only its type, so it merges with a configuration's own
                  # declaration of the same type (as den's validator needed
                  # before this one); the empty default is a definition.
                  {
                    options.warnings = lib.mkOption {
                      type = lib.types.listOf lib.types.str;
                    };
                    config.warnings = lib.mkOptionDefault [ ];
                  }
                ];
                _module.args.ownerConfig = config;
                # With the guest user's `homeManager` class, den's Home Manager
                # battery configures its home inside the guest system, and
                # nook folds Home Manager into the guest. Without it, the
                # guest has no Home Manager, as in plain nook.
                homeManager = lib.elem "homeManager" declaration.userClasses;
                nixosModules = [
                  guest.mainModule
                  # The guest account is the owner's: same home, whatever a
                  # guest user aspect (like den.batteries.define-user,
                  # which assumes /home/<name>) says.
                  (
                    { lib, ... }:
                    {
                      users.users.${ownerUser.userName}.home = lib.mkForce config.home.homeDirectory;
                    }
                    // lib.optionalAttrs (lib.elem "homeManager" declaration.userClasses) {
                      home-manager.users.${ownerUser.userName}.home.homeDirectory = lib.mkForce config.home.homeDirectory;
                    }
                  )
                ];
              }
            ) sandboxes;
          };
        };
    };
in
{
  # Real host: nook's NixOS module, once any of its users owns a sandbox.
  den.policies.nook-host =
    { host, ... }:
    lib.optional (lib.any (user: user.sandboxes != { }) (lib.attrValues host.users)) (
      if host.class != "nixos" then
        throw "nook: host `${host.name}` has users with sandboxes, but nook needs NixOS (class is `${host.class}`)"
      else
        den.lib.policy.include {
          name = "<nook:host>";
          nixos.imports = [ self.nixosModules.default ];
        }
    );

  # A user on a real host who owns sandboxes.
  den.policies.nook-user =
    {
      host,
      user,
      home ? null,
      ...
    }:
    lib.optional (home == null && !host.isSandbox && user.sandboxes != { }) (
      if !(lib.elem "homeManager" user.classes) then
        throw "nook: user `${user.name}` on `${host.name}` has sandboxes, but nook needs Home Manager: add \"homeManager\" to its classes"
      else
        den.lib.policy.include (ownerAspect {
          inherit (host) system;
          inherit (user) sandboxes;
          ownerUser = user;
          ownerHost = host;
          standalone = false;
        })
    );

  # A standalone home that owns sandboxes.
  den.policies.nook-home =
    { home, ... }:
    let
      declaredHost =
        if home.host == null then null else den.hosts.${home.system}.${home.host.name} or null;
    in
    lib.optional (home.sandboxes != { }) (
      # A home bound to a declared host (`user@host`) gets that host's
      # osConfig, so it doesn't install nook's host units itself, and the
      # host only installs units for its own users' sandboxes. A `user@host`
      # home whose host isn't in den.hosts gets a synthetic host record
      # (`{ name, system }`) and no osConfig: it is standalone.
      if declaredHost != null then
        throw "nook: home `${home.name}` is bound to host `${declaredHost.name}`, whose units it can't install; declare the sandboxes on den.hosts.${home.system}.${declaredHost.name}.users.${home.userName}.sandboxes instead"
      else
        den.lib.policy.include (ownerAspect {
          inherit (home) system sandboxes;
          # den's bindings for the home: its user, and the undeclared host
          # its name (`user@host`) refers to, if any.
          ownerUser = home.user;
          ownerHost = home.host;
          standalone = true;
        })
    );

  den.schema.host.includes = [
    den.policies.nook-host
  ];
  den.schema.user.includes = [ den.policies.nook-user ];
  den.schema.home.includes = [ den.policies.nook-home ];
}
