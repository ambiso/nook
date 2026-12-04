# The den schema for nook: the `sandbox` entity kind, the `sandboxes`
# declarations on users and homes, the guest flags on hosts, and the `nook`
# class.
{ lib, ... }:
let
  sandboxDeclaration = lib.types.submodule (
    { name, ... }:
    {
      # Everything else a host declaration takes (settings, host options added
      # through den.schema.host.imports, ...) is passed to the guest host.
      freeformType = lib.types.attrsOf lib.types.anything;
      options.userClasses = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [
          "user"
          "homeManager"
        ];
        description = ''
          The classes of the guest's only user, the owner, as for a den user.
          With "homeManager" (the default), den configures the guest user's
          home and nook folds Home Manager into the guest
          (programs.nook.sandboxes.<name>.homeManager). Without it, the guest
          has no Home Manager, as in plain nook without homeManagerModules.
          On by default: an owner already uses Home Manager (nook needs it),
          so the aspects a sandbox reuses likely carry homeManager content.
        '';
        example = [ "user" ];
      };
      options.aspect = lib.mkOption {
        type = lib.types.nullOr lib.types.raw;
        default = null;
        defaultText = lib.literalExpression "den.aspects.\"nook:${name}\"";
        description = ''
          The aspect that defines this sandbox. Like a host's `aspect`, it
          defaults to the aspect named after the sandbox, with a `nook:` prefix.
        '';
      };
    }
  );

  sandboxesOption = lib.mkOption {
    type = lib.types.attrsOf sandboxDeclaration;
    default = { };
    description = ''
      The nook sandboxes this user owns. Each key is a sandbox name, and each
      value is a host declaration without `system`, `users` and a hostname:
      the guest's system and its only user come from the owner, and nspawn
      names the guest when it starts. A user or home with sandboxes gets nook;
      one without gets nothing from nook.
    '';
    example = lib.literalExpression ''
      {
        dev = { };
        steam.settings.state-version.home = "26.11";
      }
    '';
  };
in
{
  # One entity per sandbox, bound as `sandbox` in the guest's host and user
  # scopes. `({ sandbox, ... }: …)` includes fire only in sandboxes, and
  # `den.schema.sandbox.includes` reaches every sandbox's guest system.
  # `ownerUser` and `ownerHost` are the real user and host the sandbox runs
  # under (the guest's own are `user` and `host`).
  den.schema.sandbox = {
    isEntity = true;
    options.ownerUser = lib.mkOption {
      type = lib.types.raw;
      description = ''
        The den user that owns this sandbox. For a standalone home, the user
        den binds for the home.
      '';
    };
    options.ownerHost = lib.mkOption {
      type = lib.types.nullOr lib.types.raw;
      description = ''
        The real den host the sandbox runs on. For a standalone home, den's
        record of the undeclared host its `user@host` name refers to
        (`{ name, system }`, without a class), or null.
      '';
    };
  };

  den.schema.host.imports = [
    (
      { config, ... }:
      {
        options.sandbox = lib.mkOption {
          type = lib.types.nullOr lib.types.raw;
          default = null;
          internal = true;
          description = "The sandbox entity whose guest system this host is, or null for a real host.";
        };
        options.isSandbox = lib.mkOption {
          type = lib.types.bool;
          readOnly = true;
          default = config.sandbox != null;
          defaultText = lib.literalExpression "config.sandbox != null";
          description = "Whether this host is the guest system of a nook sandbox.";
        };
      }
    )
  ];

  den.schema.user.imports = [ { options.sandboxes = sandboxesOption; } ];
  den.schema.home.imports = [ { options.sandboxes = sandboxesOption; } ];

  den.classes.nook.description = ''
    nook runtime options of the sandbox the aspect is in
    (programs.nook.sandboxes.<name> of the owner). Modules get the owner's
    Home Manager config as `ownerConfig`.
  '';
}
